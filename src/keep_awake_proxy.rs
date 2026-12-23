//! Relays the keep-awake routes of the dashboard to the client on each machine.

use axum::{
    body::Bytes,
    extract::{rejection::BytesRejection, DefaultBodyLimit, Path, State},
    http::{
        header::{CONTENT_TYPE, X_CONTENT_TYPE_OPTIONS},
        HeaderMap, HeaderValue, Method, StatusCode,
    },
    middleware::map_response,
    response::{IntoResponse, Response},
    routing::{delete, get, post},
    Json, Router,
};
use wakezilla_common::{KeepAwakeError, KeepAwakeErrorCode};

use crate::forward::{self, ClientVerification};
use crate::shutdown_auth::sign_request_with_body;
use crate::web::AppState;

const BODY_LIMIT: usize = 64 * 1024;
const ANSWER_LIMIT: usize = 1024 * 1024;

/// Keep these routes outside the permissive CORS layer: another site must not read which
/// programs run or change what keeps a machine on.
pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/machines/:mac/keep-awake", get(rules).put(save_rules))
        .route("/api/machines/:mac/processes", get(processes))
        .route("/api/machines/:mac/holds", post(create_hold))
        .route("/api/machines/:mac/holds/:id", delete(release_hold))
        .layer(DefaultBodyLimit::max(BODY_LIMIT))
        .layer(map_response(as_json))
}

/// A client must not make the browser show a page with the origin of the dashboard.
async fn as_json(mut response: Response) -> Response {
    let headers = response.headers_mut();
    headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
    headers.insert(X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    response
}

struct RelayError(StatusCode, KeepAwakeError);

impl RelayError {
    fn new(status: StatusCode, message: impl Into<String>) -> Self {
        Self(
            status,
            KeepAwakeError {
                message: message.into(),
                code: None,
            },
        )
    }

    fn with_code(code: KeepAwakeErrorCode) -> Self {
        let (status, message) = match code {
            KeepAwakeErrorCode::KeyMissing => (
                StatusCode::FORBIDDEN,
                "Set up the Wakezilla client on this machine first.",
            ),
            KeepAwakeErrorCode::KeyRejected => (
                StatusCode::BAD_GATEWAY,
                "The machine rejected the request. Check that both sides use the same key and that both clocks are correct.",
            ),
            KeepAwakeErrorCode::OutdatedClient => (
                StatusCode::NOT_IMPLEMENTED,
                "The Wakezilla client on this machine is too old. Update it.",
            ),
            _ => (
                StatusCode::BAD_GATEWAY,
                "The machine did not answer. Check that it is on.",
            ),
        };
        let mut error = Self::new(status, message);
        error.1.code = Some(code);
        error
    }
}

impl IntoResponse for RelayError {
    fn into_response(self) -> Response {
        (self.0, Json(self.1)).into_response()
    }
}

type RelayResult = Result<Response, RelayError>;

async fn rules(State(state): State<AppState>, Path(mac): Path<String>) -> RelayResult {
    relay(&state, &mac, Method::GET, "/keep-awake", Bytes::new()).await
}

async fn save_rules(
    State(state): State<AppState>,
    Path(mac): Path<String>,
    headers: HeaderMap,
    body: Result<Bytes, BytesRejection>,
) -> RelayResult {
    let body = json_body(&headers, body)?;
    relay(&state, &mac, Method::PUT, "/keep-awake", body).await
}

async fn processes(State(state): State<AppState>, Path(mac): Path<String>) -> RelayResult {
    relay(&state, &mac, Method::GET, "/processes", Bytes::new()).await
}

async fn create_hold(
    State(state): State<AppState>,
    Path(mac): Path<String>,
    headers: HeaderMap,
    body: Result<Bytes, BytesRejection>,
) -> RelayResult {
    let body = json_body(&headers, body)?;
    relay(&state, &mac, Method::POST, "/holds", body).await
}

async fn release_hold(
    State(state): State<AppState>,
    Path((mac, id)): Path<(String, String)>,
) -> RelayResult {
    // The number becomes a part of the signed path, so it must be only a number.
    let id: u64 = id
        .parse()
        .map_err(|_| RelayError::new(StatusCode::NOT_FOUND, "Hold not found."))?;
    let path = format!("/holds/{id}");
    relay(&state, &mac, Method::DELETE, &path, Bytes::new()).await
}

/// A browser sends any other content type to another site without asking first.
pub(crate) fn is_json(headers: &HeaderMap) -> bool {
    headers
        .get(CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split(';').next())
        .is_some_and(|kind| kind.trim().eq_ignore_ascii_case("application/json"))
}

fn json_body(
    headers: &HeaderMap,
    body: Result<Bytes, BytesRejection>,
) -> Result<Bytes, RelayError> {
    if !is_json(headers) {
        return Err(RelayError::new(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "Send a JSON body.",
        ));
    }
    body.map_err(|error| RelayError::new(error.status(), error.body_text()))
}

async fn relay(
    state: &AppState,
    mac: &str,
    method: Method,
    path: &str,
    body: Bytes,
) -> RelayResult {
    let machine = state
        .machines
        .read()
        .await
        .iter()
        .find(|machine| machine.mac == mac)
        .cloned()
        .ok_or_else(|| RelayError::new(StatusCode::NOT_FOUND, "Machine not found."))?;
    let (true, Some(port), Some(key)) = (
        machine.can_be_turned_off,
        machine.turn_off_port,
        machine.shutdown_auth_key.as_deref(),
    ) else {
        return Err(RelayError::with_code(KeepAwakeErrorCode::KeyMissing));
    };

    // The client does not check signatures from its own computer, so check the key here.
    // Without this, anybody could register 127.0.0.1 and change the rules of this computer.
    if forward::is_this_computer(machine.ip.into()) {
        let code = match forward::verify_remote_client(&machine.ip.to_string(), port, key).await {
            ClientVerification::Verified => None,
            ClientVerification::KeyMismatch => Some(KeepAwakeErrorCode::KeyRejected),
            ClientVerification::Outdated => Some(KeepAwakeErrorCode::OutdatedClient),
            ClientVerification::Unreachable => Some(KeepAwakeErrorCode::Unreachable),
        };
        if let Some(code) = code {
            return Err(RelayError::with_code(code));
        }
    }

    let signed = sign_request_with_body(key, method.as_str(), path, &body)
        .map_err(|_| RelayError::with_code(KeepAwakeErrorCode::KeyRejected))?;
    let unreachable = |error: anyhow::Error| {
        tracing::warn!("Keep-awake request to {mac} failed: {error}");
        RelayError::with_code(KeepAwakeErrorCode::Unreachable)
    };
    let request = forward::machine_http_client()
        .map_err(|error| unreachable(error.into()))?
        .request(method, format!("http://{}:{port}{path}", machine.ip))
        .header(CONTENT_TYPE, "application/json")
        .body(body);
    let answer = forward::add_signature(request, signed)
        .send()
        .await
        .map_err(|error| unreachable(error.into()))?;
    let status = answer.status();
    let body = forward::read_body(answer, ANSWER_LIMIT)
        .await
        .map_err(unreachable)?;
    match status {
        StatusCode::UNAUTHORIZED => Err(RelayError::with_code(KeepAwakeErrorCode::KeyRejected)),
        StatusCode::NOT_FOUND if body.is_empty() => {
            Err(RelayError::with_code(KeepAwakeErrorCode::OutdatedClient))
        }
        _ => Ok((status, body).into_response()),
    }
}
