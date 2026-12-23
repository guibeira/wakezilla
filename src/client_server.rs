use anyhow::Result;
use axum::{
    body::{Body, Bytes},
    extract::{ConnectInfo, Extension, Path, Request, State},
    http::{header, request::Parts, HeaderMap, HeaderValue, Method, StatusCode, Uri},
    middleware::{self, Next},
    response::{IntoResponse, Json, Redirect, Response},
    routing::{delete, get, post},
    Router,
};
use serde::de::DeserializeOwned;
use std::future::Future;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use tokio::net::TcpListener;
use tokio::sync::Mutex;
use tracing::{info, warn};
use wakezilla_common::{
    HoldCreated, KeepAwakeError, KeepAwakeErrorCode, KeepAwakeView, NewHold, RunningProgram,
};

use crate::keep_awake::{self, KeepAwake};
use crate::shutdown_auth::{
    unix_timestamp, ReplayGuard, SignedRequestHeaders, NONCE_HEADER, SIGNATURE_HEADER,
    TIMESTAMP_HEADER,
};
use crate::system;

const TURN_OFF: &str = "/machines/turn-off";
const FORCE_TURN_OFF: &str = "/machines/turn-off/force";
const MAX_BODY_BYTES: usize = 64 * 1024;
const SHUTTING_DOWN: (StatusCode, &str) = (StatusCode::OK, "Shutting down this machine");

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PowerRequest {
    pub ignore_locks: bool,
}

/// Turns this machine off. Tests replace it.
pub type PowerAction = Arc<dyn Fn(PowerRequest) + Send + Sync>;

pub struct ClientOptions {
    pub shutdown_key: Option<String>,
    pub rules_path: PathBuf,
    pub power: PowerAction,
}

impl ClientOptions {
    fn for_this_machine(shutdown_key: Option<String>, rules_path: PathBuf) -> Self {
        Self {
            shutdown_key,
            rules_path,
            power: Arc::new(|request| system::shutdown_machine(request.ignore_locks)),
        }
    }
}

#[derive(Clone)]
struct ClientState {
    shutdown_key: Option<String>,
    replay_guard: Arc<Mutex<ReplayGuard>>,
    keep_awake: KeepAwake,
    power: PowerAction,
}

impl ClientState {
    fn power(&self) -> impl FnOnce(bool) + Send + 'static {
        let power = self.power.clone();
        move |ignore_locks| power(PowerRequest { ignore_locks })
    }
}

pub fn build_router(shutdown_key: Option<String>) -> Router {
    let rules_path = crate::config::StorageConfig::default().keep_awake_path();
    build_router_with(ClientOptions::for_this_machine(shutdown_key, rules_path))
}

/// Needs a Tokio runtime, because the router samples processes while it lives.
pub fn build_router_with(options: ClientOptions) -> Router {
    let state = ClientState {
        shutdown_key: options.shutdown_key,
        replay_guard: Arc::new(Mutex::new(ReplayGuard::default())),
        keep_awake: KeepAwake::start(options.rules_path),
        power: options.power,
    };
    let keep_awake = Router::new()
        .route("/keep-awake", get(view_keep_awake).put(update_keep_awake))
        .route("/processes", get(list_processes))
        .route("/holds", post(create_hold))
        .route("/holds/:id", delete(release_hold))
        .route_layer(middleware::from_fn_with_state(state.clone(), authorize));
    Router::new()
        .route("/health", get(health_check))
        .route("/health/secure", get(secure_health_check))
        .route(TURN_OFF, post(turn_off_machine))
        .route(FORCE_TURN_OFF, post(force_turn_off_machine))
        .merge(keep_awake)
        // An empty 404 tells the proxy that this client does not know a route.
        .fallback(get(local_page).fallback(|| async { StatusCode::NOT_FOUND }))
        .with_state(state)
}

pub async fn start(port: u16, shutdown_key: Option<String>, rules_path: PathBuf) -> Result<()> {
    start_with_shutdown(port, shutdown_key, rules_path, std::future::pending::<()>()).await
}

pub async fn start_with_shutdown(
    port: u16,
    shutdown_key: Option<String>,
    rules_path: PathBuf,
    shutdown: impl Future<Output = ()> + Send + 'static,
) -> Result<()> {
    if shutdown_key.is_none() {
        warn!(
            "client shutdown authentication is not configured; accepting legacy unsigned shutdown requests"
        );
    }
    let addr = SocketAddr::from(([0, 0, 0, 0], port));
    let listener = TcpListener::bind(addr).await?;
    info!("listening on http://{}", listener.local_addr()?);
    let options = ClientOptions::for_this_machine(shutdown_key, rules_path);
    serve(listener, options, shutdown).await
}

pub async fn serve(
    listener: TcpListener,
    options: ClientOptions,
    shutdown: impl Future<Output = ()> + Send + 'static,
) -> Result<()> {
    let app = build_router_with(options).into_make_service_with_connect_info::<SocketAddr>();
    axum::serve(listener, app)
        .with_graceful_shutdown(shutdown)
        .await?;
    Ok(())
}

async fn health_check() -> impl IntoResponse {
    Json(serde_json::json!({ "status": "ok" }))
}

async fn secure_health_check(
    State(state): State<ClientState>,
    headers: HeaderMap,
) -> impl IntoResponse {
    match authenticate(&state, "GET", "/health/secure", None, &headers).await {
        Ok(()) => (StatusCode::OK, Json(serde_json::json!({ "status": "ok" }))),
        Err(status) => (
            status,
            Json(serde_json::json!({ "status": "unauthorized" })),
        ),
    }
}

async fn turn_off_machine(State(state): State<ClientState>, headers: HeaderMap) -> Response {
    if let Err(refusal) = authorize_turn_off(&state, TURN_OFF, &headers).await {
        return refusal.into_response();
    }
    match state.keep_awake.request_shutdown(state.power()).await {
        Ok(()) => SHUTTING_DOWN.into_response(),
        Err(mut refusal) => {
            info!(
                "automatic shutdown must wait: {:?} {:?}, retry in {} s",
                refusal.state, refusal.reasons, refusal.retry_after_secs
            );
            if state.shutdown_key.is_none() {
                // Anyone on the network can ask, so do not name programs.
                refusal.reasons.clear();
            }
            (StatusCode::CONFLICT, Json(refusal)).into_response()
        }
    }
}

async fn force_turn_off_machine(State(state): State<ClientState>, headers: HeaderMap) -> Response {
    if let Err(refusal) = authorize_turn_off(&state, FORCE_TURN_OFF, &headers).await {
        return refusal.into_response();
    }
    state.keep_awake.force_shutdown(state.power()).await;
    SHUTTING_DOWN.into_response()
}

async fn authorize_turn_off(
    state: &ClientState,
    path: &str,
    headers: &HeaderMap,
) -> Result<(), (StatusCode, &'static str)> {
    // The proxy never sends `Origin`; a browser on another site does.
    if headers.contains_key(header::ORIGIN) {
        return Err((StatusCode::FORBIDDEN, "Forbidden"));
    }
    if state.shutdown_key.is_some() {
        authenticate(state, "POST", path, None, headers)
            .await
            .map_err(|status| (status, "Unauthorized"))?;
    }
    Ok(())
}

async fn view_keep_awake(State(state): State<ClientState>) -> Json<KeepAwakeView> {
    Json(state.keep_awake.view().await)
}

async fn update_keep_awake(
    State(state): State<ClientState>,
    body: Bytes,
) -> Result<Json<KeepAwakeView>, ApiError> {
    Ok(Json(state.keep_awake.update(parse(&body)?).await?))
}

async fn list_processes(State(state): State<ClientState>) -> Json<Vec<RunningProgram>> {
    Json(state.keep_awake.programs().await)
}

async fn create_hold(
    State(state): State<ClientState>,
    Extension(caller): Extension<Caller>,
    body: Bytes,
) -> Result<(StatusCode, Json<HoldCreated>), ApiError> {
    let hold: NewHold = parse(&body)?;
    if caller == Caller::Network && hold.pid.is_some() {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "Only this computer can hold a process. Use ttl_secs",
        ));
    }
    let id = state.keep_awake.hold(hold).await?;
    Ok((StatusCode::CREATED, Json(HoldCreated { id })))
}

async fn release_hold(
    State(state): State<ClientState>,
    Path(id): Path<String>,
) -> Result<StatusCode, ApiError> {
    // No hold has id 0.
    state.keep_awake.release(id.parse().unwrap_or(0)).await?;
    Ok(StatusCode::NO_CONTENT)
}

fn parse<T: DeserializeOwned>(body: &[u8]) -> Result<T, ApiError> {
    serde_json::from_slice(body)
        .map_err(|error| ApiError::new(StatusCode::BAD_REQUEST, error.to_string()))
}

/// The embedded frontend, only for a browser on this computer.
async fn local_page(uri: Uri, request: Request) -> Response {
    let path = uri.path().trim_end_matches('/');
    let asset = match path {
        "" | "/local" => "",
        file if file.contains('.') => file,
        _ => return StatusCode::NOT_FOUND.into_response(),
    };
    let (parts, _) = request.into_parts();
    if !matches!(caller(&parts), Ok(Caller::Local)) {
        return (
            StatusCode::FORBIDDEN,
            "Open this page on the computer itself, with localhost",
        )
            .into_response();
    }
    let mut response = if path.is_empty() {
        Redirect::temporary("/local").into_response()
    } else {
        crate::proxy_server::asset_response(asset)
    };
    let headers = response.headers_mut();
    headers.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static("frame-ancestors 'none'"),
    );
    headers.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
    response
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Caller {
    /// This computer. Needs no signature.
    Local,
    Network,
}

/// Decides who sent a request. A browser on this computer counts only when the
/// request comes from a page of this service.
fn caller(request: &Parts) -> Result<Caller, ApiError> {
    let loopback = request
        .extensions
        .get::<ConnectInfo<SocketAddr>>()
        .is_some_and(|ConnectInfo(peer)| peer.ip().to_canonical().is_loopback());
    if !loopback {
        return Ok(Caller::Network);
    }
    let host = request
        .headers
        .get(header::HOST)
        .and_then(|host| host.to_str().ok())
        .filter(|host| is_local_host(host))
        .ok_or_else(|| ApiError::new(StatusCode::FORBIDDEN, "Use localhost to open this page"))?;
    let reads = matches!(request.method, Method::GET | Method::HEAD);
    let own_origin = format!("http://{host}");
    let mut origins = request.headers.get_all(header::ORIGIN).iter();
    if !reads && !origins.all(|origin| origin == own_origin.as_str()) {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "Another site cannot change this computer",
        ));
    }
    Ok(Caller::Local)
}

fn is_local_host(host: &str) -> bool {
    let name = match host.rsplit_once(':') {
        Some((name, port)) if port.bytes().all(|b| b.is_ascii_digit()) => name,
        _ => host,
    };
    matches!(name, "localhost" | "127.0.0.1" | "[::1]")
}

/// Guards the configuration routes. The signature covers the body, so it is read here.
async fn authorize(
    State(state): State<ClientState>,
    request: Request,
    next: Next,
) -> Result<Response, ApiError> {
    let (mut parts, body) = request.into_parts();
    let caller = caller(&parts)?;
    if caller == Caller::Network && state.shutdown_key.is_none() {
        return Err(ApiError {
            code: Some(KeepAwakeErrorCode::KeyMissing),
            ..ApiError::new(StatusCode::FORBIDDEN, "This client has no key configured")
        });
    }
    let body = axum::body::to_bytes(body, MAX_BODY_BYTES)
        .await
        .map_err(|_| ApiError::new(StatusCode::PAYLOAD_TOO_LARGE, "The request is too large"))?;
    match caller {
        Caller::Local if !body.is_empty() && !is_json(&parts.headers) => {
            return Err(ApiError::new(
                StatusCode::UNSUPPORTED_MEDIA_TYPE,
                "The body must be application/json",
            ));
        }
        Caller::Local => {}
        Caller::Network => authenticate(
            &state,
            parts.method.as_str(),
            parts.uri.path(),
            Some(&body),
            &parts.headers,
        )
        .await
        .map_err(|status| ApiError {
            code: Some(KeepAwakeErrorCode::KeyRejected),
            ..ApiError::new(status, "The signature is missing or not valid")
        })?,
    }
    parts.extensions.insert(caller);
    Ok(next.run(Request::from_parts(parts, Body::from(body))).await)
}

fn is_json(headers: &HeaderMap) -> bool {
    headers
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split(';').next())
        .is_some_and(|kind| kind.trim().eq_ignore_ascii_case("application/json"))
}

/// With a body, only a signature that covers it is valid.
async fn authenticate(
    state: &ClientState,
    method: &str,
    path: &str,
    body: Option<&[u8]>,
    headers: &HeaderMap,
) -> std::result::Result<(), StatusCode> {
    let key = state
        .shutdown_key
        .as_deref()
        .ok_or(StatusCode::UNAUTHORIZED)?;
    let signed = SignedRequestHeaders {
        timestamp: header_value(headers, TIMESTAMP_HEADER)?,
        nonce: header_value(headers, NONCE_HEADER)?,
        signature: header_value(headers, SIGNATURE_HEADER)?,
    };
    let mut guard = state.replay_guard.lock().await;
    let now = unix_timestamp();
    match body {
        Some(body) => guard.verify_with_body(key, method, path, body, &signed, now),
        None => guard.verify(key, method, path, &signed, now),
    }
    .map_err(|error| {
        warn!("rejected authenticated client request: {error}");
        StatusCode::UNAUTHORIZED
    })
}

fn header_value(headers: &HeaderMap, name: &'static str) -> Result<String, StatusCode> {
    headers
        .get(name)
        .and_then(|value| value.to_str().ok())
        .map(ToOwned::to_owned)
        .ok_or(StatusCode::UNAUTHORIZED)
}

struct ApiError {
    status: StatusCode,
    message: String,
    code: Option<KeepAwakeErrorCode>,
}

impl ApiError {
    fn new(status: StatusCode, message: impl Into<String>) -> Self {
        Self {
            status,
            message: message.into(),
            code: None,
        }
    }
}

impl From<keep_awake::Error> for ApiError {
    fn from(error: keep_awake::Error) -> Self {
        use keep_awake::Error;
        match error {
            Error::Invalid(message) => Self::new(StatusCode::BAD_REQUEST, message),
            Error::NotFound(message) => Self::new(StatusCode::NOT_FOUND, message),
            Error::Conflict(code, message) => Self {
                code: Some(code),
                ..Self::new(StatusCode::CONFLICT, message)
            },
            Error::Write(error) => {
                warn!("could not save keep-awake.toml: {error}");
                Self::new(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    format!("Could not save keep-awake.toml: {error}"),
                )
            }
        }
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let body = KeepAwakeError {
            message: self.message,
            code: self.code,
        };
        (self.status, Json(body)).into_response()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn health_check_returns_ok_json() {
        let response = health_check().await.into_response();
        assert_eq!(response.status(), StatusCode::OK);
    }
}
