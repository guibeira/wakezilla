use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use axum::{
    body::{to_bytes, Body, Bytes},
    extract::State,
    http::{HeaderMap, Method, Request, StatusCode, Uri},
    response::{IntoResponse, Response},
    Router,
};
use serde_json::{json, Value};
use tempfile::TempDir;
use tokio::{net::TcpListener, sync::RwLock};
use tower::ServiceExt;
use wakezilla::{
    config::Config,
    forward::TurnOffLimiter,
    proxy_server,
    shutdown_auth::{
        generate_key, unix_timestamp, ReplayGuard, SignedRequestHeaders, NONCE_HEADER,
        SIGNATURE_HEADER, TIMESTAMP_HEADER,
    },
    web::AppState,
};

const MAC: &str = "02:00:00:00:00:01";

/// A client that follows the HTTP contract: it checks signatures and records what it got.
#[derive(Clone)]
struct FakeClient {
    key: String,
    port: u16,
    /// Like the real client: no signature is necessary from its own computer.
    trusts_loopback: bool,
    guard: Arc<Mutex<ReplayGuard>>,
    answers: Arc<Mutex<Vec<(StatusCode, String)>>>,
    requests: Arc<Mutex<Vec<(String, String)>>>,
}

impl FakeClient {
    /// Answers are used in order. The last one repeats.
    async fn start(answers: &[(u16, Value)]) -> Self {
        Self::start_with(answers, false).await
    }

    async fn start_with(answers: &[(u16, Value)], trusts_loopback: bool) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut answers: Vec<_> = answers
            .iter()
            .map(|(status, body)| {
                let body = if body.is_null() {
                    String::new()
                } else {
                    body.to_string()
                };
                (StatusCode::from_u16(*status).unwrap(), body)
            })
            .collect();
        answers.reverse();
        let client = Self {
            key: generate_key(),
            port: listener.local_addr().unwrap().port(),
            trusts_loopback,
            guard: Default::default(),
            answers: Arc::new(Mutex::new(answers)),
            requests: Default::default(),
        };
        let app = Router::new()
            .fallback(Self::answer)
            .with_state(client.clone());
        tokio::spawn(async move { axum::serve(listener, app).await });
        client
    }

    async fn answer(
        State(client): State<Self>,
        method: Method,
        uri: Uri,
        headers: HeaderMap,
        body: Bytes,
    ) -> Response {
        let header = |name: &str| {
            headers
                .get(name)
                .map(|value| value.to_str().unwrap().to_owned())
                .unwrap_or_default()
        };
        let signed = SignedRequestHeaders {
            timestamp: header(TIMESTAMP_HEADER),
            nonce: header(NONCE_HEADER),
            signature: header(SIGNATURE_HEADER),
        };
        let (key, now, path) = (&client.key, unix_timestamp(), uri.path());
        let mut guard = client.guard.lock().unwrap();
        let without_body = path == "/health/secure" || path.starts_with("/machines/");
        let verified = if without_body {
            guard.verify(key, method.as_str(), path, &signed, now)
        } else if client.trusts_loopback {
            Ok(())
        } else {
            guard.verify_with_body(key, method.as_str(), path, &body, &signed, now)
        };
        if verified.is_err() {
            return StatusCode::UNAUTHORIZED.into_response();
        }
        if path == "/health/secure" {
            return StatusCode::OK.into_response();
        }
        client.requests.lock().unwrap().push((
            format!("{method} {path}"),
            String::from_utf8(body.to_vec()).unwrap(),
        ));
        let mut answers = client.answers.lock().unwrap();
        let (status, body) = if answers.len() > 1 {
            answers.pop().unwrap()
        } else {
            answers[0].clone()
        };
        (status, [("content-type", "application/json")], body).into_response()
    }

    fn requests(&self) -> Vec<(String, String)> {
        self.requests.lock().unwrap().clone()
    }

    fn paths(&self) -> Vec<String> {
        self.requests().into_iter().map(|(path, _)| path).collect()
    }

    fn machine(&self) -> Value {
        machine(self.port, &self.key)
    }
}

fn machine(port: u16, key: &str) -> Value {
    json!({
        "mac": MAC, "ip": "127.0.0.1", "name": "Ubuntu", "description": null,
        "turn_off_port": port, "can_be_turned_off": true, "shutdown_auth_key": key,
        "inactivity_period": 0, "port_forwards": []
    })
}

fn state(machine: Value) -> AppState {
    AppState {
        machines: Arc::new(RwLock::new(vec![serde_json::from_value(machine).unwrap()])),
        proxies: Arc::new(RwLock::new(HashMap::new())),
        service_scans: Default::default(),
        config: Arc::new(Config::default()),
        turn_off_limiter: Arc::new(TurnOffLimiter::new()),
        monitor_handle: Default::default(),
        access_log: Arc::new(RwLock::new(wakezilla::access_log::AccessLog::new(10))),
    }
}

async fn send(state: AppState, request: Request<Body>) -> (StatusCode, Value) {
    let response = proxy_server::api_routes(state)
        .oneshot(request)
        .await
        .unwrap();
    let status = response.status();
    let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    (status, serde_json::from_slice(&body).unwrap_or(Value::Null))
}

/// Calls `/api/machines/<MAC>/<path>` with a JSON body, or with no body at all.
async fn call(state: AppState, method: &str, path: &str, body: &str) -> (StatusCode, Value) {
    let request = Request::builder()
        .method(method)
        .uri(format!("/api/machines/{MAC}/{path}"));
    let request = if body.is_empty() {
        request.body(Body::empty())
    } else {
        request
            .header("content-type", "application/json")
            .body(Body::from(body.to_owned()))
    };
    send(state, request.unwrap()).await
}

const RELAYED: [(&str, &str, &str, &str); 5] = [
    ("GET", "keep-awake", "", "/keep-awake"),
    // Odd spacing: the client must receive and verify these exact bytes.
    (
        "PUT",
        "keep-awake",
        "{ \"revision\":\"absent\",  \"rules\":{} }",
        "/keep-awake",
    ),
    ("GET", "processes", "", "/processes"),
    (
        "POST",
        "holds",
        r#"{"reason":"Keep on","ttl_secs":3600}"#,
        "/holds",
    ),
    ("DELETE", "holds/7", "", "/holds/7"),
];

#[tokio::test]
async fn every_route_is_signed_and_relayed_without_changes() {
    for (method, path, body, client_path) in RELAYED {
        let client = FakeClient::start(&[(200, json!({"from": "client"}))]).await;
        let answer = call(state(client.machine()), method, path, body).await;
        assert_eq!(answer, (StatusCode::OK, json!({"from": "client"})));
        assert_eq!(
            client.requests(),
            [(format!("{method} {client_path}"), body.to_owned())]
        );
    }
}

#[tokio::test]
async fn other_answers_keep_their_status_and_body() {
    for (status, body) in [
        (201, json!({"id": 3})),
        (204, Value::Null),
        (400, json!({"message": "Each process needs a name"})),
        (403, json!({"message": "No key", "code": "key_missing"})),
        (404, json!({"message": "Hold not found"})),
        (409, json!({"message": "Reload", "code": "stale_revision"})),
        (500, json!({"message": "Disk full"})),
    ] {
        let client = FakeClient::start(&[(status, body.clone())]).await;
        let answer = call(state(client.machine()), "GET", "keep-awake", "").await;
        assert_eq!(answer, (StatusCode::from_u16(status).unwrap(), body));
    }
}

#[tokio::test]
async fn an_empty_404_means_that_the_client_is_outdated() {
    let client = FakeClient::start(&[(404, Value::Null)]).await;
    let (status, body) = call(state(client.machine()), "GET", "keep-awake", "").await;
    assert_eq!(status, StatusCode::NOT_IMPLEMENTED);
    assert_eq!(body["code"], "outdated_client");
}

fn assert_key_rejected((status, body): (StatusCode, Value)) {
    assert_eq!(status, StatusCode::BAD_GATEWAY);
    assert_eq!(body["code"], "key_rejected");
    let message = body["message"].as_str().unwrap();
    assert!(
        message.contains("key") && message.contains("clock"),
        "{message}"
    );
}

#[tokio::test]
async fn a_rejected_signature_names_the_key_and_the_clock() {
    let client = FakeClient::start(&[(401, Value::Null)]).await;
    assert_key_rejected(call(state(client.machine()), "GET", "keep-awake", "").await);
}

#[tokio::test]
async fn a_wrong_key_does_not_reach_a_client_on_this_computer() {
    let client = FakeClient::start_with(&[(200, json!({}))], true).await;
    for ip in ["127.0.0.1", "0.0.0.0"] {
        let mut machine = machine(client.port, &generate_key());
        machine["ip"] = json!(ip);
        let answer = call(state(machine), "GET", "keep-awake", "").await;
        if cfg!(windows) && ip == "0.0.0.0" {
            // Windows cannot connect to this address, so there is no key check.
            assert_eq!(answer.1["code"], "unreachable");
        } else {
            assert_key_rejected(answer);
        }
    }
    assert!(client.requests().is_empty());

    let (status, _) = call(state(client.machine()), "GET", "keep-awake", "").await;
    assert_eq!(status, StatusCode::OK);
}

#[tokio::test]
async fn a_machine_that_does_not_answer_is_unreachable() {
    let closed = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let closed_port = closed.local_addr().unwrap().port();
    drop(closed);
    let silent = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let silent_port = silent.local_addr().unwrap().port();

    for port in [closed_port, silent_port] {
        let started = Instant::now();
        let (status, body) = call(
            state(machine(port, &generate_key())),
            "GET",
            "processes",
            "",
        )
        .await;
        assert_eq!(status, StatusCode::BAD_GATEWAY);
        assert_eq!(body["code"], "unreachable");
        assert!(started.elapsed() < Duration::from_secs(8));
    }
}

#[tokio::test]
async fn a_machine_without_a_client_setup_is_not_called() {
    let client = FakeClient::start(&[(200, json!({}))]).await;
    for (field, value) in [
        ("shutdown_auth_key", Value::Null),
        ("turn_off_port", Value::Null),
        ("can_be_turned_off", json!(false)),
    ] {
        let mut machine = client.machine();
        machine[field] = value;
        let (status, body) = call(state(machine), "GET", "keep-awake", "").await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{field}");
        assert_eq!(body["code"], "key_missing");
    }
    assert!(client.requests().is_empty());
}

#[tokio::test]
async fn an_unknown_machine_is_not_found() {
    let client = FakeClient::start(&[(200, json!({}))]).await;
    let request = Request::builder()
        .uri("/api/machines/02:00:00:00:00:99/keep-awake")
        .body(Body::empty())
        .unwrap();
    let (status, body) = send(state(client.machine()), request).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body["message"], "Machine not found.");
    assert!(client.requests().is_empty());
}

/// Browsers send a text body to another site without a preflight.
#[tokio::test]
async fn a_body_that_is_not_json_or_is_too_large_is_not_relayed() {
    let client = FakeClient::start(&[(201, json!({"id": 1}))]).await;
    let post = |content_type: &str, body: String| {
        Request::builder()
            .method("POST")
            .uri(format!("/api/machines/{MAC}/holds"))
            .header("content-type", content_type)
            .body(Body::from(body))
            .unwrap()
    };
    let hold = r#"{"reason":"x","ttl_secs":60}"#.to_owned();
    for (request, expected) in [
        (
            post("text/plain", hold.clone()),
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
        ),
        (
            post("application/json", " ".repeat(64 * 1024 + 1)),
            StatusCode::PAYLOAD_TOO_LARGE,
        ),
    ] {
        let (status, body) = send(state(client.machine()), request).await;
        assert_eq!(status, expected);
        assert!(body["message"].is_string());
    }
    assert!(client.requests().is_empty());

    let request = post("application/json; charset=utf-8", hold);
    let (status, _) = send(state(client.machine()), request).await;
    assert_eq!(status, StatusCode::CREATED);
}

#[tokio::test]
async fn a_hold_id_cannot_name_another_client_route() {
    let client = FakeClient::start(&[(200, json!({}))]).await;
    for id in ["..%2Fmachines%2Fturn-off", "x", "-1", "%3Fa"] {
        let (status, body) = call(
            state(client.machine()),
            "DELETE",
            &format!("holds/{id}"),
            "",
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{id}");
        assert!(body["message"].is_string());
    }
    assert!(client.requests().is_empty());
}

fn refusal(state: &str) -> (u16, Value) {
    (
        409,
        json!({"state": state, "reasons": ["process qbittorrent"], "retry_after_secs": 600}),
    )
}

#[tokio::test]
async fn busy_returns_409_with_reasons() {
    let client = FakeClient::start(&[refusal("busy")]).await;
    let (status, body) = call(state(client.machine()), "POST", "remote-turn-off", "").await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(body["state"], "busy");
    assert_eq!(body["reasons"], json!(["process qbittorrent"]));
    assert!(body["message"].as_str().unwrap().contains("Ubuntu"));
    assert_eq!(client.paths(), ["POST /machines/turn-off"]);
}

#[tokio::test]
async fn grace_calls_force() {
    let client = FakeClient::start(&[refusal("grace"), (200, Value::Null)]).await;
    let (status, _) = call(state(client.machine()), "POST", "remote-turn-off", "").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        client.paths(),
        ["POST /machines/turn-off", "POST /machines/turn-off/force"]
    );
}

#[tokio::test]
async fn force_body_calls_force() {
    let client = FakeClient::start(&[(200, Value::Null)]).await;
    let (status, _) = call(
        state(client.machine()),
        "POST",
        "remote-turn-off",
        r#"{"force":true}"#,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(client.paths(), ["POST /machines/turn-off/force"]);
}

#[tokio::test]
async fn empty_body_still_works() {
    for body in ["", "{}", r#"{"force":false}"#] {
        let client = FakeClient::start(&[(200, Value::Null)]).await;
        let (status, answer) = call(state(client.machine()), "POST", "remote-turn-off", body).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(answer["message"], format!("Sent turn-off request to {MAC}"));
        assert_eq!(client.paths(), ["POST /machines/turn-off"]);
    }
}

#[tokio::test]
async fn malformed_body_is_400_and_sends_nothing() {
    let client = FakeClient::start(&[(200, Value::Null)]).await;
    for (content_type, body) in [
        ("application/json", r#"{"force":"#),
        ("application/json", r#"{"force":"yes"}"#),
        ("application/json", "null"),
        ("text/plain", r#"{"force":true}"#),
    ] {
        let request = Request::builder()
            .method("POST")
            .uri(format!("/api/machines/{MAC}/remote-turn-off"))
            .header("content-type", content_type)
            .body(Body::from(body))
            .unwrap();
        let (status, answer) = send(state(client.machine()), request).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        assert!(answer["message"].is_string());
    }
    assert!(client.requests().is_empty());
}

#[tokio::test]
async fn another_site_can_use_only_the_older_routes() {
    let dir = TempDir::new().unwrap();
    let path = |name: &str| dir.path().join(name).to_string_lossy().into_owned();
    let mut config = Config::default();
    config.storage.machines_db_path = path("machines.json");
    config.storage.access_history_path = path("history.json");
    let free = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    config.server.proxy_port = free.local_addr().unwrap().port();
    let url = format!("http://127.0.0.1:{}", config.server.proxy_port);
    drop(free);
    let server = tokio::spawn(proxy_server::start_with_shutdown(
        config,
        std::future::pending(),
    ));

    let http = reqwest::Client::new();
    tokio::time::timeout(Duration::from_secs(5), async {
        while http
            .get(format!("{url}/api/machines"))
            .send()
            .await
            .is_err()
        {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();

    let allowed_origin = |method: reqwest::Method, path: String, asks_for: &'static str| {
        let request = http
            .request(method, format!("{url}{path}"))
            .header("origin", "http://evil.example")
            .header("access-control-request-method", asks_for)
            .header("access-control-request-headers", "content-type");
        async move {
            let response = request.send().await.unwrap();
            response
                .headers()
                .get("access-control-allow-origin")
                .map(|value| value.to_str().unwrap().to_owned())
        }
    };

    for (method, path) in [
        ("GET", "keep-awake"),
        ("PUT", "keep-awake"),
        ("GET", "processes"),
        ("POST", "holds"),
        ("DELETE", "holds/1"),
        ("POST", "remote-turn-off"),
    ] {
        let path = format!("/api/machines/{MAC}/{path}");
        let preflight = allowed_origin(reqwest::Method::OPTIONS, path.clone(), method).await;
        assert_eq!(preflight, None, "preflight of {method} {path}");
        let direct = allowed_origin(method.parse().unwrap(), path.clone(), method).await;
        assert_eq!(direct, None, "{method} {path}");
    }
    for (method, path) in [
        ("GET", "/api/machines".to_owned()),
        ("POST", "/api/machines".to_owned()),
        ("PUT", format!("/api/machines/{MAC}")),
        ("GET", "/some-page".to_owned()),
    ] {
        let preflight = allowed_origin(reqwest::Method::OPTIONS, path.clone(), method).await;
        assert_eq!(preflight.as_deref(), Some("*"), "{method} {path}");
    }
    server.abort();
}

fn with_forward(ip: &str, target_port: u16) -> Value {
    json!({
        "name": "Proxy host", "mac": MAC, "ip": ip, "description": null,
        "turn_off_port": null, "can_be_turned_off": false,
        "port_forwards": [{"name": "Page", "local_port": 45_123, "target_port": target_port}]
    })
}

#[tokio::test]
async fn a_forward_to_the_local_client_cannot_be_saved() {
    let dir = TempDir::new().unwrap();
    let client_port = 4_112;
    let mut state = state(machine(9, &generate_key()));
    let config = Arc::make_mut(&mut state.config);
    config.server.client_port = client_port;
    config.storage.machines_db_path = dir
        .path()
        .join("machines.json")
        .to_string_lossy()
        .into_owned();
    let json_request = |method: &str, path: &str, body: Value| {
        Request::builder()
            .method(method)
            .uri(path)
            .header("content-type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap()
    };

    for ip in ["127.0.0.1", "127.8.8.8", "0.0.0.0"] {
        let mut added = with_forward(ip, client_port);
        added["mac"] = json!("02:00:00:00:00:02");
        let edited = with_forward(ip, client_port);
        for request in [
            json_request("POST", "/api/machines", added),
            json_request("PUT", &format!("/api/machines/{MAC}"), edited),
        ] {
            let (status, body) = send(state.clone(), request).await;
            assert_eq!(status, StatusCode::BAD_REQUEST);
            let message = body["errors"]["port_forwards"][0].as_str().unwrap();
            assert!(message.contains("Wakezilla client"), "{message}");
        }
    }
    let machines = state.machines.read().await;
    assert_eq!(machines.len(), 1);
    assert!(machines[0].port_forwards.is_empty());
    drop(machines);

    // The same port on another machine is a normal target.
    let mut remote = with_forward("192.0.2.1", client_port);
    remote["mac"] = json!("02:00:00:00:00:03");
    remote["port_forwards"][0]["local_port"] = json!(0);
    let (_, body) = send(state, json_request("POST", "/api/machines", remote)).await;
    let message = body["errors"]["port_forwards"][0].as_str().unwrap();
    assert!(!message.contains("Wakezilla client"), "{message}");
}

#[tokio::test]
async fn a_service_on_the_local_client_cannot_be_saved() {
    let mut state = state(machine(9, &generate_key()));
    Arc::make_mut(&mut state.config).server.client_port = 4_112;
    let service = r#"{"name":"Page","local_port":45124,"target_port":4112,"protocol":"http","name_source":"manual"}"#;
    let (status, body) = call(state.clone(), "POST", "services", service).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(body["error"].as_str().unwrap().contains("Wakezilla client"));
    assert!(state.machines.read().await[0].port_forwards.is_empty());
}

#[tokio::test]
async fn a_scanned_service_on_the_local_client_cannot_be_imported() {
    let dir = TempDir::new().unwrap();
    let client = FakeClient::start(&[(200, Value::Null)]).await;
    let mut state = state(client.machine());
    let config = Arc::make_mut(&mut state.config);
    config.server.client_port = client.port;
    config.storage.machines_db_path = dir
        .path()
        .join("machines.json")
        .to_string_lossy()
        .into_owned();

    let scan = json!({"mode": "custom", "ports": client.port.to_string()}).to_string();
    let (status, started) = call(state.clone(), "POST", "service-scans", &scan).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{started}");
    let id = started["id"].as_str().unwrap();
    let scan = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let scan = state.service_scans.get(id).unwrap();
            if !scan.state.is_active() {
                break scan;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();

    let selection = json!({"services": [
        {"result_id": scan.results[0].id, "name": "Page", "local_port": 45_125}
    ]});
    let request = Request::builder()
        .method("POST")
        .uri(format!("/api/service-scans/{id}/import"))
        .header("content-type", "application/json")
        .body(Body::from(selection.to_string()))
        .unwrap();
    let (status, body) = send(state.clone(), request).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(body["error"].as_str().unwrap().contains("Wakezilla client"));
    assert!(state.machines.read().await[0].port_forwards.is_empty());
}

#[tokio::test]
async fn an_answer_larger_than_1_mib_is_not_relayed() {
    const LIMIT: usize = 1024 * 1024;
    let text = |size: usize| json!("x".repeat(size - 2));

    let client = FakeClient::start(&[(200, text(LIMIT))]).await;
    let answer = call(state(client.machine()), "GET", "processes", "").await;
    assert!(answer == (StatusCode::OK, text(LIMIT)));

    let client = FakeClient::start(&[(200, text(LIMIT + 1))]).await;
    let (status, body) = call(state(client.machine()), "GET", "processes", "").await;
    assert_eq!(status, StatusCode::BAD_GATEWAY);
    assert!(body["message"].is_string());
}

async fn start_client(app: Router) -> Value {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move { axum::serve(listener, app).await });
    machine(port, &generate_key())
}

/// A page from a hostile client would run with the origin of the dashboard.
#[tokio::test]
async fn a_client_cannot_make_the_browser_show_a_page() {
    let hostile = Router::new().fallback(|| async { axum::response::Html("<script></script>") });
    let state = state(start_client(hostile).await);
    for mac in [MAC, "02:00:00:00:00:99"] {
        let request = Request::builder()
            .uri(format!("/api/machines/{mac}/keep-awake"))
            .body(Body::empty())
            .unwrap();
        let response = proxy_server::api_routes(state.clone())
            .oneshot(request)
            .await
            .unwrap();
        assert_eq!(response.headers()["content-type"], "application/json");
        assert_eq!(response.headers()["x-content-type-options"], "nosniff");
    }
}

#[tokio::test]
async fn an_old_client_on_this_computer_is_outdated() {
    let old = Router::new().route("/health", axum::routing::get(|| async { "ok" }));
    let machine = start_client(old).await;
    let (status, body) = call(state(machine), "GET", "keep-awake", "").await;
    assert_eq!(status, StatusCode::NOT_IMPLEMENTED);
    assert_eq!(body["code"], "outdated_client");
}
