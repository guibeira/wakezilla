//! HTTP endpoints for discovery jobs and transactional service import.

use super::DiscoveryError;
use crate::web::{self, AppState};
use axum::{
    extract::{rejection::JsonRejection, Path, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use serde_json::json;
use std::collections::HashSet;
use wakezilla_common::{
    ImportServices, ImportedServices, ServiceDescriptionSource, ServiceNameSource, ServiceScan,
    StartServiceScan, MAX_SERVICE_DESCRIPTION_CHARS,
};

pub(crate) fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/machines/:mac/service-scans", post(start).get(latest))
        .route("/api/service-scans/:id", get(details))
        .route("/api/service-scans/:id/cancel", post(cancel))
        .route("/api/service-scans/:id/import", post(import))
}

pub struct ApiError {
    status: StatusCode,
    message: String,
    result_id: Option<String>,
}

impl ApiError {
    fn new(status: StatusCode, message: impl Into<String>) -> Self {
        Self {
            status,
            message: message.into(),
            result_id: None,
        }
    }
    fn service(status: StatusCode, id: &str, message: impl Into<String>) -> Self {
        Self {
            status,
            message: message.into(),
            result_id: Some(id.into()),
        }
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let mut body = json!({"error": self.message});
        if let Some(id) = self.result_id {
            body["service_errors"] = json!({(id): [self.message]});
        }
        (self.status, Json(body)).into_response()
    }
}

impl From<DiscoveryError> for ApiError {
    fn from(error: DiscoveryError) -> Self {
        let status = match &error {
            DiscoveryError::Invalid(_) => StatusCode::BAD_REQUEST,
            DiscoveryError::NotFound => StatusCode::NOT_FOUND,
            DiscoveryError::Expired => StatusCode::GONE,
            DiscoveryError::Busy(_) => StatusCode::CONFLICT,
            DiscoveryError::Internal(_) => StatusCode::INTERNAL_SERVER_ERROR,
        };
        Self::new(status, error.to_string())
    }
}

fn payload<T>(body: Result<Json<T>, JsonRejection>) -> Result<T, ApiError> {
    body.map(|Json(value)| value).map_err(|_| {
        ApiError::new(
            StatusCode::BAD_REQUEST,
            "The request contains invalid data.",
        )
    })
}

async fn start(
    State(state): State<AppState>,
    Path(mac): Path<String>,
    body: Result<Json<StartServiceScan>, JsonRejection>,
) -> Result<(StatusCode, Json<ServiceScan>), ApiError> {
    let body = payload(body)?;
    let machines = state.machines.read().await;
    let machine = machines
        .iter()
        .find(|m| m.mac == mac)
        .cloned()
        .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "Machine not found."))?;
    if machine.ip.is_unspecified() || machine.ip.is_multicast() || machine.ip.is_broadcast() {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "Enter a valid host IPv4 address for this machine.",
        ));
    }
    // Keep the machine read lock through registration. Configuration writes cancel
    // scans while holding the write lock, so an obsolete target cannot start later.
    let scan = state
        .service_scans
        .start(&machine, body, super::icons::directory(&state.config))?;
    drop(machines);
    Ok((StatusCode::ACCEPTED, Json(scan)))
}

async fn refresh_configured(state: &AppState, scan: &mut ServiceScan) {
    let machines = state.machines.read().await;
    if let Some(machine) = machines
        .iter()
        .find(|m| m.mac == scan.machine_mac && m.ip.to_string() == scan.machine_ip)
    {
        for result in &mut scan.results {
            let existing = machine.port_forwards.iter().find(|p| {
                p.target_port == result.target_port
                    && (p.protocol == result.protocol
                        || p.protocol == wakezilla_common::ServiceProtocol::Tcp
                        || result.protocol == wakezilla_common::ServiceProtocol::Tcp)
            });
            result.already_configured = existing.is_some();
            result.local_port = existing.map(|p| p.local_port);
        }
    }
}

async fn latest(
    State(state): State<AppState>,
    Path(mac): Path<String>,
) -> Result<Json<Option<ServiceScan>>, ApiError> {
    if !state.machines.read().await.iter().any(|m| m.mac == mac) {
        return Err(ApiError::new(StatusCode::NOT_FOUND, "Machine not found."));
    }
    let mut scan = state.service_scans.latest(&mac)?;
    if let Some(scan) = &mut scan {
        refresh_configured(&state, scan).await;
    }
    Ok(Json(scan))
}

async fn details(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<ServiceScan>, ApiError> {
    let mut scan = state.service_scans.get(&id)?;
    refresh_configured(&state, &mut scan).await;
    Ok(Json(scan))
}

async fn cancel(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<ServiceScan>, ApiError> {
    let mut scan = state.service_scans.cancel(&id)?;
    refresh_configured(&state, &mut scan).await;
    Ok(Json(scan))
}

async fn import(
    State(state): State<AppState>,
    Path(id): Path<String>,
    body: Result<Json<ImportServices>, JsonRejection>,
) -> Result<Json<ImportedServices>, ApiError> {
    let body = payload(body)?;
    let scan = state.service_scans.get(&id)?;
    if scan.state.is_active() {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "Stop the scan before adding services.",
        ));
    }
    if body.services.is_empty() || body.services.len() > scan.results.len() {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "Select at least one valid result.",
        ));
    }
    let mut machines = state.machines.write().await;
    let index = machines
        .iter()
        .position(|m| m.mac == scan.machine_mac)
        .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "Machine not found."))?;
    let mut machine = machines[index].clone();
    if machine.ip.to_string() != scan.machine_ip {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "The machine IP changed. Start a new scan.",
        ));
    }
    let mut ids = HashSet::new();
    let mut local_ports = HashSet::new();
    let mut reserved = Vec::new();
    let mut already_configured = 0;
    for selection in body.services {
        let result = scan
            .results
            .iter()
            .find(|r| r.id == selection.result_id)
            .ok_or_else(|| {
                ApiError::service(
                    StatusCode::BAD_REQUEST,
                    &selection.result_id,
                    "The result does not belong to this scan.",
                )
            })?;
        let name = selection.name.trim();
        if name.is_empty()
            || name.chars().count() > 80
            || selection.local_port == 0
            || !ids.insert(selection.result_id.clone())
            || !local_ports.insert(selection.local_port)
        {
            return Err(ApiError::service(
                StatusCode::BAD_REQUEST,
                &selection.result_id,
                "Review the name, local port and selected services.",
            ));
        }
        let (description, description_source) = if let Some(text) = selection.description.as_deref()
        {
            let text = text.trim();
            if text.chars().count() > MAX_SERVICE_DESCRIPTION_CHARS {
                return Err(ApiError::service(
                    StatusCode::BAD_REQUEST,
                    &selection.result_id,
                    format!("Use a description with {MAX_SERVICE_DESCRIPTION_CHARS} characters or fewer."),
                ));
            }
            (
                (!text.is_empty()).then(|| text.to_owned()),
                ServiceDescriptionSource::Manual,
            )
        } else {
            (
                result.page_description.clone(),
                ServiceDescriptionSource::Detected,
            )
        };
        if let Some(existing) = machine.port_forwards.iter().find(|p| {
            p.target_port == result.target_port
                && (p.protocol == result.protocol
                    || p.protocol == wakezilla_common::ServiceProtocol::Tcp
                    || result.protocol == wakezilla_common::ServiceProtocol::Tcp)
        }) {
            if existing.local_port == selection.local_port
                && existing.name == name
                && existing.description == description
                && existing.description_source == description_source
            {
                already_configured += 1;
                continue;
            }
            return Err(ApiError::service(
                StatusCode::CONFLICT,
                &selection.result_id,
                format!(
                    "This service is already saved on local port {}.",
                    existing.local_port
                ),
            ));
        }
        if selection.local_port == state.config.server.proxy_port
            || machines
                .iter()
                .flat_map(|m| &m.port_forwards)
                .any(|p| p.local_port == selection.local_port)
        {
            return Err(ApiError::service(
                StatusCode::CONFLICT,
                &selection.result_id,
                format!(
                    "Local port {} is in use. Choose another port.",
                    selection.local_port
                ),
            ));
        }
        if crate::forward::is_local_client((machine.ip, result.target_port).into(), &state.config) {
            return Err(ApiError::service(
                StatusCode::BAD_REQUEST,
                &selection.result_id,
                crate::forward::LOCAL_CLIENT_TARGET,
            ));
        }
        // Keep the actual socket: a check followed by a later bind would race other processes.
        let listener = web::reserve_proxy_listener(selection.local_port).map_err(|_| {
            ApiError::service(
                StatusCode::CONFLICT,
                &selection.result_id,
                format!(
                    "Could not reserve local port {}. Choose another port.",
                    selection.local_port
                ),
            )
        })?;
        let forward = web::PortForward {
            icon_url: None,
            name: name.into(),
            description,
            description_source,
            local_port: selection.local_port,
            target_port: result.target_port,
            protocol: result.protocol,
            service_kind: result.service_kind.clone(),
            name_source: if result.suggested_name.as_deref() == Some(name) {
                ServiceNameSource::Detected
            } else {
                ServiceNameSource::Manual
            },
        };
        machine.port_forwards.push(forward.clone());
        reserved.push((forward, listener));
    }
    let added = reserved.len();
    if added == 0 {
        return Ok(Json(ImportedServices {
            machine: web::machine_with_service_metadata(&machine, &state.config),
            added,
            already_configured,
        }));
    }
    // Configuration writers already serialize on machines. Avoid awaiting another lock here.
    let mut proxies = state.proxies.try_write().map_err(|_| {
        ApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "Port forwarding is being updated. Try again.",
        )
    })?;
    let mut updated = machines.clone();
    updated[index] = machine.clone();
    web::save_machines_with_config(&updated, &state.config).map_err(|error| {
        tracing::error!("Failed to persist discovered services: {error}");
        ApiError::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Could not save the services. No services from this batch were added.",
        )
    })?;
    *machines = updated;
    if let Some(port) = machine.turn_off_port.filter(|_| machine.can_be_turned_off) {
        state.turn_off_limiter.update_machine(&machine, port);
    }
    for (forward, listener) in reserved {
        let key = format!(
            "{}-{}-{}",
            machine.mac, forward.local_port, forward.target_port
        );
        let sender = web::start_reserved_proxy(machine.clone(), forward, listener, &state);
        proxies.insert(key, sender);
    }
    Ok(Json(ImportedServices {
        machine: web::machine_with_service_metadata(&machine, &state.config),
        added,
        already_configured,
    }))
}
