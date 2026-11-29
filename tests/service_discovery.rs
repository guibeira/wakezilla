use axum::{
    body::{to_bytes, Body},
    http::{Request, StatusCode},
};
use serde_json::{json, Value};
use std::{collections::HashMap, sync::Arc, time::Duration};
use tempfile::TempDir;
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    net::TcpListener,
    sync::RwLock,
    task::{JoinHandle, JoinSet},
};
use tower::ServiceExt;
use wakezilla::{
    config::Config,
    forward::TurnOffLimiter,
    proxy_server::api_routes,
    service_discovery::ServiceScanManager,
    web::{self, AppState},
};
use wakezilla_common::{ServiceScan, ServiceScanState, MAX_SERVICE_DESCRIPTION_CHARS};

struct Fixture {
    port: u16,
    task: JoinHandle<()>,
}
impl Drop for Fixture {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn write_response<S: AsyncRead + AsyncWrite + Unpin>(
    mut socket: S,
    response: Vec<u8>,
    delay: Duration,
) {
    let mut request = [0; 4096];
    if !matches!(socket.read(&mut request).await, Ok(n) if n > 0) {
        return;
    }
    tokio::time::sleep(delay).await;
    let _ = socket.write_all(&response).await;
    let _ = socket.shutdown().await;
}

async fn fixture(status: u16, body: &str, headers: &str, delay: Duration, tls: bool) -> Fixture {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let response = format!("HTTP/1.1 {status} Test\r\nContent-Length: {}\r\nContent-Type: text/html\r\nConnection: close\r\n{headers}\r\n{body}", body.len()).into_bytes();
    let acceptor = if tls {
        use tokio_rustls::rustls::{
            self,
            pki_types::{CertificateDer, PrivatePkcs8KeyDer},
        };
        let config = rustls::ServerConfig::builder_with_provider(Arc::new(
            rustls::crypto::ring::default_provider(),
        ))
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(
            vec![CertificateDer::from(
                include_bytes!("fixtures/discovery/certificate.der").to_vec(),
            )],
            PrivatePkcs8KeyDer::from(include_bytes!("fixtures/discovery/private-key.der").to_vec())
                .into(),
        )
        .unwrap();
        Some(tokio_rustls::TlsAcceptor::from(Arc::new(config)))
    } else {
        None
    };
    let task = tokio::spawn(async move {
        let mut clients = JoinSet::new();
        while let Ok((socket, _)) = listener.accept().await {
            let acceptor = acceptor.clone();
            let response = response.clone();
            clients.spawn(async move {
                if let Some(acceptor) = acceptor {
                    if let Ok(stream) = acceptor.accept(socket).await {
                        write_response(stream, response, delay).await;
                    }
                } else {
                    write_response(socket, response, delay).await;
                }
            });
            while clients.try_join_next().is_some() {}
        }
    });
    Fixture { port, task }
}

fn state(dir: &TempDir) -> AppState {
    let mut config = Config::default();
    config.storage.machines_db_path = dir
        .path()
        .join("machines.json")
        .to_string_lossy()
        .into_owned();
    config.discovery.connect_timeout_ms = 200;
    config.discovery.request_timeout_ms = 500;
    AppState {
        machines: Arc::new(RwLock::new(vec![serde_json::from_value(json!({
            "name":"Test NAS", "mac":"02:00:00:00:00:01", "ip":"127.0.0.1", "description":null,
            "turn_off_port":null, "can_be_turned_off":false, "inactivity_period":0, "port_forwards":[]
        })).unwrap()])),
        proxies: Arc::new(RwLock::new(HashMap::new())),
        service_scans: Arc::new(ServiceScanManager::new(config.discovery.clone())),
        config: Arc::new(config), turn_off_limiter: Arc::new(TurnOffLimiter::new()),
        monitor_handle: Arc::new(std::sync::Mutex::new(None)),
        access_log: Arc::new(RwLock::new(wakezilla::access_log::AccessLog::new(10))),
    }
}

async fn request(state: &AppState, method: &str, path: &str, body: Value) -> (StatusCode, Value) {
    let response = api_routes(state.clone())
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
    let status = response.status();
    let body = to_bytes(response.into_body(), 2 * 1024 * 1024)
        .await
        .unwrap();
    (status, serde_json::from_slice(&body).unwrap())
}

async fn start(state: &AppState, ports: &[u16], insecure: bool) -> String {
    let (status, result) = request(state, "POST", "/api/machines/02:00:00:00:00:01/service-scans", json!({
        "mode":"custom", "ports":ports.iter().map(u16::to_string).collect::<Vec<_>>().join(","), "allow_invalid_certificates":insecure
    })).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{result}");
    result["id"].as_str().unwrap().to_owned()
}

async fn finished(state: &AppState, id: &str) -> ServiceScan {
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let scan = state.service_scans.get(id).unwrap();
            if !scan.state.is_active() {
                return scan;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("scan must terminate")
}

fn unused_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

fn html_response(body: &[u8], headers: &str, status: u16) -> Vec<u8> {
    let mut response = format!(
        "HTTP/1.1 {status} Test\r\nContent-Length: {}\r\nConnection: close\r\n{headers}\r\n",
        body.len()
    )
    .into_bytes();
    response.extend_from_slice(body);
    response
}

async fn routed_fixture(
    routes: Vec<(&str, Vec<u8>)>,
) -> (Fixture, Arc<std::sync::Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let routes = Arc::new(
        routes
            .into_iter()
            .map(|(k, v)| (k.to_owned(), v))
            .collect::<HashMap<_, _>>(),
    );
    let requests = Arc::new(std::sync::Mutex::new(Vec::new()));
    let seen = requests.clone();
    let task = tokio::spawn(async move {
        let mut clients = JoinSet::new();
        while let Ok((mut socket, _)) = listener.accept().await {
            let routes = routes.clone();
            let seen = seen.clone();
            clients.spawn(async move {
                let mut input = Vec::new();
                while !input.windows(4).any(|window| window == b"\r\n\r\n") {
                    let mut chunk = [0; 1024];
                    let n = socket.read(&mut chunk).await.unwrap_or(0);
                    if n == 0 || input.len() + n > 8192 {
                        return;
                    }
                    input.extend_from_slice(&chunk[..n]);
                }
                let request = String::from_utf8_lossy(&input);
                let path = request.split_whitespace().nth(1).unwrap_or("/").to_owned();
                seen.lock().unwrap().push(path.clone());
                let response = routes
                    .get(&path)
                    .cloned()
                    .unwrap_or_else(|| html_response(b"not found", "", 404));
                let _ = socket.write_all(&response).await;
                let _ = socket.shutdown().await;
            });
            while clients.try_join_next().is_some() {}
        }
    });
    (Fixture { port, task }, requests)
}

async fn icon_response(
    state: &AppState,
    path: &str,
    etag: Option<&str>,
) -> (StatusCode, axum::http::HeaderMap, Vec<u8>) {
    let mut request = Request::builder().uri(path);
    if let Some(etag) = etag {
        request = request.header("if-none-match", etag);
    }
    let response = api_routes(state.clone())
        .oneshot(request.body(Body::empty()).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let headers = response.headers().clone();
    let body = to_bytes(response.into_body(), 128 * 1024)
        .await
        .unwrap()
        .to_vec();
    (status, headers, body)
}

#[tokio::test]
async fn discovers_titles_and_downloads_relative_favicons_that_survive_restart() {
    let dir = tempfile::tempdir().unwrap();
    let state = state(&dir);
    let svg=br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 32 32"><circle cx="16" cy="16" r="14" fill="green"/></svg>"#;
    let (server,requests)=routed_fixture(vec![
        ("/",html_response(b"","Location: /ui/\r\n",302)),
        ("/ui/",html_response(b"<title>My &amp; Grafana</title><meta name='description' content='Metrics &amp; logs for your home.'><base href='/ui/assets/'><link rel='shortcut ICON' href='favicon.svg'><script>window.grafanaBootData={};</script>","",200)),
        ("/ui/assets/favicon.svg",html_response(svg,"Content-Type: image/svg+xml\r\n",200)),
    ]).await;
    let id = start(&state, &[server.port], false).await;
    let scan = finished(&state, &id).await;
    assert_eq!(
        scan.results[0].suggested_name.as_deref(),
        Some("My & Grafana")
    );
    assert_eq!(scan.results[0].service_kind.as_deref(), Some("grafana"));
    let icon = scan.results[0]
        .favicon_url
        .clone()
        .expect("downloaded favicon");
    assert!(requests
        .lock()
        .unwrap()
        .iter()
        .any(|p| p == "/ui/assets/favicon.svg"));
    let (code, headers, bytes) = icon_response(&state, &icon, None).await;
    assert_eq!(code, StatusCode::OK);
    assert_eq!(headers["content-type"], "image/svg+xml");
    assert_eq!(bytes, svg);
    assert!(headers["content-security-policy"]
        .to_str()
        .unwrap()
        .contains("sandbox"));
    assert_eq!(headers["x-content-type-options"], "nosniff");
    let etag = headers["etag"].to_str().unwrap();
    assert_eq!(
        icon_response(&state, &icon, Some(etag)).await.0,
        StatusCode::NOT_MODIFIED
    );
    let local = unused_port();
    let (status,saved)=request(&state,"POST",&format!("/api/service-scans/{id}/import"),json!({"services":[{"result_id":scan.results[0].id,"name":scan.results[0].suggested_name,"local_port":local}]})).await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    assert_eq!(saved["machine"]["port_forwards"][0]["name"], "My & Grafana");
    assert_eq!(
        saved["machine"]["port_forwards"][0]["description"],
        "Metrics & logs for your home."
    );
    assert_eq!(
        saved["machine"]["port_forwards"][0]["description_source"],
        "detected"
    );
    let protocol = scan.results[0].protocol;
    assert_eq!(
        wakezilla_common::service_favicon_url("127.0.0.1", protocol, server.port).as_deref(),
        Some(icon.as_str())
    );
    drop(server);
    let restarted = self::state(&dir);
    *restarted.machines.write().await = web::load_machines_with_config(&state.config).unwrap();
    assert_eq!(icon_response(&restarted, &icon, None).await.2, svg);
}

#[tokio::test]
async fn detected_descriptions_refresh_and_manual_edits_survive_scans_and_restart() {
    let dir = tempfile::tempdir().unwrap();
    let state = state(&dir);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let description = Arc::new(std::sync::Mutex::new("First &amp; description".to_string()));
    let site = description.clone();
    let task = tokio::spawn(async move {
        while let Ok((mut socket, _)) = listener.accept().await {
            let site = site.clone();
            tokio::spawn(async move {
                let mut buffer = [0; 4096];
                if !matches!(socket.read(&mut buffer).await, Ok(n) if n>0) {
                    return;
                }
                let body = format!(
                    "<title>My charts</title><meta name=description content='{}'>",
                    site.lock().unwrap()
                );
                let _ = socket
                    .write_all(&html_response(body.as_bytes(), "", 200))
                    .await;
            });
        }
    });
    let server = Fixture { port, task };
    let scan = finished(&state, &start(&state, &[port], false).await).await;
    assert_eq!(
        scan.results[0].page_description.as_deref(),
        Some("First & description")
    );
    let local = unused_port();
    let (status,saved)=request(&state,"POST",&format!("/api/service-scans/{}/import",scan.id),json!({"services":[{"result_id":scan.results[0].id,"name":"My charts","local_port":local}]})).await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    let original = saved["machine"]["port_forwards"][0].clone();
    *description.lock().unwrap() = "Updated site description".into();
    finished(&state, &start(&state, &[port], false).await).await;
    let machine_path = "/api/machines/02:00:00:00:00:01";
    let (_, machine) = request(&state, "GET", machine_path, Value::Null).await;
    assert_eq!(
        machine["port_forwards"][0]["description"],
        "Updated site description"
    );
    // An editor opened before the scan may change the name without reverting new metadata.
    let mut renamed = original.clone();
    renamed["name"] = json!("Home charts");
    let path = format!("{machine_path}/services/{local}");
    let (status, updated) = request(
        &state,
        "PUT",
        &path,
        json!({"expected":original,"service":renamed}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{updated}");
    assert_eq!(
        updated["port_forwards"][0]["description"],
        "Updated site description"
    );
    assert_eq!(
        updated["port_forwards"][0]["description_source"],
        "detected"
    );
    let original = updated["port_forwards"][0].clone();
    let mut manual = original.clone();
    manual["description"] = json!("My own notes");
    let (status, updated) = request(
        &state,
        "PUT",
        &path,
        json!({"expected":original,"service":manual}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{updated}");
    assert_eq!(updated["port_forwards"][0]["description_source"], "manual");
    *description.lock().unwrap() = "New page text".into();
    finished(&state, &start(&state, &[port], false).await).await;
    let restarted = self::state(&dir);
    *restarted.machines.write().await = web::load_machines_with_config(&state.config).unwrap();
    let (_, machine) = request(&restarted, "GET", machine_path, Value::Null).await;
    assert_eq!(machine["port_forwards"][0]["description"], "My own notes");
    // Clearing a description is also an explicit edit, retained on later scans.
    let original = machine["port_forwards"][0].clone();
    let mut cleared = original.clone();
    cleared["description"] = Value::Null;
    assert_eq!(
        request(
            &state,
            "PUT",
            &path,
            json!({"expected":original,"service":cleared})
        )
        .await
        .0,
        StatusCode::OK
    );
    finished(&state, &start(&state, &[port], false).await).await;
    let (_, machine) = request(&state, "GET", machine_path, Value::Null).await;
    assert!(machine["port_forwards"][0]["description"].is_null());
    assert_eq!(machine["port_forwards"][0]["description_source"], "manual");
    for sender in state.proxies.read().await.values() {
        let _ = sender.send(true);
    }
    drop(server);
}

#[tokio::test]
async fn scan_import_validates_descriptions_and_keeps_an_explicit_clear() {
    let dir = tempfile::tempdir().unwrap();
    let state = state(&dir);
    let server = fixture(
        200,
        "<title>Local charts</title><meta name=description content='Site description'>",
        "",
        Duration::ZERO,
        false,
    )
    .await;
    let scan = finished(&state, &start(&state, &[server.port], false).await).await;
    let result = &scan.results[0];
    assert_eq!(result.page_description.as_deref(), Some("Site description"));

    let import_path = format!("/api/service-scans/{}/import", scan.id);
    let mut selection = json!({
        "result_id": result.id,
        "name": "Local charts",
        "local_port": unused_port(),
        "description": "x".repeat(MAX_SERVICE_DESCRIPTION_CHARS + 1),
    });
    let (status, error) = request(
        &state,
        "POST",
        &import_path,
        json!({"services": [selection]}),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{error}");
    assert!(state.machines.read().await[0].port_forwards.is_empty());

    selection["description"] = json!("  ");
    let (status, saved) = request(
        &state,
        "POST",
        &import_path,
        json!({"services": [selection]}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    assert!(saved["machine"]["port_forwards"][0]["description"].is_null());
    assert_eq!(
        saved["machine"]["port_forwards"][0]["description_source"],
        "manual"
    );

    let (status, retried) = request(
        &state,
        "POST",
        &import_path,
        json!({"services": [selection]}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{retried}");
    assert_eq!(retried["already_configured"], 1);

    selection["description"] = json!("New notes");
    let (status, conflict) = request(
        &state,
        "POST",
        &import_path,
        json!({"services": [selection]}),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{conflict}");

    finished(&state, &start(&state, &[server.port], false).await).await;
    let restarted = self::state(&dir);
    *restarted.machines.write().await = web::load_machines_with_config(&state.config).unwrap();
    let (_, machine) = request(
        &restarted,
        "GET",
        "/api/machines/02:00:00:00:00:01",
        Value::Null,
    )
    .await;
    assert!(machine["port_forwards"][0]["description"].is_null());
    assert_eq!(machine["port_forwards"][0]["description_source"], "manual");
}

#[tokio::test]
async fn favicon_ico_fallback_is_downloaded_even_without_a_link_tag() {
    let dir = tempfile::tempdir().unwrap();
    let state = state(&dir);
    let png = include_bytes!("fixtures/discovery/favicon.png");
    let (server, _) = routed_fixture(vec![
        (
            "/",
            html_response(b"<title>Internal control panel</title>", "", 200),
        ),
        (
            "/favicon.ico",
            html_response(png, "Content-Type: application/octet-stream\r\n", 200),
        ),
    ])
    .await;
    let scan = finished(&state, &start(&state, &[server.port], false).await).await;
    assert_eq!(
        scan.results[0].suggested_name.as_deref(),
        Some("Internal control panel")
    );
    assert!(scan.results[0].service_kind.is_none());
    let (code, headers, bytes) = icon_response(
        &state,
        scan.results[0].favicon_url.as_deref().unwrap(),
        None,
    )
    .await;
    assert_eq!(code, StatusCode::OK);
    assert_eq!(headers["content-type"], "image/png");
    assert_eq!(bytes, png);
}

#[tokio::test]
async fn icon_redirects_cannot_contact_unscanned_ports() {
    let dir = tempfile::tempdir().unwrap();
    let state = state(&dir);
    let (blocked, requests) = routed_fixture(vec![(
        "/icon.png",
        html_response(include_bytes!("fixtures/discovery/favicon.png"), "", 200),
    )])
    .await;
    let redirect = format!("Location: http://127.0.0.1:{}/icon.png\r\n", blocked.port);
    let (server, _) = routed_fixture(vec![
        (
            "/",
            html_response(
                b"<title>Control panel</title><link rel=icon href='/redirected-icon'>",
                "",
                200,
            ),
        ),
        ("/redirected-icon", html_response(b"", &redirect, 302)),
    ])
    .await;
    let scan = finished(&state, &start(&state, &[server.port], false).await).await;
    assert_eq!(scan.results.len(), 1);
    assert!(scan.results[0].favicon_url.is_none());
    assert!(requests.lock().unwrap().is_empty());
}

#[tokio::test]
async fn oversized_or_html_icons_do_not_discard_a_valid_http_service() {
    for chunked in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let state = state(&dir);
        let mut large = include_bytes!("fixtures/discovery/favicon.png").to_vec();
        large.resize(128 * 1024, 0);
        let body = if chunked {
            let mut b=format!("HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n{:x}\r\n",large.len()).into_bytes();
            b.extend(&large);
            b.extend(b"\r\n0\r\n\r\n");
            b
        } else {
            html_response(&large, "Content-Type: image/png\r\n", 200)
        };
        let (server, _) = routed_fixture(vec![
            (
                "/",
                html_response(
                    b"<title>Available service</title><link rel=icon href='/large.png'>",
                    "",
                    200,
                ),
            ),
            ("/large.png", body),
            (
                "/favicon.ico",
                html_response(
                    b"<html>not an icon</html>",
                    "Content-Type: image/png\r\n",
                    200,
                ),
            ),
        ])
        .await;
        let scan = finished(&state, &start(&state, &[server.port], false).await).await;
        assert_eq!(scan.state, ServiceScanState::Completed);
        assert_eq!(
            scan.results[0].suggested_name.as_deref(),
            Some("Available service")
        );
        assert!(scan.results[0].favicon_url.is_none());
    }
}

#[tokio::test]
async fn favicon_cache_failures_do_not_fail_the_service_scan() {
    let dir = tempfile::tempdir().unwrap();
    let state = state(&dir);
    std::fs::write(
        dir.path().join("machines.service-icons"),
        b"not a directory",
    )
    .unwrap();
    let (server, _) = routed_fixture(vec![
        (
            "/",
            html_response(b"<title>Still available</title>", "", 200),
        ),
        (
            "/favicon.ico",
            html_response(include_bytes!("fixtures/discovery/favicon.png"), "", 200),
        ),
    ])
    .await;
    let scan = finished(&state, &start(&state, &[server.port], false).await).await;
    assert_eq!(scan.state, ServiceScanState::Completed);
    assert_eq!(
        scan.results[0].suggested_name.as_deref(),
        Some("Still available")
    );
    assert!(scan.results[0].favicon_url.is_none());
}

#[tokio::test]
async fn discovers_valid_http_errors_and_preserves_unknown_services() {
    let dir = tempfile::tempdir().unwrap();
    let state = state(&dir);
    let grafana = fixture(
        200,
        "<title>Grafana</title>",
        "Server: nginx\r\n",
        Duration::ZERO,
        false,
    )
    .await;
    let protected = fixture(
        401,
        "<home-assistant></home-assistant>",
        "WWW-Authenticate: Bearer\r\n",
        Duration::ZERO,
        false,
    )
    .await;
    let unknown = fixture(
        404,
        "<title>Internal dashboard</title>",
        "Server: nginx\r\n",
        Duration::ZERO,
        false,
    )
    .await;
    let id = start(&state, &[grafana.port, protected.port, unknown.port], false).await;
    let scan = finished(&state, &id).await;
    assert_eq!(scan.state, ServiceScanState::Completed);
    assert_eq!(scan.checked_ports, 3);
    assert_eq!(scan.results.len(), 3);
    assert!(scan
        .results
        .iter()
        .any(|r| r.service_kind.as_deref() == Some("grafana")));
    assert!(
        scan.results
            .iter()
            .any(|r| r.http_status == Some(401)
                && r.service_kind.as_deref() == Some("home_assistant"))
    );
    assert!(scan.results.iter().any(|r| r.target_port == unknown.port
        && r.http_status == Some(404)
        && r.service_kind.is_none()));
    let (_, latest) = request(
        &state,
        "GET",
        "/api/machines/02:00:00:00:00:01/service-scans",
        Value::Null,
    )
    .await;
    assert_eq!(latest["id"], id);
}

#[tokio::test]
async fn tls_exception_is_explicit_and_scoped_to_one_scan() {
    let dir = tempfile::tempdir().unwrap();
    let state = state(&dir);
    let server = fixture(200, "<title>Portainer</title>", "", Duration::ZERO, true).await;
    let strict = finished(&state, &start(&state, &[server.port], false).await).await;
    assert_eq!(
        strict.results[0].protocol,
        wakezilla_common::ServiceProtocol::Tcp
    );
    assert_eq!(strict.errors.tls, 1);
    let permitted = finished(&state, &start(&state, &[server.port], true).await).await;
    assert_eq!(permitted.results.len(), 1);
    assert_eq!(
        permitted.results[0].protocol,
        wakezilla_common::ServiceProtocol::Https
    );
    assert!(permitted.results[0].certificate_unverified);
    let strict_again = finished(&state, &start(&state, &[server.port], false).await).await;
    assert_eq!(
        strict_again.results[0].protocol,
        wakezilla_common::ServiceProtocol::Tcp
    );
}

#[tokio::test]
async fn body_limit_is_enforced_during_reading() {
    let dir = tempfile::tempdir().unwrap();
    let state = state(&dir);
    let body = format!("<title>Jellyfin</title>{}", "x".repeat(200_000));
    let server = fixture(200, &body, "", Duration::ZERO, false).await;
    let scan = finished(&state, &start(&state, &[server.port], false).await).await;
    assert_eq!(scan.results[0].service_kind.as_deref(), Some("jellyfin"));
    assert!(scan.results[0].body_truncated);
}

#[tokio::test]
async fn plex_uses_page_metadata_without_product_detection() {
    let dir = tempfile::tempdir().unwrap();
    let state = state(&dir);
    let server = fixture(
        200,
        "<title>Plex Web</title><meta name='description' content='My media library'>",
        "Server: Plex Media Server\r\nX-Plex-Protocol: 1.0\r\n",
        Duration::ZERO,
        false,
    )
    .await;

    let scan = finished(&state, &start(&state, &[server.port], false).await).await;
    let service = &scan.results[0];
    assert_eq!(service.suggested_name.as_deref(), Some("Plex Web"));
    assert_eq!(
        service.page_description.as_deref(),
        Some("My media library")
    );
    assert_eq!(service.server.as_deref(), Some("Plex Media Server"));
    assert!(service.service_kind.is_none());
}

#[tokio::test]
async fn cancellation_preserves_partial_results_and_is_idempotent() {
    let dir = tempfile::tempdir().unwrap();
    let state = state(&dir);
    let fast = fixture(200, "<title>Grafana</title>", "", Duration::ZERO, false).await;
    let slow = fixture(
        200,
        "<title>Plex</title>",
        "",
        Duration::from_secs(10),
        false,
    )
    .await;
    let id = start(&state, &[fast.port, slow.port], false).await;
    tokio::time::timeout(Duration::from_secs(2), async {
        while state.service_scans.get(&id).unwrap().results.is_empty() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    let path = format!("/api/service-scans/{id}/cancel");
    assert_eq!(
        request(&state, "POST", &path, Value::Null).await.0,
        StatusCode::OK
    );
    let scan = finished(&state, &id).await;
    assert_eq!(scan.state, ServiceScanState::Cancelled);
    assert_eq!(scan.results.len(), 1);
    assert_eq!(scan.checked_ports, 1);
    assert_eq!(
        request(&state, "POST", &path, Value::Null).await.0,
        StatusCode::OK
    );
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(state.service_scans.get(&id).unwrap(), scan);
}

#[tokio::test]
async fn imports_selected_services_and_the_real_forwarder_responds() {
    let dir = tempfile::tempdir().unwrap();
    let state = state(&dir);
    state.machines.write().await[0]
        .port_forwards
        .push(web::PortForward {
            name: "Existing SSH".into(),
            local_port: unused_port(),
            target_port: 22,
            ..Default::default()
        });
    let server = fixture(200, "<title>Grafana</title>", "", Duration::ZERO, false).await;
    let scan = finished(&state, &start(&state, &[server.port], false).await).await;
    let local = unused_port();
    let path = format!("/api/service-scans/{}/import", scan.id);
    let body =
        json!({"services":[{"result_id":scan.results[0].id,"name":"Metrics","local_port":local}]});
    let (status, result) = request(&state, "POST", &path, body.clone()).await;
    assert_eq!(status, StatusCode::OK, "{result}");
    assert_eq!(result["added"], 1);
    assert_eq!(
        result["machine"]["port_forwards"].as_array().unwrap().len(),
        2
    );
    let response = reqwest::Client::builder()
        .no_proxy()
        .build()
        .unwrap()
        .get(format!("http://127.0.0.1:{local}/"))
        .send()
        .await
        .unwrap();
    assert!(response.text().await.unwrap().contains("Grafana"));
    let persisted = web::load_machines_from_path(&state.config.storage.machines_db_path).unwrap();
    assert_eq!(persisted[0].port_forwards[1].name, "Metrics");
    assert_eq!(
        persisted[0].port_forwards[1].service_kind.as_deref(),
        Some("grafana")
    );
    assert_eq!(
        persisted[0].port_forwards[1].name_source,
        wakezilla_common::ServiceNameSource::Manual
    );
    let (_, retry) = request(&state, "POST", &path, body).await;
    assert_eq!(retry["added"], 0);
    assert_eq!(retry["already_configured"], 1);
    assert_eq!(state.machines.read().await[0].port_forwards.len(), 2);
    for sender in state.proxies.read().await.values() {
        sender.send_replace(false);
    }
}

#[tokio::test]
async fn a_conflict_rolls_back_the_entire_batch_and_releases_reserved_ports() {
    let dir = tempfile::tempdir().unwrap();
    let state = state(&dir);
    let first = fixture(200, "<title>Grafana</title>", "", Duration::ZERO, false).await;
    let second = fixture(200, "<title>Jellyfin</title>", "", Duration::ZERO, false).await;
    let scan = finished(
        &state,
        &start(&state, &[first.port, second.port], false).await,
    )
    .await;
    // Match the forwarder's wildcard bind: Windows can allow separate
    // loopback and wildcard listeners on the same port.
    let occupied = std::net::TcpListener::bind("0.0.0.0:0").unwrap();
    let available = unused_port();
    let body = json!({"services":[
        {"result_id":scan.results[0].id,"name":"First","local_port":available},
        {"result_id":scan.results[1].id,"name":"Second","local_port":occupied.local_addr().unwrap().port()}
    ]});
    let (status, result) = request(
        &state,
        "POST",
        &format!("/api/service-scans/{}/import", scan.id),
        body,
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{result}");
    assert!(state.machines.read().await[0].port_forwards.is_empty());
    assert!(state.proxies.read().await.is_empty());
    assert!(std::net::TcpListener::bind(("0.0.0.0", available)).is_ok());
    assert!(!std::path::Path::new(&state.config.storage.machines_db_path).exists());
}

#[tokio::test]
async fn a_storage_failure_keeps_state_and_ports_unchanged() {
    let dir = tempfile::tempdir().unwrap();
    let mut state = state(&dir);
    let server = fixture(200, "<title>Grafana</title>", "", Duration::ZERO, false).await;
    let scan = finished(&state, &start(&state, &[server.port], false).await).await;
    let invalid_parent = dir.path().join("file-not-directory");
    std::fs::write(&invalid_parent, "original").unwrap();
    Arc::make_mut(&mut state.config).storage.machines_db_path = invalid_parent
        .join("machines.json")
        .to_string_lossy()
        .into_owned();
    let local = unused_port();
    let body =
        json!({"services":[{"result_id":scan.results[0].id,"name":"Grafana","local_port":local}]});
    assert_eq!(
        request(
            &state,
            "POST",
            &format!("/api/service-scans/{}/import", scan.id),
            body
        )
        .await
        .0,
        StatusCode::INTERNAL_SERVER_ERROR
    );
    assert!(state.machines.read().await[0].port_forwards.is_empty());
    assert!(std::net::TcpListener::bind(("0.0.0.0", local)).is_ok());
    assert_eq!(std::fs::read_to_string(invalid_parent).unwrap(), "original");
}

#[tokio::test]
async fn rejects_forged_targets_and_changed_client_addresses() {
    let dir = tempfile::tempdir().unwrap();
    let state = state(&dir);
    assert_eq!(
        request(
            &state,
            "POST",
            "/api/machines/02:00:00:00:00:01/service-scans",
            json!({"mode":"custom","ports":"80","ip":"10.0.0.1"})
        )
        .await
        .0,
        StatusCode::BAD_REQUEST
    );
    let server = fixture(200, "<title>Grafana</title>", "", Duration::ZERO, false).await;
    let scan = finished(&state, &start(&state, &[server.port], false).await).await;
    state.machines.write().await[0].ip = "127.0.0.2".parse().unwrap();
    let body = json!({"services":[{"result_id":scan.results[0].id,"name":"Grafana","local_port":unused_port()}]});
    assert_eq!(
        request(
            &state,
            "POST",
            &format!("/api/service-scans/{}/import", scan.id),
            body
        )
        .await
        .0,
        StatusCode::CONFLICT
    );
}

#[tokio::test]
async fn does_not_follow_redirects_to_another_hostname() {
    let dir = tempfile::tempdir().unwrap();
    let state = state(&dir);
    let next = fixture(200, "<title>Grafana</title>", "", Duration::ZERO, false).await;
    let first = fixture(
        302,
        "",
        &format!("Location: http://localhost:{}/\r\n", next.port),
        Duration::ZERO,
        false,
    )
    .await;
    let scan = finished(&state, &start(&state, &[first.port], false).await).await;
    assert_eq!(scan.results[0].http_status, Some(302));
    assert!(scan.results[0].service_kind.is_none());
}

#[tokio::test]
async fn results_expire_and_repeated_live_jobs_are_rejected() {
    let dir = tempfile::tempdir().unwrap();
    let mut state = state(&dir);
    Arc::make_mut(&mut state.config).discovery.result_ttl_secs = 1;
    state.service_scans = Arc::new(ServiceScanManager::new(state.config.discovery.clone()));
    let server = fixture(
        200,
        "<title>Grafana</title>",
        "",
        Duration::from_secs(10),
        false,
    )
    .await;
    let id = start(&state, &[server.port], false).await;
    assert_eq!(
        request(
            &state,
            "POST",
            "/api/machines/02:00:00:00:00:01/service-scans",
            json!({"mode":"all"})
        )
        .await
        .0,
        StatusCode::CONFLICT
    );
    state.service_scans.cancel(&id).unwrap();
    finished(&state, &id).await;
    tokio::time::sleep(Duration::from_millis(1100)).await;
    assert_eq!(
        request(
            &state,
            "GET",
            &format!("/api/service-scans/{id}"),
            Value::Null
        )
        .await
        .0,
        StatusCode::GONE
    );
}

#[tokio::test]
async fn all_ports_can_be_cancelled_before_any_network_work() {
    let dir = tempfile::tempdir().unwrap();
    let state = state(&dir);
    let machine = state.machines.read().await[0].clone();
    let job = state
        .service_scans
        .start(
            &machine,
            wakezilla_common::StartServiceScan {
                mode: wakezilla_common::ServicePortMode::All,
                ..Default::default()
            },
            dir.path().join("machines.service-icons"),
        )
        .unwrap();
    assert_eq!(job.total_ports, 65535);
    state.service_scans.cancel(&job.id).unwrap();
    let result = finished(&state, &job.id).await;
    assert_eq!(result.state, ServiceScanState::Cancelled);
    assert_eq!(result.checked_ports, 0);
}

#[tokio::test]
async fn a_global_connection_budget_is_shared_and_released_by_cancellation() {
    let dir = tempfile::tempdir().unwrap();
    let mut state = state(&dir);
    Arc::make_mut(&mut state.config)
        .discovery
        .global_concurrency = 1;
    state.service_scans = Arc::new(ServiceScanManager::new(state.config.discovery.clone()));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let first = start(&state, &[port], false).await;
    let (mut first_probe, _) = tokio::time::timeout(Duration::from_secs(1), listener.accept())
        .await
        .unwrap()
        .unwrap();
    let mut buffer = [0; 4096];
    assert_eq!(first_probe.read(&mut buffer).await.unwrap(), 0);
    let (mut http_socket, _) = tokio::time::timeout(Duration::from_secs(1), listener.accept())
        .await
        .unwrap()
        .unwrap();
    assert!(http_socket.read(&mut buffer).await.unwrap() > 0);
    let mut other = state.machines.read().await[0].clone();
    other.mac = "02:00:00:00:00:02".into();
    let second = state
        .service_scans
        .start(
            &other,
            wakezilla_common::StartServiceScan {
                mode: wakezilla_common::ServicePortMode::Custom,
                ports: port.to_string(),
                ..Default::default()
            },
            dir.path().join("machines.service-icons"),
        )
        .unwrap();
    assert!(
        tokio::time::timeout(Duration::from_millis(40), listener.accept())
            .await
            .is_err()
    );
    state.service_scans.cancel(&first).unwrap();
    let _second_socket = tokio::time::timeout(Duration::from_secs(1), listener.accept())
        .await
        .unwrap()
        .unwrap();
    state.service_scans.cancel(&second.id).unwrap();
    assert_eq!(
        finished(&state, &first).await.state,
        ServiceScanState::Cancelled
    );
    assert_eq!(
        finished(&state, &second.id).await.state,
        ServiceScanState::Cancelled
    );
}

#[tokio::test]
async fn all_final_http_status_classes_are_discovery_results() {
    let dir = tempfile::tempdir().unwrap();
    let state = state(&dir);
    let mut servers = Vec::new();
    for status in [200, 302, 401, 403, 404, 500] {
        servers.push(fixture(status, "<title>Internal</title>", "", Duration::ZERO, false).await);
    }
    let ports: Vec<_> = servers.iter().map(|s| s.port).collect();
    let scan = finished(&state, &start(&state, &ports, false).await).await;
    let mut statuses: Vec<_> = scan.results.iter().filter_map(|r| r.http_status).collect();
    statuses.sort();
    assert_eq!(statuses, vec![200, 302, 401, 403, 404, 500]);
}

#[tokio::test]
async fn a_valid_http_response_remains_visible_after_a_body_read_error() {
    let dir = tempfile::tempdir().unwrap();
    let state = state(&dir);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = tokio::spawn(async move {
        let (mut probe, _) = listener.accept().await.unwrap();
        let mut byte = [0];
        assert_eq!(probe.read(&mut byte).await.unwrap(), 0);
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut request = [0; 4096];
        let received = socket.read(&mut request).await.unwrap();
        assert!(received > 0);
        socket.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 1000\r\nConnection: close\r\n\r\n<title>Grafana</title>").await.unwrap();
        socket.shutdown().await.unwrap();
    });
    let scan = finished(&state, &start(&state, &[port], false).await).await;
    server.await.unwrap();
    assert_eq!(scan.results.len(), 1);
    assert_eq!(scan.results[0].http_status, Some(200));
    assert!(scan.results[0].body_truncated);
}

#[tokio::test]
async fn imported_https_metadata_survives_reloading_the_database() {
    let dir = tempfile::tempdir().unwrap();
    let state = state(&dir);
    let server = fixture(200, "<title>Portainer</title>", "", Duration::ZERO, true).await;
    let scan = finished(&state, &start(&state, &[server.port], true).await).await;
    let selection = json!({"services":[{"result_id":scan.results[0].id,"name":"Portainer","local_port":unused_port()}]});
    assert_eq!(
        request(
            &state,
            "POST",
            &format!("/api/service-scans/{}/import", scan.id),
            selection
        )
        .await
        .0,
        StatusCode::OK
    );
    let reloaded = web::load_machines_from_path(&state.config.storage.machines_db_path).unwrap();
    assert_eq!(
        reloaded[0].port_forwards[0].protocol,
        wakezilla_common::ServiceProtocol::Https
    );
    assert_eq!(
        reloaded[0].port_forwards[0].name_source,
        wakezilla_common::ServiceNameSource::Detected
    );
    for sender in state.proxies.read().await.values() {
        sender.send_replace(false);
    }
}

#[tokio::test]
async fn imported_ports_cannot_conflict_with_another_clients_configuration() {
    let dir = tempfile::tempdir().unwrap();
    let state = state(&dir);
    let local = unused_port();
    let mut other = state.machines.read().await[0].clone();
    other.mac = "02:00:00:00:00:02".into();
    other.port_forwards.push(web::PortForward {
        name: "Existing".into(),
        local_port: local,
        target_port: 80,
        ..Default::default()
    });
    state.machines.write().await.push(other);
    let server = fixture(200, "<title>Grafana</title>", "", Duration::ZERO, false).await;
    let scan = finished(&state, &start(&state, &[server.port], false).await).await;
    let body =
        json!({"services":[{"result_id":scan.results[0].id,"name":"Grafana","local_port":local}]});
    let (status, error) = request(
        &state,
        "POST",
        &format!("/api/service-scans/{}/import", scan.id),
        body,
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert!(error["service_errors"].get(&scan.results[0].id).is_some());
    assert!(state.machines.read().await[0].port_forwards.is_empty());
}

#[tokio::test]
async fn a_non_http_tcp_service_is_reported_without_http_metadata() {
    let dir = tempfile::tempdir().unwrap();
    let state = state(&dir);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = tokio::spawn(async move {
        loop {
            let (socket, _) = listener.accept().await.unwrap();
            write_response(socket, b"SSH-2.0-TestService\r\n".to_vec(), Duration::ZERO).await;
        }
    });
    let closed = unused_port();
    let scan = finished(&state, &start(&state, &[port, closed], false).await).await;
    assert_eq!(scan.state, ServiceScanState::Completed);
    assert_eq!(scan.checked_ports, 2);
    assert_eq!(scan.results.len(), 1);
    let result = &scan.results[0];
    assert_eq!(result.protocol, wakezilla_common::ServiceProtocol::Tcp);
    assert!(result.http_status.is_none());
    assert!(result.page_title.is_none());
    assert!(result.page_description.is_none());
    assert!(result.favicon_url.is_none());
    let local = unused_port();
    let (status, saved) = request(
        &state,
        "POST",
        &format!("/api/service-scans/{}/import", scan.id),
        json!({"services":[{"result_id":result.id,"name":"SSH fixture","local_port":local}]}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    assert_eq!(saved["machine"]["port_forwards"][0]["protocol"], "tcp");
    let mut socket = tokio::net::TcpStream::connect(("127.0.0.1", local))
        .await
        .unwrap();
    socket.write_all(b"PING\n").await.unwrap();
    let mut reply = String::new();
    tokio::time::timeout(Duration::from_secs(2), socket.read_to_string(&mut reply))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(reply, "SSH-2.0-TestService\r\n");
    server.abort();
    assert!(server.await.unwrap_err().is_cancelled());
    for sender in state.proxies.read().await.values() {
        let _ = sender.send(true);
    }
}

#[tokio::test]
async fn the_job_deadline_stops_slow_probes_and_preserves_finished_results() {
    let dir = tempfile::tempdir().unwrap();
    let mut state = state(&dir);
    let config = Arc::make_mut(&mut state.config);
    config.discovery.max_duration_secs = 1;
    config.discovery.request_timeout_ms = 3000;
    state.service_scans = Arc::new(ServiceScanManager::new(state.config.discovery.clone()));
    let fast = fixture(200, "<title>Grafana</title>", "", Duration::ZERO, false).await;
    let slow = fixture(200, "", "", Duration::from_secs(10), false).await;
    let scan = finished(&state, &start(&state, &[fast.port, slow.port], false).await).await;
    assert_eq!(scan.state, ServiceScanState::Failed);
    assert_eq!(scan.checked_ports, 1);
    assert_eq!(scan.results.len(), 1);
    assert!(scan.message.is_some());
}

#[tokio::test]
async fn a_failed_redirect_keeps_the_original_http_service() {
    let dir = tempfile::tempdir().unwrap();
    let state = state(&dir);
    let closed = unused_port();
    let server = fixture(
        302,
        "",
        &format!("Location: http://127.0.0.1:{closed}/\r\n"),
        Duration::ZERO,
        false,
    )
    .await;
    let scan = finished(&state, &start(&state, &[server.port, closed], false).await).await;
    let result = scan
        .results
        .iter()
        .find(|r| r.target_port == server.port)
        .unwrap();
    assert_eq!(result.protocol, wakezilla_common::ServiceProtocol::Http);
    assert_eq!(result.http_status, Some(302));
    assert!(result.http_probe_error.is_some());
    assert!(result
        .evidence
        .iter()
        .any(|e| e.contains("Could not follow")));
}

#[tokio::test]
async fn intermediate_unverified_https_is_recorded_after_a_return_to_http() {
    let dir = tempfile::tempdir().unwrap();
    let state = state(&dir);
    let terminal = fixture(200, "<title>Grafana</title>", "", Duration::ZERO, false).await;
    let tls = fixture(
        302,
        "",
        &format!("Location: http://127.0.0.1:{}/\r\n", terminal.port),
        Duration::ZERO,
        true,
    )
    .await;
    let entry = fixture(
        302,
        "",
        &format!("Location: https://127.0.0.1:{}/\r\n", tls.port),
        Duration::ZERO,
        false,
    )
    .await;
    let scan = finished(
        &state,
        &start(&state, &[entry.port, tls.port, terminal.port], true).await,
    )
    .await;
    let result = scan
        .results
        .iter()
        .find(|r| r.target_port == entry.port)
        .unwrap();
    assert_eq!(result.protocol, wakezilla_common::ServiceProtocol::Http);
    assert_eq!(result.page_title.as_deref(), Some("Grafana"));
    assert!(result.certificate_unverified);
}

#[tokio::test]
async fn malformed_gif_does_not_hide_the_fallback_favicon_and_etags_support_weak_lists() {
    let dir = tempfile::tempdir().unwrap();
    let state = state(&dir);
    let png = include_bytes!("fixtures/discovery/favicon.png");
    let (server, requests) = routed_fixture(vec![
        (
            "/",
            html_response(
                b"<title>Service</title><link rel=icon href=/broken.gif>",
                "",
                200,
            ),
        ),
        (
            "/broken.gif",
            html_response(b"GIF89a", "Content-Type: image/gif\r\n", 200),
        ),
        (
            "/favicon.ico",
            html_response(png, "Content-Type: image/png\r\n", 200),
        ),
    ])
    .await;
    let scan = finished(&state, &start(&state, &[server.port], false).await).await;
    let path = scan.results[0].favicon_url.as_ref().unwrap();
    assert!(requests
        .lock()
        .unwrap()
        .iter()
        .any(|path| path == "/favicon.ico"));
    let (status, headers, body) = icon_response(&state, path, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, png);
    let etag = headers["etag"].to_str().unwrap();
    for condition in [
        "*".to_owned(),
        format!("W/{etag}"),
        format!("\"unrelated\", W/{etag}"),
    ] {
        assert_eq!(
            icon_response(&state, path, Some(&condition)).await.0,
            StatusCode::NOT_MODIFIED
        );
    }
    assert_eq!(
        icon_response(&state, path, Some("\"different\"")).await.0,
        StatusCode::OK
    );
    assert_eq!(request(&state,"POST",&format!("/api/service-scans/{}/import",scan.id),json!({"services":[{"result_id":scan.results[0].id,"name":"Service","local_port":unused_port()}]})).await.0,StatusCode::OK);
    let cancelled = request(
        &state,
        "POST",
        &format!("/api/service-scans/{}/cancel", scan.id),
        json!({}),
    )
    .await;
    assert_eq!(cancelled.0, StatusCode::OK);
    assert_eq!(cancelled.1["results"][0]["already_configured"], true);
    for sender in state.proxies.read().await.values() {
        sender.send_replace(false);
    }
}
