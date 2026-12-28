use crate::models::{
    AccessHistory, DiscoveredDevice, Machine, NetworkInterface, ShutdownSetup, UpdateMachinePayload,
};
use gloo_net::http::{Request, Response};
use serde::de::DeserializeOwned;
use serde_json::Value;
use wakezilla_common::{
    KeepAwakeError, KeepAwakeView, NewHold, RemoteTurnOff, RemoteTurnOffRefusal, RunningProgram,
    UpdateKeepAwake,
};

const API_BASE: &str = "/api";

pub async fn upload_service_icon(bytes: &[u8]) -> Result<String, String> {
    let icon: wakezilla_common::UploadedServiceIcon = decode_response(
        Request::post("/api/service-icons")
            .header("content-type", "image/png")
            .body(js_sys::Uint8Array::from(bytes))
            .map_err(|error| error.to_string())?
            .send()
            .await
            .map_err(|error| error.to_string())?,
    )
    .await?;
    Ok(icon.icon_url)
}

pub async fn get_onboarding() -> Result<wakezilla_common::OnboardingState, String> {
    decode_response(
        Request::get("/api/onboarding")
            .send()
            .await
            .map_err(|e| e.to_string())?,
    )
    .await
}
pub async fn change_onboarding(
    action: &wakezilla_common::OnboardingAction,
) -> Result<wakezilla_common::OnboardingState, String> {
    decode_response(
        Request::put("/api/onboarding")
            .json(action)
            .map_err(|e| e.to_string())?
            .send()
            .await
            .map_err(|e| e.to_string())?,
    )
    .await
}
pub async fn register_client(
    machine: &Machine,
) -> Result<wakezilla_common::RegisteredMachine, String> {
    decode_response(
        Request::post("/api/onboarding/machines")
            .json(machine)
            .map_err(|e| e.to_string())?
            .send()
            .await
            .map_err(|e| e.to_string())?,
    )
    .await
}
pub async fn save_service(
    mac: &str,
    original: Option<&crate::models::PortForward>,
    service: &crate::models::PortForward,
) -> Result<Machine, String> {
    let response = if let Some(original) = original {
        Request::put(&machine_url(
            mac,
            &format!("/services/{}", original.local_port),
        ))
        .json(&wakezilla_common::EditService {
            expected: original.clone(),
            service: service.clone(),
        })
    } else {
        Request::post(&machine_url(mac, "/services")).json(service)
    }
    .map_err(|e| e.to_string())?
    .send()
    .await
    .map_err(|e| e.to_string())?;
    decode_response(response).await
}
pub async fn delete_service(
    mac: &str,
    service: &crate::models::PortForward,
) -> Result<Machine, String> {
    let response = Request::delete(&machine_url(
        mac,
        &format!("/services/{}", service.local_port),
    ))
    .json(&wakezilla_common::DeleteService {
        expected: service.clone(),
    })
    .map_err(|e| e.to_string())?
    .send()
    .await
    .map_err(|e| e.to_string())?;
    decode_response(response).await
}

pub async fn start_service_scan(
    mac: &str,
    payload: &crate::models::StartServiceScan,
) -> Result<crate::models::ServiceScan, String> {
    let response = Request::post(&machine_url(mac, "/service-scans"))
        .json(payload)
        .map_err(|e| e.to_string())?
        .send()
        .await
        .map_err(|e| e.to_string())?;
    decode_response(response).await
}

pub async fn latest_service_scan(mac: &str) -> Result<Option<crate::models::ServiceScan>, String> {
    let response = Request::get(&machine_url(mac, "/service-scans"))
        .send()
        .await
        .map_err(|e| e.to_string())?;
    decode_response(response).await
}

fn service_scan_url(id: &str, action: &str) -> String {
    format!(
        "{API_BASE}/service-scans/{}{action}",
        encode_path_segment(id)
    )
}

pub async fn get_service_scan(id: &str) -> Result<Option<crate::models::ServiceScan>, String> {
    let response = Request::get(&service_scan_url(id, ""))
        .send()
        .await
        .map_err(|e| e.to_string())?;
    if matches!(response.status(), 404 | 410) {
        return Ok(None);
    }
    decode_response(response).await.map(Some)
}

pub async fn cancel_service_scan(id: &str) -> Result<crate::models::ServiceScan, String> {
    let response = Request::post(&service_scan_url(id, "/cancel"))
        .send()
        .await
        .map_err(|e| e.to_string())?;
    decode_response(response).await
}

pub async fn import_services(
    id: &str,
    payload: &crate::models::ImportServices,
) -> Result<crate::models::ImportedServices, String> {
    let response = Request::post(&service_scan_url(id, "/import"))
        .json(payload)
        .map_err(|e| e.to_string())?
        .send()
        .await
        .map_err(|e| e.to_string())?;
    decode_response(response).await
}

fn encode_path_segment(segment: &str) -> String {
    let mut encoded = String::with_capacity(segment.len());
    for byte in segment.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                encoded.push(byte as char)
            }
            _ => {
                use std::fmt::Write as _;
                let _ = write!(&mut encoded, "%{byte:02X}");
            }
        }
    }
    encoded
}

fn machine_url(mac: &str, action: &str) -> String {
    format!("{API_BASE}/machines/{}{action}", encode_path_segment(mac))
}

fn response_error(status: u16, body: &Value) -> String {
    if let Some(errors) = body.get("errors").and_then(Value::as_object) {
        return errors
            .iter()
            .map(|(field, messages)| {
                let label = match field.as_str() {
                    "name" => "Name",
                    "mac" => "MAC address",
                    "ip" => "IP address",
                    "turn_off_port" => "Client port",
                    "port_forwards" => "Services",
                    _ => field,
                };
                let messages = messages
                    .as_array()
                    .map(|values| {
                        values
                            .iter()
                            .filter_map(Value::as_str)
                            .collect::<Vec<_>>()
                            .join(", ")
                    })
                    .unwrap_or_default();
                format!("{label}: {messages}")
            })
            .collect::<Vec<_>>()
            .join(". ");
    }
    body.get("error")
        .or_else(|| body.get("message"))
        .and_then(Value::as_str)
        .map(str::to_owned)
        .unwrap_or_else(|| format!("The operation could not be completed (HTTP {status})."))
}

async fn decode_response<T: DeserializeOwned>(response: Response) -> Result<T, String> {
    let status = response.status();
    let success = response.ok();
    let body = response
        .json::<Value>()
        .await
        .map_err(|_| format!("Invalid server response (HTTP {status})."))?;
    if !success {
        return Err(response_error(status, &body));
    }
    serde_json::from_value(body).map_err(|_| "The server returned unexpected data.".into())
}

pub async fn create_machine(machine: Machine) -> Result<(), String> {
    let response = Request::post(&format!("{API_BASE}/machines"))
        .json(&machine)
        .map_err(|e| e.to_string())?
        .send()
        .await
        .map_err(|e| e.to_string())?;
    decode_response::<Value>(response).await.map(|_| ())
}

pub async fn get_details_machine(mac: &str) -> Result<Machine, String> {
    let response = Request::get(&machine_url(mac, ""))
        .send()
        .await
        .map_err(|e| e.to_string())?;
    decode_response(response).await
}

pub async fn get_access_history(mac: &str) -> Result<AccessHistory, String> {
    let response = Request::get(&machine_url(mac, "/access-history"))
        .send()
        .await
        .map_err(|e| e.to_string())?;
    decode_response(response).await
}

pub async fn update_machine(mac: &str, payload: &UpdateMachinePayload) -> Result<(), String> {
    let response = Request::put(&machine_url(mac, ""))
        .json(payload)
        .map_err(|e| e.to_string())?
        .send()
        .await
        .map_err(|e| e.to_string())?;
    decode_response::<Value>(response).await.map(|_| ())
}

pub async fn delete_machine(mac: &str) -> Result<(), String> {
    let response = Request::delete(&format!("{API_BASE}/machines/delete"))
        .json(&serde_json::json!({"mac":mac}))
        .map_err(|e| e.to_string())?
        .send()
        .await
        .map_err(|e| e.to_string())?;
    decode_response::<Value>(response).await.map(|_| ())
}

pub async fn fetch_machines() -> Result<Vec<Machine>, String> {
    let response = Request::get(&format!("{API_BASE}/machines"))
        .send()
        .await
        .map_err(|e| e.to_string())?;
    decode_response(response).await
}

pub async fn fetch_interfaces() -> Result<Vec<NetworkInterface>, String> {
    let response = Request::get(&format!("{API_BASE}/interfaces"))
        .send()
        .await
        .map_err(|e| e.to_string())?;
    decode_response(response).await
}

pub async fn fetch_scan_network(device: String) -> Result<Vec<DiscoveredDevice>, String> {
    let request = Request::get(&format!("{API_BASE}/scan"));
    let request = if device.is_empty() {
        request
    } else {
        request.query([("interface", device.as_str())])
    };
    decode_response(request.send().await.map_err(|e| e.to_string())?).await
}

async fn machine_action(mac: &str, action: &str) -> Result<String, String> {
    let response = Request::post(&machine_url(mac, action))
        .send()
        .await
        .map_err(|e| e.to_string())?;
    let body: Value = decode_response(response).await?;
    Ok(body
        .get("message")
        .and_then(Value::as_str)
        .unwrap_or("Command sent.")
        .to_owned())
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TurnOffError {
    /// The machine is working. Only a forced request turns it off.
    Busy(RemoteTurnOffRefusal),
    Failed(String),
}

fn turn_off_error(status: u16, body: Value) -> TurnOffError {
    let message = response_error(status, &body);
    match serde_json::from_value(body) {
        Ok(refusal) if status == 409 => TurnOffError::Busy(refusal),
        _ => TurnOffError::Failed(message),
    }
}

pub async fn turn_off_machine(mac: &str, force: bool) -> Result<(), TurnOffError> {
    let failed = |error: gloo_net::Error| TurnOffError::Failed(error.to_string());
    let request = Request::post(&machine_url(mac, "/remote-turn-off"));
    let request = if force {
        request.json(&RemoteTurnOff { force })
    } else {
        request.build()
    };
    let response = request.map_err(failed)?.send().await.map_err(failed)?;
    if response.ok() {
        return Ok(());
    }
    let body = response.json().await.unwrap_or(Value::Null);
    Err(turn_off_error(response.status(), body))
}

/// Where the keep-awake routes are. It changes only the URLs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum KeepAwakeSource {
    /// A machine of the dashboard, through the proxy.
    Proxy { mac: String },
    /// The client that serves this page.
    Local,
}

impl KeepAwakeSource {
    fn url(&self, path: &str) -> String {
        match self {
            Self::Proxy { mac } => machine_url(mac, path),
            Self::Local => path.to_owned(),
        }
    }
}

fn keep_awake_error(status: u16, body: &Value) -> KeepAwakeError {
    KeepAwakeError {
        message: response_error(status, body),
        code: body
            .get("code")
            .and_then(|code| serde_json::from_value(code.clone()).ok()),
    }
}

/// `allowed` is an error status that the caller accepts as an answer.
async fn send_keep_awake(
    request: Result<Request, gloo_net::Error>,
    allowed: Option<u16>,
) -> Result<Response, KeepAwakeError> {
    let failed = |_| KeepAwakeError {
        message: "Wakezilla did not answer. Check that it is running.".into(),
        code: None,
    };
    let response = request.map_err(failed)?.send().await.map_err(failed)?;
    if response.ok() || allowed == Some(response.status()) {
        return Ok(response);
    }
    let body = response.json().await.unwrap_or(Value::Null);
    Err(keep_awake_error(response.status(), &body))
}

async fn fetch_keep_awake<T: DeserializeOwned>(
    request: Result<Request, gloo_net::Error>,
) -> Result<T, KeepAwakeError> {
    let response = send_keep_awake(request, None).await?;
    response.json().await.map_err(|_| KeepAwakeError {
        message: "The server returned unexpected data.".into(),
        code: None,
    })
}

pub async fn get_keep_awake(source: &KeepAwakeSource) -> Result<KeepAwakeView, KeepAwakeError> {
    fetch_keep_awake(Request::get(&source.url("/keep-awake")).build()).await
}

pub async fn save_keep_awake(
    source: &KeepAwakeSource,
    update: &UpdateKeepAwake,
) -> Result<KeepAwakeView, KeepAwakeError> {
    fetch_keep_awake(Request::put(&source.url("/keep-awake")).json(update)).await
}

pub async fn get_programs(source: &KeepAwakeSource) -> Result<Vec<RunningProgram>, KeepAwakeError> {
    fetch_keep_awake(Request::get(&source.url("/processes")).build()).await
}

pub async fn create_hold(source: &KeepAwakeSource, hold: &NewHold) -> Result<(), KeepAwakeError> {
    send_keep_awake(Request::post(&source.url("/holds")).json(hold), None)
        .await
        .map(|_| ())
}

pub async fn release_hold(source: &KeepAwakeSource, id: u64) -> Result<(), KeepAwakeError> {
    // 404: the hold already ended.
    let request = Request::delete(&source.url(&format!("/holds/{id}"))).build();
    send_keep_awake(request, Some(404)).await.map(|_| ())
}
pub async fn wake_machine(mac: &str) -> Result<String, String> {
    machine_action(mac, "/wake").await
}

#[derive(serde::Deserialize)]
struct MachineStatus {
    is_on: bool,
}

pub async fn get_machine_status(mac: &str) -> Result<bool, String> {
    let response = Request::get(&machine_url(mac, "/is-on"))
        .send()
        .await
        .map_err(|e| e.to_string())?;
    Ok(decode_response::<MachineStatus>(response).await?.is_on)
}

pub async fn get_shutdown_setup(mac: &str) -> Result<ShutdownSetup, String> {
    let response = Request::get(&machine_url(mac, "/shutdown-setup"))
        .send()
        .await
        .map_err(|e| e.to_string())?;
    decode_response(response).await
}

pub async fn verify_shutdown_setup(mac: &str) -> Result<ShutdownSetup, String> {
    let response = Request::post(&machine_url(mac, "/shutdown-setup/verify"))
        .send()
        .await
        .map_err(|e| e.to_string())?;
    decode_response(response).await
}

pub async fn rotate_shutdown_key(mac: &str) -> Result<ShutdownSetup, String> {
    let response = Request::post(&machine_url(mac, "/shutdown-setup/rotate"))
        .send()
        .await
        .map_err(|e| e.to_string())?;
    decode_response(response).await
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn machine_urls_use_current_origin_and_escape_identifiers() {
        assert_eq!(
            machine_url("AA:BB/CC", "/wake"),
            "/api/machines/AA%3ABB%2FCC/wake"
        );
    }
    #[test]
    fn the_keep_awake_source_changes_only_the_url() {
        let proxy = KeepAwakeSource::Proxy {
            mac: "AA:BB".into(),
        };
        assert_eq!(proxy.url("/holds/3"), "/api/machines/AA%3ABB/holds/3");
        assert_eq!(KeepAwakeSource::Local.url("/holds/3"), "/holds/3");
    }
    #[test]
    fn only_a_busy_answer_can_be_forced() {
        let busy = serde_json::json!({"message":"Busy","state":"busy","reasons":["process a"]});
        assert!(matches!(
            turn_off_error(409, busy.clone()),
            TurnOffError::Busy(refusal) if refusal.reasons == ["process a"]
        ));
        assert_eq!(
            turn_off_error(502, busy),
            TurnOffError::Failed("Busy".into())
        );
        assert!(matches!(
            turn_off_error(409, Value::Null),
            TurnOffError::Failed(_)
        ));
    }
    #[test]
    fn an_unknown_error_code_keeps_the_message() {
        let error = keep_awake_error(409, &serde_json::json!({"message":"No","code":"new_code"}));
        assert_eq!((error.message.as_str(), error.code), ("No", None));
    }
    #[test]
    fn offline_json_is_not_confused_with_http_success() {
        let status: MachineStatus =
            serde_json::from_value(serde_json::json!({"is_on":false})).unwrap();
        assert!(!status.is_on);
    }
    #[test]
    fn api_errors_preserve_actionable_server_details() {
        assert_eq!(
            response_error(500, &serde_json::json!({"error":"Failed to save machines"})),
            "Failed to save machines"
        );
        assert!(
            response_error(
                400,
                &serde_json::json!({"errors":{"mac":["Invalid MAC address"]}})
            )
            .contains("MAC address")
        );
    }
}
