//! Persistent onboarding and atomic service changes for the dashboard.

use axum::{
    extract::{Path, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{get, post, put},
    Json, Router,
};
use std::{collections::HashMap, path::PathBuf};
use wakezilla_common::{
    DeleteService, EditService, Machine as ApiMachine, OnboardingAction, OnboardingDisposition,
    OnboardingState, PortForward as ApiService, RegisteredMachine, ServiceDescriptionSource,
    ServiceNameSource,
};

use crate::{
    forward, proxy_server,
    web::{self, AppState, Machine},
};

pub(crate) struct ApiError(StatusCode, String);

impl ApiError {
    pub(crate) fn into_parts(self) -> (StatusCode, Json<serde_json::Value>) {
        (self.0, Json(serde_json::json!({"error":self.1})))
    }
    pub(crate) fn new(status: StatusCode, message: impl Into<String>) -> Self {
        Self(status, message.into())
    }
    pub(crate) fn storage(error: impl std::fmt::Display) -> Self {
        tracing::error!(%error, "Dashboard persistence failed");
        Self::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Could not save the change. Try again.",
        )
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.0, Json(serde_json::json!({"error":self.1}))).into_response()
    }
}

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/onboarding", get(onboarding).put(change_onboarding))
        .route("/api/onboarding/machines", post(register))
        .route("/api/machines/:mac/services", post(add_service))
        .route(
            "/api/machines/:mac/services/:port",
            put(edit_service).delete(delete_service),
        )
}

fn progress_path(state: &AppState) -> PathBuf {
    PathBuf::from(&state.config.storage.machines_db_path).with_extension("onboarding.json")
}

fn save_progress(state: &AppState, progress: &OnboardingState) -> Result<(), ApiError> {
    let path = progress_path(state);
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent).map_err(ApiError::storage)?;
    }
    let temporary = path.with_extension("json.tmp");
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(&temporary).map_err(ApiError::storage)?;
    serde_json::to_writer_pretty(&mut file, progress).map_err(ApiError::storage)?;
    file.sync_all().map_err(ApiError::storage)?;
    drop(file);
    std::fs::rename(temporary, path).map_err(ApiError::storage)
}

fn load_progress(state: &AppState, machines: &[Machine]) -> Result<OnboardingState, ApiError> {
    match std::fs::read(progress_path(state)) {
        Ok(bytes) => serde_json::from_slice(&bytes).map_err(ApiError::storage),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            let progress = OnboardingState {
                disposition: if machines.is_empty() {
                    OnboardingDisposition::Welcome
                } else {
                    OnboardingDisposition::Completed
                },
                pending_machine: None,
                pending_registered: false,
            };
            // Persist this migration once: removing all existing machines must not
            // turn an established installation back into a first-run session.
            save_progress(state, &progress)?;
            Ok(progress)
        }
        Err(error) => Err(ApiError::storage(error)),
    }
}

/// Reconcile a stored draft with the current machine database. Returns true
/// when a removed registered machine was cleared and the repair must be saved.
fn refresh_pending(progress: &mut OnboardingState, machines: &[Machine]) -> bool {
    if let Some(pending) = &mut progress.pending_machine {
        if let Some(machine) = machines.iter().find(|machine| machine.mac == pending.mac) {
            *pending = web::machine_to_api_machine(machine);
            progress.pending_registered = true;
        } else if progress.pending_registered {
            progress.pending_machine = None;
            progress.pending_registered = false;
            return true;
        }
    }
    false
}

async fn onboarding(State(state): State<AppState>) -> Result<Json<OnboardingState>, ApiError> {
    // All configuration writers use this lock, including progress file writes.
    let machines = state.machines.write().await;
    let mut progress = load_progress(&state, &machines)?;
    if refresh_pending(&mut progress, &machines) {
        save_progress(&state, &progress)?;
    }
    Ok(Json(progress))
}

async fn change_onboarding(
    State(state): State<AppState>,
    Json(action): Json<OnboardingAction>,
) -> Result<Json<OnboardingState>, ApiError> {
    let machines = state.machines.write().await;
    let mut progress = load_progress(&state, &machines)?;
    refresh_pending(&mut progress, &machines);
    match action {
        OnboardingAction::Skip => {
            if progress.disposition != OnboardingDisposition::Completed {
                progress.disposition = OnboardingDisposition::Skipped;
            }
        }
        OnboardingAction::Resume { mac } => {
            let machine = machines
                .iter()
                .find(|m| m.mac.eq_ignore_ascii_case(&mac))
                .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "Machine not found."))?;
            progress.pending_machine = Some(web::machine_to_api_machine(machine));
            progress.pending_registered = true;
        }
        OnboardingAction::Complete { mac } => {
            let machine = machines
                .iter()
                .find(|m| m.mac.eq_ignore_ascii_case(&mac))
                .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "Machine not found."))?;
            if !machine.can_be_turned_off || !machine.shutdown_auth_verified {
                return Err(ApiError::new(
                    StatusCode::CONFLICT,
                    "Verify the authenticated client connection before completing setup.",
                ));
            }
            progress.disposition = OnboardingDisposition::Completed;
            if progress
                .pending_machine
                .as_ref()
                .is_none_or(|m| m.mac.eq_ignore_ascii_case(&mac))
            {
                progress.pending_machine = None;
                progress.pending_registered = false;
            }
        }
    }
    save_progress(&state, &progress)?;
    Ok(Json(progress))
}

async fn register(
    State(state): State<AppState>,
    Json(mut draft): Json<ApiMachine>,
) -> Result<Json<RegisteredMachine>, ApiError> {
    draft.name = draft.name.trim().to_owned();
    draft.ip = draft.ip.trim().to_owned();
    draft.mac = draft.mac.trim().replace('-', ":").to_uppercase();
    draft.inactivity_period = 0;
    draft.can_be_turned_off = true;
    draft.turn_off_port = Some(draft.turn_off_port.unwrap_or(3001));
    if !draft.port_forwards.is_empty() {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "Find and add services after client setup.",
        ));
    }
    let mut machines = state.machines.write().await;
    let mut progress = load_progress(&state, &machines)?;
    let resuming = progress
        .pending_machine
        .as_ref()
        .is_some_and(|m| m.mac == draft.mac);
    if let Some(existing) = machines
        .iter()
        .find(|m| m.mac.eq_ignore_ascii_case(&draft.mac))
    {
        if !resuming || existing.ip.to_string() != draft.ip {
            return Err(ApiError::new(
                StatusCode::CONFLICT,
                "This machine is already registered. Open it from All machines.",
            ));
        }
        let machine = web::machine_to_api_machine(existing);
        progress.pending_machine = Some(machine.clone());
        progress.pending_registered = true;
        save_progress(&state, &progress)?;
        return Ok(Json(RegisteredMachine {
            onboarding: progress,
            machine,
        }));
    }
    proxy_server::validate_machine_config(&draft, &machines, None).map_err(|_| {
        ApiError::new(
            StatusCode::BAD_REQUEST,
            "Check the machine name, IPv4 address, MAC address and client port.",
        )
    })?;
    let mut machine = web::api_machine_to_internal(&draft)
        .map_err(|_| ApiError::new(StatusCode::BAD_REQUEST, "Enter a valid IPv4 address."))?;
    machine.shutdown_auth_key = Some(crate::shutdown_auth::generate_key());
    // Save the draft before creating the machine. A retry after a crash finds
    // the original machine and reuses its key instead of duplicating it.
    progress.pending_machine = Some(draft);
    progress.pending_registered = false;
    save_progress(&state, &progress)?;
    let mut updated = machines.clone();
    updated.push(machine.clone());
    web::save_machines_with_config(&updated, &state.config).map_err(ApiError::storage)?;
    *machines = updated;
    progress.pending_registered = true;
    save_progress(&state, &progress)?;
    Ok(Json(RegisteredMachine {
        onboarding: progress,
        machine: web::machine_to_api_machine(&machine),
    }))
}

fn proxy_key(machine: &Machine, service: &web::PortForward) -> String {
    format!(
        "{}-{}-{}",
        machine.mac, service.local_port, service.target_port
    )
}

/// Reserve every new socket and persist before replacing the active mappings.
/// Existing local ports keep their listeners; each connection reads the latest target.
pub(crate) fn replace_machine(
    state: &AppState,
    machines: &mut Vec<Machine>,
    index: usize,
    machine: Machine,
) -> Result<(), ApiError> {
    let old = &machines[index];
    let mut proxies = state.proxies.try_write().map_err(|_| {
        ApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "Port forwarding is being updated. Try again.",
        )
    })?;
    let mut reserved = HashMap::new();
    for service in &machine.port_forwards {
        if service.local_port == state.config.server.proxy_port {
            return Err(ApiError::new(
                StatusCode::CONFLICT,
                "The Wakezilla dashboard uses this local port. Choose another port.",
            ));
        }
        let running = old
            .port_forwards
            .iter()
            .find(|p| p.local_port == service.local_port)
            .and_then(|p| proxies.get(&proxy_key(old, p)))
            .is_some_and(|s| !s.is_closed());
        if running {
            continue;
        }
        let listener = web::reserve_proxy_listener(service.local_port).map_err(|_| {
            ApiError::new(
                StatusCode::CONFLICT,
                format!(
                    "Local port {} is in use. Choose another port.",
                    service.local_port
                ),
            )
        })?;
        reserved.insert(service.local_port, listener);
    }
    let mut updated = machines.clone();
    updated[index] = machine.clone();
    web::save_machines_with_config(&updated, &state.config).map_err(ApiError::storage)?;
    let mut retained = HashMap::new();
    for service in &old.port_forwards {
        if let Some(sender) = proxies.remove(&proxy_key(old, service)) {
            if machine
                .port_forwards
                .iter()
                .any(|p| p.local_port == service.local_port)
            {
                retained.insert(service.local_port, sender);
            } else {
                let _ = sender.send(false);
            }
        }
    }
    state.turn_off_limiter.remove_machine(&old.mac);
    *machines = updated;
    if let Some(port) = machine
        .turn_off_port
        .filter(|_| machine.can_be_turned_off && !machine.port_forwards.is_empty())
    {
        state.turn_off_limiter.update_machine(&machine, port);
    }
    for service in &machine.port_forwards {
        let sender = if let Some(listener) = reserved.remove(&service.local_port) {
            web::start_reserved_proxy(machine.clone(), service.clone(), listener, state)
        } else if let Some(sender) = retained.remove(&service.local_port) {
            sender
        } else {
            continue;
        };
        proxies.insert(proxy_key(&machine, service), sender);
    }
    Ok(())
}

fn validate_service(service: &ApiService) -> Result<(), ApiError> {
    if service
        .icon_url
        .as_deref()
        .is_some_and(|url| !wakezilla_common::is_custom_service_icon_url(url))
    {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "Choose an uploaded service icon or use the automatic icon.",
        ));
    }
    if service
        .description
        .as_ref()
        .is_some_and(|d| d.chars().count() > wakezilla_common::MAX_SERVICE_DESCRIPTION_CHARS)
    {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "Use a description with 1024 characters or fewer.",
        ));
    }
    if service
        .name
        .as_deref()
        .is_none_or(|n| n.trim().is_empty() || n.chars().count() > 80)
        || service.local_port == 0
        || service.target_port == 0
    {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "Enter a name and ports from 1 to 65535.",
        ));
    }
    Ok(())
}

async fn mutate_service(
    state: AppState,
    mac: String,
    original_port: Option<u16>,
    expected: Option<ApiService>,
    service: Option<ApiService>,
) -> Result<Json<ApiMachine>, ApiError> {
    if let Some(service) = &service {
        validate_service(service)?;
    }
    let mut machines = state.machines.write().await;
    let index = machines
        .iter()
        .position(|m| m.mac == mac)
        .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "Machine not found."))?;
    let mut machine = machines[index].clone();
    let mut current = None;
    if let Some(port) = original_port {
        let position = machine
            .port_forwards
            .iter()
            .position(|p| p.local_port == port)
            .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "Service not found."))?;
        let effective = web::machine_with_service_metadata(&machine, &state.config)
            .port_forwards
            .remove(position);
        let mut comparable = effective.clone();
        if let Some(expected) = &expected {
            // A completed scan may refresh detected text while the editor stays open.
            if expected.description_source == ServiceDescriptionSource::Detected
                && comparable.description_source == ServiceDescriptionSource::Detected
            {
                comparable.description = expected.description.clone();
            }
        }
        if expected.as_ref() != Some(&comparable) {
            return Err(ApiError::new(
                StatusCode::CONFLICT,
                "This service changed in another view. Reload it before saving.",
            ));
        }
        current = Some(effective);
        machine.port_forwards.remove(position);
    }
    if let Some(mut service) = service {
        service.name = service.name.map(|n| n.trim().to_owned());
        service.description = service
            .description
            .map(|d| d.trim().to_owned())
            .filter(|d| !d.is_empty());
        let previous_description = expected.as_ref().and_then(|s| s.description.as_ref());
        if service.description.as_ref() != previous_description {
            service.description_source = ServiceDescriptionSource::Manual;
        } else if let Some(current) = current {
            service.description = current.description;
            service.description_source = current.description_source;
        } else {
            service.description_source = ServiceDescriptionSource::Detected;
        }
        if expected.as_ref().map(|s| &s.name) != Some(&service.name) {
            service.name_source = ServiceNameSource::Manual;
        }
        if forward::is_local_client((machine.ip, service.target_port).into(), &state.config) {
            return Err(ApiError::new(
                StatusCode::BAD_REQUEST,
                forward::LOCAL_CLIENT_TARGET,
            ));
        }
        machine
            .port_forwards
            .push(web::api_port_forward_to_internal(&service));
    }
    proxy_server::validate_machine_config(
        &web::machine_to_api_machine(&machine),
        &machines,
        Some(&mac),
    )
    .map_err(|_| {
        ApiError::new(
            StatusCode::CONFLICT,
            "A local port is already configured. Choose another port.",
        )
    })?;
    replace_machine(&state, &mut machines, index, machine.clone())?;
    Ok(Json(web::machine_with_service_metadata(
        &machine,
        &state.config,
    )))
}

async fn add_service(
    State(state): State<AppState>,
    Path(mac): Path<String>,
    Json(service): Json<ApiService>,
) -> Result<Json<ApiMachine>, ApiError> {
    mutate_service(state, mac, None, None, Some(service)).await
}
async fn edit_service(
    State(state): State<AppState>,
    Path((mac, port)): Path<(String, u16)>,
    Json(body): Json<EditService>,
) -> Result<Json<ApiMachine>, ApiError> {
    mutate_service(
        state,
        mac,
        Some(port),
        Some(body.expected),
        Some(body.service),
    )
    .await
}
async fn delete_service(
    State(state): State<AppState>,
    Path((mac, port)): Path<(String, u16)>,
    Json(body): Json<DeleteService>,
) -> Result<Json<ApiMachine>, ApiError> {
    mutate_service(state, mac, Some(port), Some(body.expected), None).await
}
