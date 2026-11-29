use axum::{
    body::{to_bytes, Body},
    http::{Request, StatusCode},
};
use serde_json::{json, Value};
use std::{collections::HashMap, sync::Arc, time::Duration};
use tempfile::TempDir;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
    sync::RwLock,
};
use tower::ServiceExt;
use wakezilla::{
    config::Config,
    forward::TurnOffLimiter,
    proxy_server::api_routes,
    service_discovery::ServiceScanManager,
    web::{self, AppState},
};

const MAC: &str = "02:00:00:00:55:01";
fn state(dir: &TempDir) -> AppState {
    let mut config = Config::default();
    config.storage.machines_db_path = dir
        .path()
        .join("machines.json")
        .to_string_lossy()
        .into_owned();
    AppState {
        machines: Arc::new(RwLock::new(vec![])),
        proxies: Arc::new(RwLock::new(HashMap::new())),
        service_scans: Arc::new(ServiceScanManager::new(config.discovery.clone())),
        config: Arc::new(config),
        turn_off_limiter: Arc::new(TurnOffLimiter::new()),
        monitor_handle: Arc::new(std::sync::Mutex::new(None)),
        access_log: Arc::new(RwLock::new(wakezilla::access_log::AccessLog::new(20))),
    }
}
fn draft() -> Value {
    json!({"name":"Test machine","machine_type":"server","mac":MAC,"ip":"127.0.0.1","description":null,"turn_off_port":3001,"can_be_turned_off":true,"inactivity_period":60,"port_forwards":[]})
}
async fn request(s: &AppState, method: &str, path: &str, body: Value) -> (StatusCode, Value) {
    let r = api_routes(s.clone())
        .oneshot(
            Request::builder()
                .method(method)
                .uri(path)
                .header("content-type", "application/json")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    let code = r.status();
    let bytes = to_bytes(r.into_body(), 1_000_000).await.unwrap();
    (code, serde_json::from_slice(&bytes).unwrap())
}
async fn registered(s: &AppState) {
    assert_eq!(
        request(s, "POST", "/api/onboarding/machines", draft())
            .await
            .0,
        StatusCode::OK
    );
}
fn services() -> String {
    format!("/api/machines/{MAC}/services")
}
async fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0")
        .await
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

fn icon_png(width: u32, height: u32, color: u8) -> Vec<u8> {
    let mut bytes = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut bytes, width, height);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header().unwrap();
        writer
            .write_image_data(&vec![color; width as usize * height as usize * 4])
            .unwrap();
    }
    bytes
}

async fn upload_icon(s: &AppState, bytes: Vec<u8>) -> (StatusCode, Value) {
    let response = api_routes(s.clone())
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/service-icons")
                .header("content-type", "image/png")
                .body(Body::from(bytes))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 1_000_000).await.unwrap();
    (status, serde_json::from_slice(&bytes).unwrap())
}

#[tokio::test]
async fn custom_icon_survives_restart_and_service_port_changes() {
    let dir = TempDir::new().unwrap();
    let s = state(&dir);
    registered(&s).await;
    let png = icon_png(48, 32, 200);
    let (status, uploaded) = upload_icon(&s, png.clone()).await;
    assert_eq!(status, StatusCode::CREATED);
    let icon_url = uploaded["icon_url"].as_str().unwrap();
    assert!(wakezilla_common::is_custom_service_icon_url(icon_url));
    assert_eq!(upload_icon(&s, png.clone()).await.1, uploaded);
    let service = json!({"name":"My shell","local_port":free_port().await,"target_port":22,"protocol":"tcp","icon_url":icon_url});
    let (status, saved) = request(&s, "POST", &services(), service).await;
    assert_eq!(status, StatusCode::OK);
    let expected = saved["port_forwards"][0].clone();
    let mut changed = expected.clone();
    changed["name"] = json!("Renamed shell");
    changed["local_port"] = json!(free_port().await);
    changed["target_port"] = json!(2222);
    let (status, saved) = request(
        &s,
        "PUT",
        &format!("{}/{}", services(), expected["local_port"]),
        json!({"expected":expected,"service":changed}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(saved["port_forwards"][0]["icon_url"], icon_url);
    let restarted = state(&dir);
    *restarted.machines.write().await = web::load_machines_with_config(&s.config).unwrap();
    let response = api_routes(restarted.clone())
        .oneshot(
            Request::builder()
                .uri(icon_url)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()["content-type"], "image/png");
    assert_eq!(response.headers()["x-content-type-options"], "nosniff");
    assert_eq!(
        response.headers()["cache-control"],
        "public, max-age=31536000, immutable"
    );
    let etag = response.headers()["etag"].clone();
    assert_eq!(
        to_bytes(response.into_body(), 1_000_000)
            .await
            .unwrap()
            .as_ref(),
        png
    );
    let response = api_routes(restarted.clone())
        .oneshot(
            Request::builder()
                .uri(icon_url)
                .header("if-none-match", etag)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::NOT_MODIFIED);
    assert_eq!(
        restarted.machines.read().await[0].port_forwards[0]
            .icon_url
            .as_deref(),
        Some(icon_url)
    );
}

#[tokio::test]
async fn editing_can_replace_an_icon_and_restore_automatic_selection() {
    let dir = TempDir::new().unwrap();
    let s = state(&dir);
    registered(&s).await;
    let first = upload_icon(&s, icon_png(32, 32, 150)).await.1;
    let second = upload_icon(&s, icon_png(64, 32, 100)).await.1;
    let port = free_port().await;
    let (_, mut saved) = request(
        &s,
        "POST",
        &services(),
        json!({"name":"SSH","local_port":port,"target_port":22,"icon_url":first["icon_url"]}),
    )
    .await;
    for replacement in [second["icon_url"].clone(), Value::Null] {
        let expected = saved["port_forwards"][0].clone();
        let mut service = expected.clone();
        service["icon_url"] = replacement.clone();
        let (status, updated) = request(
            &s,
            "PUT",
            &format!("{}/{port}", services()),
            json!({"expected":expected,"service":service}),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(updated["port_forwards"][0]["icon_url"], replacement);
        saved = updated;
    }
    assert!(
        web::load_machines_with_config(&s.config).unwrap()[0].port_forwards[0]
            .icon_url
            .is_none()
    );
}

#[tokio::test]
async fn icon_upload_rejects_invalid_or_truncated_images_without_writing_files() {
    let dir = TempDir::new().unwrap();
    let s = state(&dir);
    let valid = icon_png(32, 32, 200);
    for bytes in [
        vec![],
        b"<svg onload='alert(1)'/>".to_vec(),
        valid[..30].to_vec(),
        b"not a PNG".to_vec(),
    ] {
        assert_eq!(upload_icon(&s, bytes).await.0, StatusCode::BAD_REQUEST);
    }
    assert!(!dir.path().join("machines.service-icons").exists());
}

#[tokio::test]
async fn icon_upload_enforces_body_and_decoded_image_limits() {
    let dir = TempDir::new().unwrap();
    let s = state(&dir);
    assert_eq!(
        upload_icon(&s, vec![0; wakezilla_common::MAX_SERVICE_ICON_BYTES + 1])
            .await
            .0,
        StatusCode::PAYLOAD_TOO_LARGE
    );
    assert_eq!(
        upload_icon(&s, icon_png(257, 32, 200)).await.0,
        StatusCode::BAD_REQUEST
    );
    assert!(!dir.path().join("machines.service-icons").exists());
}

#[tokio::test]
async fn icon_upload_reports_storage_failures_and_can_be_retried() {
    let dir = TempDir::new().unwrap();
    let s = state(&dir);
    let cache = dir.path().join("machines.service-icons");
    std::fs::write(&cache, b"occupied").unwrap();
    let png = icon_png(32, 32, 200);
    assert_eq!(
        upload_icon(&s, png.clone()).await.0,
        StatusCode::INTERNAL_SERVER_ERROR
    );
    assert_eq!(std::fs::read(&cache).unwrap(), b"occupied");
    std::fs::remove_file(cache).unwrap();
    assert_eq!(upload_icon(&s, png).await.0, StatusCode::CREATED);
}

#[tokio::test]
async fn service_icons_must_reference_canonical_uploaded_images() {
    let dir = TempDir::new().unwrap();
    let s = state(&dir);
    registered(&s).await;
    for icon_url in [
        "https://example.com/icon.png",
        "data:image/png;base64,AAAA",
        "/api/service-icons/custom-../config",
        "/api/service-icons/custom-ABC",
    ] {
        let service = json!({"name":"Shell","local_port":free_port().await,"target_port":22,"icon_url":icon_url});
        assert_eq!(
            request(&s, "POST", &services(), service).await.0,
            StatusCode::BAD_REQUEST
        );
    }
    assert!(s.machines.read().await[0].port_forwards.is_empty());
}

#[tokio::test]
async fn skip_survives_restart_and_zero_machines() {
    let dir = TempDir::new().unwrap();
    let s = state(&dir);
    assert_eq!(
        request(&s, "GET", "/api/onboarding", Value::Null).await.1["disposition"],
        "welcome"
    );
    assert_eq!(
        request(&s, "PUT", "/api/onboarding", json!({"action":"skip"}))
            .await
            .1["disposition"],
        "skipped"
    );
    assert_eq!(
        request(&state(&dir), "GET", "/api/onboarding", Value::Null)
            .await
            .1["disposition"],
        "skipped"
    );
}
#[tokio::test]
async fn registration_is_idempotent_and_keeps_authentication_key() {
    let dir = TempDir::new().unwrap();
    let s = state(&dir);
    registered(&s).await;
    let key = s.machines.read().await[0].shutdown_auth_key.clone();
    registered(&s).await;
    let machines = s.machines.read().await;
    assert_eq!(machines.len(), 1);
    assert_eq!(machines[0].inactivity_period, 0);
    assert_eq!(machines[0].shutdown_auth_key, key);
    assert!(!machines[0].shutdown_auth_verified);
    drop(machines);
    let restarted = state(&dir);
    *restarted.machines.write().await = web::load_machines_with_config(&s.config).unwrap();
    assert_eq!(
        request(&restarted, "GET", "/api/onboarding", Value::Null)
            .await
            .1["pending_machine"]["mac"],
        MAC
    );
}
#[tokio::test]
async fn completion_requires_authenticated_client_and_is_independent_of_machine_count() {
    let dir = TempDir::new().unwrap();
    let s = state(&dir);
    registered(&s).await;
    let action = json!({"action":"complete","mac":MAC});
    assert_eq!(
        request(&s, "PUT", "/api/onboarding", action.clone())
            .await
            .0,
        StatusCode::CONFLICT
    );
    s.machines.write().await[0].shutdown_auth_verified = true;
    assert_eq!(
        request(&s, "PUT", "/api/onboarding", action).await.1["disposition"],
        "completed"
    );
    s.machines.write().await.clear();
    assert_eq!(
        request(&s, "GET", "/api/onboarding", Value::Null).await.1["disposition"],
        "completed"
    );
}
#[tokio::test]
async fn established_installation_does_not_restart_onboarding_after_last_machine_removal() {
    let dir = TempDir::new().unwrap();
    let s = state(&dir);
    let machine: web::Machine = serde_json::from_value(draft()).unwrap();
    s.machines.write().await.push(machine);
    assert_eq!(
        request(&s, "GET", "/api/onboarding", Value::Null).await.1["disposition"],
        "completed"
    );
    s.machines.write().await.clear();
    assert_eq!(
        request(&s, "GET", "/api/onboarding", Value::Null).await.1["disposition"],
        "completed"
    );
}
#[tokio::test]
async fn failed_machine_save_can_be_retried_without_losing_the_pending_draft() {
    let dir = TempDir::new().unwrap();
    let s = state(&dir);
    std::fs::create_dir(dir.path().join("machines.json")).unwrap();
    assert_eq!(
        request(&s, "POST", "/api/onboarding/machines", draft())
            .await
            .0,
        StatusCode::INTERNAL_SERVER_ERROR
    );
    assert!(s.machines.read().await.is_empty());
    assert_eq!(
        request(&s, "GET", "/api/onboarding", Value::Null).await.1["pending_machine"]["mac"],
        MAC
    );
    std::fs::remove_dir(dir.path().join("machines.json")).unwrap();
    registered(&s).await;
}

async fn echo_service(label: &'static str) -> (u16, tokio::task::JoinHandle<()>) {
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = l.local_addr().unwrap().port();
    let task = tokio::spawn(async move {
        while let Ok((mut socket, _)) = l.accept().await {
            tokio::spawn(async move {
                let mut b = [0; 2048];
                if socket.read(&mut b).await.unwrap_or(0) > 0 {
                    let response = format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{label}",
                        label.len()
                    );
                    let _ = socket.write_all(response.as_bytes()).await;
                }
            });
        }
    });
    (port, task)
}
async fn get_forward(port: u16) -> String {
    reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(3))
        .build()
        .unwrap()
        .get(format!("http://127.0.0.1:{port}"))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap()
}
async fn stop(s: &AppState) {
    for sender in s.proxies.write().await.drain().map(|(_, s)| s) {
        let _ = sender.send(false);
    }
}
#[tokio::test]
async fn service_edits_reuse_the_socket_and_forward_to_the_current_target() {
    let dir = TempDir::new().unwrap();
    let s = state(&dir);
    registered(&s).await;
    let (first, a) = echo_service("first").await;
    let (second, b) = echo_service("second").await;
    let local = free_port().await;
    let original = json!({"name":"Service","local_port":local,"target_port":first,"protocol":"http","name_source":"manual"});
    assert_eq!(
        request(&s, "POST", &services(), original.clone()).await.0,
        StatusCode::OK
    );
    assert_eq!(get_forward(local).await, "first");
    let mut edited = original.clone();
    edited["target_port"] = json!(second);
    edited["name"] = json!("Renamed service");
    let path = format!("{}/{local}", services());
    let (code, updated) = request(
        &s,
        "PUT",
        &path,
        json!({"expected":original,"service":edited}),
    )
    .await;
    assert_eq!(code, StatusCode::OK, "{updated}");
    assert_eq!(get_forward(local).await, "second");
    let (_, history) = request(
        &s,
        "GET",
        &format!("/api/machines/{MAC}/access-history"),
        Value::Null,
    )
    .await;
    assert_eq!(
        history["services"][0]["visits"].as_array().unwrap().len(),
        2
    );
    assert!(history["services"][0]["visits"]
        .as_array()
        .unwrap()
        .iter()
        .all(|visit| visit["client_ip"] == "127.0.0.1"));
    assert_eq!(updated["port_forwards"][0]["name"], "Renamed service");
    assert_eq!(
        web::load_machines_with_config(&s.config).unwrap()[0].port_forwards[0].target_port,
        second
    );
    stop(&s).await;
    a.abort();
    b.abort();
}
#[tokio::test]
async fn occupied_ports_and_stale_editors_leave_the_existing_service_working() {
    let dir = TempDir::new().unwrap();
    let s = state(&dir);
    registered(&s).await;
    let (target, task) = echo_service("working").await;
    let local = free_port().await;
    let service = json!({"name":"Original","local_port":local,"target_port":target,"protocol":"http","name_source":"manual"});
    assert_eq!(
        request(&s, "POST", &services(), service.clone()).await.0,
        StatusCode::OK
    );
    let occupied = TcpListener::bind("0.0.0.0:0").await.unwrap();
    let mut changed = service.clone();
    changed["local_port"] = json!(occupied.local_addr().unwrap().port());
    let path = format!("{}/{local}", services());
    assert_eq!(
        request(
            &s,
            "PUT",
            &path,
            json!({"expected":service,"service":changed})
        )
        .await
        .0,
        StatusCode::CONFLICT
    );
    assert_eq!(get_forward(local).await, "working");
    let mut stale = service.clone();
    stale["name"] = json!("stale");
    assert_eq!(
        request(&s, "DELETE", &path, json!({"expected":stale}))
            .await
            .0,
        StatusCode::CONFLICT
    );
    assert_eq!(
        request(&s, "DELETE", &path, json!({"expected":service}))
            .await
            .0,
        StatusCode::OK
    );
    assert!(s.machines.read().await[0].port_forwards.is_empty());
    stop(&s).await;
    task.abort();
}
#[tokio::test]
async fn failed_service_persistence_keeps_previous_listener_and_mapping() {
    let dir = TempDir::new().unwrap();
    let s = state(&dir);
    registered(&s).await;
    let (target, task) = echo_service("original").await;
    let local = free_port().await;
    let service = json!({"name":"Original","local_port":local,"target_port":target,"protocol":"http","name_source":"manual"});
    assert_eq!(
        request(&s, "POST", &services(), service.clone()).await.0,
        StatusCode::OK
    );
    let path = dir.path().join("machines.json");
    std::fs::remove_file(&path).unwrap();
    std::fs::create_dir(&path).unwrap();
    let mut changed = service.clone();
    changed["name"] = json!("Unsaved");
    assert_eq!(
        request(
            &s,
            "PUT",
            &format!("{}/{local}", services()),
            json!({"expected":service,"service":changed})
        )
        .await
        .0,
        StatusCode::INTERNAL_SERVER_ERROR
    );
    assert_eq!(s.machines.read().await[0].port_forwards[0].name, "Original");
    assert_eq!(get_forward(local).await, "original");
    stop(&s).await;
    task.abort();
}

#[tokio::test]
async fn machine_identity_changes_preserve_omitted_services_and_live_forwarding() {
    let dir = TempDir::new().unwrap();
    let s = state(&dir);
    registered(&s).await;
    let (target, task) = echo_service("preserved").await;
    let local = free_port().await;
    let service = json!({"name":"Service","local_port":local,"target_port":target,"protocol":"http","name_source":"manual"});
    assert_eq!(
        request(&s, "POST", &services(), service).await.0,
        StatusCode::OK
    );
    let mut payload = draft();
    payload.as_object_mut().unwrap().remove("port_forwards");
    payload["inactivity_period"] = json!(0);
    payload["mac"] = json!("02:00:00:00:55:02");
    payload["name"] = json!("Renamed machine");
    assert_eq!(
        request(&s, "PUT", &format!("/api/machines/{MAC}"), payload)
            .await
            .0,
        StatusCode::OK
    );
    assert_eq!(get_forward(local).await, "preserved");
    let stored = web::load_machines_with_config(&s.config).unwrap();
    assert_eq!(stored[0].port_forwards.len(), 1);
    assert_eq!(stored[0].mac, "02:00:00:00:55:02");
    stop(&s).await;
    task.abort();
}

#[tokio::test]
async fn dashboard_port_is_reserved_even_without_a_running_http_listener() {
    let dir = TempDir::new().unwrap();
    let s = state(&dir);
    registered(&s).await;
    let service = json!({"name":"Invalid mapping","local_port":s.config.server.proxy_port,"target_port":8080,"protocol":"http","name_source":"manual"});
    assert_eq!(
        request(&s, "POST", &services(), service).await.0,
        StatusCode::CONFLICT
    );
    assert!(s.machines.read().await[0].port_forwards.is_empty());
}

#[tokio::test]
async fn damaged_existing_storage_is_not_treated_as_a_new_installation() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("machines.json");
    let bytes = b"invalid existing data";
    std::fs::write(&path, bytes).unwrap();
    let mut config = Config::default();
    config.storage.machines_db_path = path.to_string_lossy().into_owned();
    assert!(
        wakezilla::proxy_server::start_with_shutdown(config, std::future::ready(()))
            .await
            .is_err()
    );
    assert_eq!(std::fs::read(path).unwrap(), bytes);
}

#[tokio::test]
async fn completing_one_client_does_not_discard_a_newer_pending_setup() {
    let dir = TempDir::new().unwrap();
    let s = state(&dir);
    registered(&s).await;
    let mut second = draft();
    second["mac"] = json!("02:00:00:00:55:02");
    assert_eq!(
        request(&s, "POST", "/api/onboarding/machines", second)
            .await
            .0,
        StatusCode::OK
    );
    s.machines.write().await[0].shutdown_auth_verified = true;
    let (_, progress) = request(
        &s,
        "PUT",
        "/api/onboarding",
        json!({"action":"complete","mac":MAC}),
    )
    .await;
    assert_eq!(progress["disposition"], "completed");
    assert_eq!(progress["pending_machine"]["mac"], "02:00:00:00:55:02");
}

#[tokio::test]
async fn fresh_storage_starts_onboarding_but_damaged_storage_still_fails() {
    let dir = TempDir::new().unwrap();
    let mut config = Config::default();
    config.server.proxy_port = free_port().await;
    config.storage.machines_db_path = dir
        .path()
        .join("missing.json")
        .to_string_lossy()
        .into_owned();
    config.storage.access_history_path = dir
        .path()
        .join("history.json")
        .to_string_lossy()
        .into_owned();
    let (stop, stopped) = tokio::sync::oneshot::channel();
    let port = config.server.proxy_port;
    let server_config = config.clone();
    let server = tokio::spawn(wakezilla::proxy_server::start_with_shutdown(
        server_config,
        async {
            let _ = stopped.await;
        },
    ));
    let response = tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if let Ok(response) =
                reqwest::get(format!("http://127.0.0.1:{port}/api/onboarding")).await
            {
                break response;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert!(response.status().is_success());
    assert_eq!(
        response.json::<Value>().await.unwrap()["disposition"],
        "welcome"
    );
    stop.send(()).unwrap();
    tokio::time::timeout(Duration::from_secs(3), server)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    std::fs::write(&config.storage.machines_db_path, b"broken database").unwrap();
    assert!(
        wakezilla::proxy_server::start_with_shutdown(config, async {})
            .await
            .is_err()
    );
}

#[tokio::test]
async fn delayed_proxy_start_uses_the_committed_target_and_keeps_the_edited_listener() {
    let dir = TempDir::new().unwrap();
    let s = state(&dir);
    registered(&s).await;
    let (target, server) = echo_service("CURRENT TARGET").await;
    let local = free_port().await;
    let stale = s.machines.read().await[0].clone();
    web::start_proxy_if_configured(&stale, &s);
    let (status, _) = request(
        &s,
        "POST",
        &services(),
        json!({"name":"Updated","local_port":local,"target_port":target,"protocol":"tcp"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    // The queued startup now runs after the service edit has installed a listener.
    tokio::task::yield_now().await;
    assert_eq!(get_forward(local).await, "CURRENT TARGET");
    server.abort();
    for sender in s.proxies.read().await.values() {
        sender.send_replace(false);
    }
}

#[test]
fn default_scan_deadline_can_cover_all_filtered_tcp_ports() {
    let config = wakezilla::config::DiscoveryConfig::default();
    let waves = 65535u64.div_ceil(config.concurrency as u64);
    assert!(config.max_duration_secs * 1000 > waves * config.connect_timeout_ms + 60_000);
}

#[tokio::test]
async fn renamed_pending_machine_can_complete_setup_without_an_intermediate_refresh() {
    let dir = TempDir::new().unwrap();
    let s = state(&dir);
    registered(&s).await;
    let renamed_mac = "02:00:00:00:55:02";
    let mut renamed = draft();
    renamed["mac"] = json!(renamed_mac);
    assert_eq!(
        request(&s, "PUT", &format!("/api/machines/{MAC}"), renamed)
            .await
            .0,
        StatusCode::OK
    );
    s.machines.write().await[0].shutdown_auth_verified = true;
    let (status, progress) = request(
        &s,
        "PUT",
        "/api/onboarding",
        json!({"action":"complete","mac":renamed_mac}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(progress["disposition"], "completed");
    assert!(progress["pending_machine"].is_null());
    assert_eq!(progress["pending_registered"], false);
    assert_eq!(
        request(&s, "GET", "/api/onboarding", Value::Null).await.1,
        progress
    );
}
