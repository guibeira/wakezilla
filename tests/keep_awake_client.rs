use std::net::SocketAddr;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::body::{Body, Bytes};
use axum::extract::ConnectInfo;
use axum::http::{header, request::Builder, HeaderMap, Request, StatusCode};
use axum::Router;
use http_body_util::BodyExt;
use serde::de::DeserializeOwned;
use serde_json::{json, Value};
use tower::ServiceExt;
use wakezilla::client_server::{self, ClientOptions, PowerRequest};
use wakezilla::shutdown_auth::{
    generate_key, sign_request, sign_request_with_body, SignedRequestHeaders, NONCE_HEADER,
    SIGNATURE_HEADER, TIMESTAMP_HEADER,
};
use wakezilla_common::{
    AwakeState, HoldCreated, HoldSource, KeepAwakeError, KeepAwakeErrorCode, KeepAwakeView,
    RunningProgram, TurnOffRefusal, MAX_HOLD_SECS,
};

const TURN_OFF: &str = "/machines/turn-off";
const FORCE: &str = "/machines/turn-off/force";
const HOST: &str = "localhost:3001";

struct Reply {
    status: StatusCode,
    headers: HeaderMap,
    body: Bytes,
}

impl Reply {
    fn json<T: DeserializeOwned>(&self) -> T {
        serde_json::from_slice(&self.body)
            .unwrap_or_else(|error| panic!("{error}: {}", self.text()))
    }

    fn text(&self) -> &str {
        std::str::from_utf8(&self.body).unwrap()
    }

    #[track_caller]
    fn assert_error(&self, status: StatusCode, code: Option<KeepAwakeErrorCode>) {
        assert_eq!(self.status, status, "{}", self.text());
        let error: KeepAwakeError = self.json();
        assert_eq!(error.code, code);
        assert!(!error.message.is_empty());
    }
}

struct Client {
    app: Router,
    key: String,
    rules: PathBuf,
    power: Arc<Mutex<Vec<PowerRequest>>>,
    _dir: tempfile::TempDir,
}

impl Client {
    /// The locks of the computer that runs the tests must not change the results.
    fn new(rules: &str) -> Self {
        Self::with_file(Some(&format!("respect_system_locks = false\n{rules}")))
    }

    fn with_file(rules: Option<&str>) -> Self {
        Self::build(rules, Some(generate_key()))
    }

    fn unsigned(rules: &str) -> Self {
        Self::build(
            Some(&format!("respect_system_locks = false\n{rules}")),
            None,
        )
    }

    fn build(rules: Option<&str>, key: Option<String>) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("keep-awake.toml");
        if let Some(rules) = rules {
            std::fs::write(&path, rules).unwrap();
        }
        let power = Arc::new(Mutex::new(Vec::new()));
        let requests = power.clone();
        let app = client_server::build_router_with(ClientOptions {
            shutdown_key: key.clone(),
            rules_path: path.clone(),
            power: Arc::new(move |request| requests.lock().unwrap().push(request)),
        });
        Self {
            app,
            key: key.unwrap_or_default(),
            rules: path,
            power,
            _dir: dir,
        }
    }

    async fn send(&self, request: Request<Body>) -> Reply {
        let response = self.app.clone().oneshot(request).await.unwrap();
        Reply {
            status: response.status(),
            headers: response.headers().clone(),
            body: response.into_body().collect().await.unwrap().to_bytes(),
        }
    }

    /// The proxy asks for an automatic shutdown.
    async fn turn_off(&self) -> Reply {
        let signed = sign_request(&self.key, "POST", TURN_OFF).unwrap();
        let request = with_signature(lan("POST", TURN_OFF), signed);
        self.send(request.body(Body::empty()).unwrap()).await
    }

    #[track_caller]
    fn refusal(reply: &Reply, state: AwakeState) -> TurnOffRefusal {
        assert_eq!(reply.status, StatusCode::CONFLICT, "{}", reply.text());
        let refusal: TurnOffRefusal = reply.json();
        assert_eq!(refusal.state, state, "{:?}", refusal.reasons);
        refusal
    }

    async fn force(&self) -> Reply {
        let signed = sign_request(&self.key, "POST", FORCE).unwrap();
        let request = with_signature(lan("POST", FORCE), signed);
        self.send(request.body(Body::empty()).unwrap()).await
    }

    fn power(&self) -> Vec<PowerRequest> {
        self.power.lock().unwrap().clone()
    }

    async fn local(&self, method: &str, path: &str, body: Option<Value>) -> Reply {
        self.send(json_body(local(method, path), body)).await
    }

    /// A request that the proxy signs and relays.
    async fn network(&self, method: &str, path: &str, body: Option<Value>) -> Reply {
        let bytes = body.as_ref().map(Value::to_string).unwrap_or_default();
        let signed = sign_request_with_body(&self.key, method, path, bytes.as_bytes()).unwrap();
        let request = with_signature(lan(method, path), signed);
        self.send(json_body(request, body)).await
    }

    async fn view(&self) -> KeepAwakeView {
        let reply = self.local("GET", "/keep-awake", None).await;
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
        reply.json()
    }

    async fn hold(&self, hold: Value) -> u64 {
        let reply = self.local("POST", "/holds", Some(hold)).await;
        assert_eq!(reply.status, StatusCode::CREATED, "{}", reply.text());
        reply.json::<HoldCreated>().id
    }
}

fn from(peer: [u8; 4], method: &str, path: &str) -> Builder {
    Request::builder()
        .method(method)
        .uri(path)
        .extension(ConnectInfo(SocketAddr::from((peer, 50_000))))
}

fn local(method: &str, path: &str) -> Builder {
    from([127, 0, 0, 1], method, path).header(header::HOST, HOST)
}

fn lan(method: &str, path: &str) -> Builder {
    from([192, 168, 0, 9], method, path).header(header::HOST, "192.168.0.20:3001")
}

fn with_signature(request: Builder, signed: SignedRequestHeaders) -> Builder {
    request
        .header(TIMESTAMP_HEADER, signed.timestamp)
        .header(NONCE_HEADER, signed.nonce)
        .header(SIGNATURE_HEADER, signed.signature)
}

fn json_body(request: Builder, body: Option<Value>) -> Request<Body> {
    match body {
        Some(body) => request
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(body.to_string())),
        None => request.body(Body::empty()),
    }
    .unwrap()
}

/// A process that lives until the test ends, also when the test fails.
struct Sleeper {
    child: Child,
    /// Unique on this computer, so a rule finds only this process.
    argument: String,
}

impl Sleeper {
    fn new() -> Self {
        static COUNT: AtomicUsize = AtomicUsize::new(100);
        let count = COUNT.fetch_add(1, Ordering::Relaxed);
        let argument = format!("{count}{:07}", std::process::id());
        let mut command = Command::new(Self::name());
        if cfg!(windows) {
            command.args(["127.0.0.1", "-n"]);
        }
        let child = command
            .arg(&argument)
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        Self { child, argument }
    }

    fn name() -> &'static str {
        if cfg!(windows) {
            "ping"
        } else {
            "sleep"
        }
    }

    fn kill(&mut self) {
        self.child.kill().unwrap();
        self.child.wait().unwrap();
    }
}

impl Drop for Sleeper {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

// Decision

#[tokio::test(start_paused = true)]
async fn shutdown_waits_for_a_process_and_for_the_final_wait() {
    let mut process = Sleeper::new();
    let client = Client::new(&format!(
        "grace_minutes = 4\n[[process]]\nname = \"{}\"\nargs_contains = \"{}\"",
        Sleeper::name(),
        process.argument
    ));

    let busy = Client::refusal(&client.turn_off().await, AwakeState::Busy);
    assert_eq!(
        busy.reasons,
        [format!("process {} running", Sleeper::name())]
    );
    assert_eq!(busy.retry_after_secs, 240);

    process.kill();
    let grace = Client::refusal(&client.turn_off().await, AwakeState::Grace);
    assert!((239..=240).contains(&grace.retry_after_secs));
    assert_eq!(client.power(), []);

    tokio::time::advance(Duration::from_secs(grace.retry_after_secs)).await;
    let accepted = client.turn_off().await;
    assert_eq!(accepted.status, StatusCode::OK);
    assert_eq!(accepted.text(), "Shutting down this machine");
    assert_eq!(client.power(), [PowerRequest { ignore_locks: true }]);
}

#[tokio::test(start_paused = true)]
async fn service_start_with_rules_begins_in_grace() {
    let client = Client::new("grace_minutes = 1\n[[process]]\nname = \"no-such-program\"");
    let grace = Client::refusal(&client.turn_off().await, AwakeState::Grace);
    assert_eq!(grace.retry_after_secs, 60);
    let view = client.view().await;
    assert_eq!(view.state, AwakeState::Grace);
    assert_eq!(view.grace_remaining_secs, Some(60));

    tokio::time::advance(Duration::from_secs(60)).await;
    assert_eq!(client.turn_off().await.status, StatusCode::OK);
}

#[tokio::test]
async fn without_rules_and_holds_the_shutdown_is_accepted() {
    let client = Client::with_file(None);
    let view = client.view().await;
    if !view.system_locks.is_empty() {
        eprintln!("skipping: this computer holds {:?}", view.system_locks);
        return;
    }
    assert_eq!(view.revision, "absent");
    assert_eq!(view.state, AwakeState::Idle);
    assert_eq!(client.turn_off().await.status, StatusCode::OK);
    // The default respects system locks, so the suspend must not ignore them.
    assert_eq!(
        client.power(),
        [PowerRequest {
            ignore_locks: false
        }]
    );
}

#[tokio::test]
async fn force_ignores_work_and_system_locks() {
    let client = Client::with_file(None);
    client
        .hold(json!({"reason": "job", "pid": std::process::id()}))
        .await;
    let reply = client.force().await;
    assert_eq!(reply.status, StatusCode::OK);
    assert_eq!(reply.text(), "Shutting down this machine");
    assert_eq!(client.power(), [PowerRequest { ignore_locks: true }]);
}

#[tokio::test(start_paused = true)]
async fn one_countdown_calls_the_power_action_once() {
    let client = Client::new("");
    let accepted = [client.turn_off().await, client.turn_off().await];
    tokio::time::advance(Duration::from_secs(9)).await;
    for reply in accepted
        .into_iter()
        .chain([client.turn_off().await, client.force().await])
    {
        assert_eq!(reply.status, StatusCode::OK);
        assert_eq!(reply.text(), "Shutting down this machine");
    }
    assert_eq!(client.power().len(), 1);

    // The machine stayed on, so a later request counts again.
    tokio::time::advance(Duration::from_secs(1)).await;
    assert_eq!(client.turn_off().await.status, StatusCode::OK);
    assert_eq!(client.power().len(), 2);
}

#[tokio::test]
async fn an_accepted_shutdown_continues_when_the_caller_leaves() {
    let (automatic, forced) = (Client::new(""), Client::new(""));
    // The first poll starts the work, then the request is dropped.
    let _ = tokio::time::timeout(Duration::ZERO, automatic.turn_off()).await;
    let _ = tokio::time::timeout(Duration::ZERO, forced.force()).await;
    for client in [automatic, forced] {
        for _ in 0..200 {
            if client.power().is_empty() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }
        assert_eq!(client.power().len(), 1);
    }
}

/// The time between the samples is not real, but the writes are.
#[cfg(target_os = "linux")]
#[tokio::test(start_paused = true)]
async fn a_disk_rule_follows_the_samples() {
    use std::io::{Read, Write};
    // The system folder for temporary files can be in memory, which is not disk use.
    let dir = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let data = dir.path().join("data");
    let mut writer = Command::new("sh")
        .args([
            "-c",
            r#"while read -r _; do printf %3000000d 0 > "$0"; echo; done"#,
        ])
        .arg(&data)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let client = Client::new(&format!(
        "grace_minutes = 1\n[[process]]\nname = \"sh\"\nargs_contains = \"{}\"\nmin_io_kbps = 50",
        data.display()
    ));
    let sleep = |secs| tokio::time::sleep(Duration::from_secs_f32(secs));

    let busy = Client::refusal(&client.turn_off().await, AwakeState::Busy);
    assert_eq!(
        busy.reasons,
        ["process sh running, disk use not measured yet"]
    );
    sleep(1.0).await;
    let mut stdin = writer.stdin.take().unwrap();
    stdin.write_all(b"\n").unwrap();
    let mut stdout = writer.stdout.take().unwrap();
    stdout.read_exact(&mut [0]).unwrap();

    // The second sample: 3 MB in 15 s.
    sleep(15.5).await;
    Client::refusal(&client.turn_off().await, AwakeState::Busy);
    let rule = client.view().await.rule_status.remove(0);
    let io_kbps = rule.io_kbps.unwrap();
    assert!((200..260).contains(&io_kbps), "{io_kbps} KB/s");

    // The third sample sees no writes, and its time starts the final wait.
    sleep(15.0).await;
    let grace = Client::refusal(&client.turn_off().await, AwakeState::Grace);
    assert_eq!(grace.retry_after_secs, 59);
    sleep(59.0).await;
    let rule = client.view().await.rule_status.remove(0);
    assert!(rule.running && !rule.active);
    assert_eq!(client.turn_off().await.status, StatusCode::OK);

    drop(stdin);
    writer.wait().unwrap();
}

// Holds

#[tokio::test(start_paused = true)]
async fn ttl_hold_expires() {
    let client = Client::new("grace_minutes = 1");
    let id = client
        .hold(json!({"reason": "Keep on", "source": "keep_on", "ttl_secs": 100}))
        .await;
    let hold = client.view().await.holds.remove(0);
    assert_eq!((hold.id, hold.source), (id, HoldSource::KeepOn));
    assert_eq!((hold.pid, hold.remaining_secs), (None, Some(100)));

    let busy = Client::refusal(&client.turn_off().await, AwakeState::Busy);
    assert_eq!(busy.reasons, ["hold: Keep on"]);
    assert_eq!(busy.retry_after_secs, 60);

    tokio::time::advance(Duration::from_secs(100)).await;
    assert_eq!(client.view().await.holds, []);
    Client::refusal(&client.turn_off().await, AwakeState::Grace);
    tokio::time::advance(Duration::from_secs(60)).await;
    assert_eq!(client.turn_off().await.status, StatusCode::OK);
}

#[tokio::test(start_paused = true)]
async fn a_short_hold_that_nobody_saw_still_starts_the_final_wait() {
    let client = Client::new("");
    // The first sample ends before the hold starts, and the next one is 15 s later.
    tokio::time::sleep(Duration::from_secs(1)).await;
    client.hold(json!({"reason": "short", "ttl_secs": 1})).await;
    tokio::time::advance(Duration::from_secs(2)).await;
    Client::refusal(&client.turn_off().await, AwakeState::Grace);
}

#[tokio::test]
async fn pid_hold_ends_after_kill_9() {
    let client = Client::new("");
    let mut process = Sleeper::new();
    let id = client
        .hold(json!({"reason": "job", "pid": process.child.id()}))
        .await;
    let hold = client.view().await.holds.remove(0);
    assert_eq!((hold.id, hold.source), (id, HoldSource::Cli));
    assert_eq!(hold.pid, Some(process.child.id()));
    assert_eq!(hold.remaining_secs, None);
    Client::refusal(&client.turn_off().await, AwakeState::Busy);

    process.kill();
    Client::refusal(&client.turn_off().await, AwakeState::Grace);
    assert_eq!(client.view().await.holds, []);
}

#[tokio::test]
async fn a_released_hold_ends() {
    let client = Client::new("grace_minutes = 0");
    let first = client.hold(json!({"reason": "a", "ttl_secs": 60})).await;
    let second = client.hold(json!({"reason": "b", "ttl_secs": 60})).await;
    assert_ne!(first, second);

    let path = format!("/holds/{first}");
    let released = client.local("DELETE", &path, None).await;
    assert_eq!(released.status, StatusCode::NO_CONTENT);
    for path in [path.as_str(), "/holds/not-a-number"] {
        client
            .local("DELETE", path, None)
            .await
            .assert_error(StatusCode::NOT_FOUND, None);
    }

    Client::refusal(&client.turn_off().await, AwakeState::Busy);
    let path = format!("/holds/{second}");
    let released = client.network("DELETE", &path, None).await;
    assert_eq!(released.status, StatusCode::NO_CONTENT);
    assert_eq!(client.turn_off().await.status, StatusCode::OK);
}

#[tokio::test]
async fn hold_without_pid_or_ttl_is_400() {
    let client = Client::new("");
    for body in [json!({"reason": "job"}), json!({"ttl_secs": 5}), json!([])] {
        client
            .local("POST", "/holds", Some(body))
            .await
            .assert_error(StatusCode::BAD_REQUEST, None);
    }
    client
        .local("POST", "/holds", None)
        .await
        .assert_error(StatusCode::BAD_REQUEST, None);
    assert_eq!(client.view().await.holds, []);
}

#[tokio::test]
async fn extreme_ttl_is_400() {
    let client = Client::new("");
    for ttl in [
        json!(0),
        json!(-1),
        json!(1.5),
        json!(MAX_HOLD_SECS + 1),
        json!(u64::MAX),
        json!(1e30),
    ] {
        client
            .local(
                "POST",
                "/holds",
                Some(json!({"reason": "x", "ttl_secs": ttl})),
            )
            .await
            .assert_error(StatusCode::BAD_REQUEST, None);
    }
    for ttl in [1, MAX_HOLD_SECS] {
        client.hold(json!({"reason": "x", "ttl_secs": ttl})).await;
    }
}

#[tokio::test]
async fn too_many_holds_are_400() {
    let client = Client::new("");
    for _ in 0..100 {
        let reason = "\u{1}".repeat(500);
        client.hold(json!({"reason": reason, "ttl_secs": 60})).await;
    }
    let extra = Some(json!({"reason": "x", "ttl_secs": 60}));
    client
        .local("POST", "/holds", extra)
        .await
        .assert_error(StatusCode::BAD_REQUEST, None);
    assert_eq!(client.view().await.holds.len(), 100);
    // The proxy reads no more than this of a refusal.
    assert!(client.turn_off().await.body.len() < 64 * 1024);
}

#[tokio::test]
async fn a_long_reason_is_cut_and_the_work_stays_protected() {
    let client = Client::new("");
    for reason in ["é".repeat(100), "é".repeat(101)] {
        client.hold(json!({"reason": reason, "ttl_secs": 60})).await;
    }
    let holds = client.view().await.holds;
    assert_eq!(holds[0].reason, "é".repeat(100));
    assert_eq!(holds[1].reason, "é".repeat(100) + "…");
}

#[tokio::test]
async fn hold_for_a_missing_process_is_404() {
    let client = Client::new("");
    let mut process = Sleeper::new();
    process.kill();
    for pid in [process.child.id(), u32::MAX] {
        client
            .local("POST", "/holds", Some(json!({"reason": "x", "pid": pid})))
            .await
            .assert_error(StatusCode::NOT_FOUND, None);
    }
}

#[tokio::test]
async fn network_hold_with_pid_is_400() {
    let client = Client::new("");
    let pid = std::process::id();
    client
        .network("POST", "/holds", Some(json!({"reason": "x", "pid": pid})))
        .await
        .assert_error(StatusCode::BAD_REQUEST, None);
    client
        .network(
            "POST",
            "/holds",
            Some(json!({"reason": "x", "pid": pid, "ttl_secs": 60})),
        )
        .await
        .assert_error(StatusCode::BAD_REQUEST, None);
    let accepted = client
        .network(
            "POST",
            "/holds",
            Some(json!({"reason": "x", "ttl_secs": 60})),
        )
        .await;
    assert_eq!(accepted.status, StatusCode::CREATED);
}

#[tokio::test]
async fn force_clears_timed_holds_and_keeps_pid_holds() {
    let client = Client::new("");
    client
        .hold(json!({"reason": "timed", "ttl_secs": 600}))
        .await;
    let job = client
        .hold(json!({"reason": "job", "pid": std::process::id()}))
        .await;
    assert_eq!(client.force().await.status, StatusCode::OK);
    let left: Vec<_> = client.view().await.holds.iter().map(|h| h.id).collect();
    assert_eq!(left, [job]);
}

#[tokio::test(start_paused = true)]
async fn hold_during_the_shutdown_countdown_is_409() {
    let hold = || Some(json!({"reason": "late", "ttl_secs": 60}));
    let client = Client::new("");
    assert_eq!(client.turn_off().await.status, StatusCode::OK);
    tokio::time::advance(Duration::from_secs(9)).await;
    client
        .local("POST", "/holds", hold())
        .await
        .assert_error(StatusCode::CONFLICT, Some(KeepAwakeErrorCode::ShuttingDown));
    tokio::time::advance(Duration::from_secs(1)).await;
    let accepted = client.local("POST", "/holds", hold()).await;
    assert_eq!(accepted.status, StatusCode::CREATED);

    assert_eq!(client.force().await.status, StatusCode::OK);
    client
        .local("POST", "/holds", hold())
        .await
        .assert_error(StatusCode::CONFLICT, Some(KeepAwakeErrorCode::ShuttingDown));
}

// Rules file

#[tokio::test]
async fn saved_rules_apply_without_restart() {
    let client = Client::new("");
    let process = Sleeper::new();
    let before = client.view().await;
    assert_eq!(before.state, AwakeState::Idle);

    let rules = json!({
        "grace_minutes": 3,
        "respect_system_locks": false,
        "process": [{"name": Sleeper::name(), "args_contains": process.argument}],
    });
    let saved = client
        .network(
            "PUT",
            "/keep-awake",
            Some(json!({"revision": before.revision, "rules": rules})),
        )
        .await;
    assert_eq!(saved.status, StatusCode::OK, "{}", saved.text());
    let saved: KeepAwakeView = saved.json();
    assert_eq!(saved.rules.grace_minutes, 3);
    assert_ne!(saved.revision, before.revision);
    assert_eq!(saved.state, AwakeState::Busy);
    assert!(saved.rule_status[0].running && saved.rule_status[0].active);

    // The local page sees what the dashboard saved.
    assert_eq!(client.view().await, saved);
    let busy = Client::refusal(&client.turn_off().await, AwakeState::Busy);
    assert_eq!(busy.retry_after_secs, 180);
    let on_disk = std::fs::read_to_string(&client.rules).unwrap();
    assert!(on_disk.contains("grace_minutes = 3"), "{on_disk}");
}

#[tokio::test]
async fn stale_revision_is_409() {
    let client = Client::with_file(None);
    let update = |grace| json!({"revision": "absent", "rules": {"grace_minutes": grace, "respect_system_locks": false}});
    let first = client.local("PUT", "/keep-awake", Some(update(1))).await;
    assert_eq!(first.status, StatusCode::OK, "{}", first.text());
    client
        .local("PUT", "/keep-awake", Some(update(2)))
        .await
        .assert_error(
            StatusCode::CONFLICT,
            Some(KeepAwakeErrorCode::StaleRevision),
        );
    assert_eq!(client.view().await.rules.grace_minutes, 1);
}

#[tokio::test]
async fn invalid_rules_are_400() {
    let client = Client::with_file(None);
    for rules in [
        json!({"grace_minutes": 1441}),
        json!({"process": [{"name": " "}]}),
        json!({"process": [{"name": "a", "min_io_kpbs": 5}]}),
        json!({"process": [{"name": "a", "min_io_kbps": u64::MAX}]}),
    ] {
        client
            .local(
                "PUT",
                "/keep-awake",
                Some(json!({"revision": "absent", "rules": rules})),
            )
            .await
            .assert_error(StatusCode::BAD_REQUEST, None);
    }
    assert!(!client.rules.exists());
}

async fn assert_not_saved(client: &Client) {
    let revision = client.view().await.revision;
    client
        .local(
            "PUT",
            "/keep-awake",
            Some(json!({"revision": revision, "rules": {}})),
        )
        .await
        .assert_error(
            StatusCode::CONFLICT,
            Some(KeepAwakeErrorCode::FileNeedsAttention),
        );
}

#[tokio::test]
async fn hand_edit_is_not_overwritten() {
    let client = Client::new("");
    std::fs::write(&client.rules, "grace_minutes = 33").unwrap();
    assert_not_saved(&client).await;
    assert_eq!(
        std::fs::read_to_string(&client.rules).unwrap(),
        "grace_minutes = 33"
    );

    let absent = Client::with_file(None);
    std::fs::write(&absent.rules, "grace_minutes = 34").unwrap();
    assert_not_saved(&absent).await;
}

#[tokio::test]
async fn deleted_file_is_not_recreated_silently() {
    let client = Client::new("");
    std::fs::remove_file(&client.rules).unwrap();
    assert_not_saved(&client).await;
    assert!(!client.rules.exists());
}

#[tokio::test]
async fn invalid_file_keeps_auth_and_refuses_shutdown() {
    for broken in [
        "grace_minutes = ",
        "grace = 5",
        "grace_minutes = 9999",
        "\u{0}",
    ] {
        let client = Client::with_file(Some(broken));
        let unsigned = lan("POST", TURN_OFF).body(Body::empty()).unwrap();
        assert_eq!(client.send(unsigned).await.status, StatusCode::UNAUTHORIZED);

        let busy = Client::refusal(&client.turn_off().await, AwakeState::Busy);
        assert_eq!(busy.reasons[0], "keep-awake.toml has an error");
        assert!(client.view().await.file_error.is_some());
        assert_not_saved(&client).await;
        assert_eq!(std::fs::read_to_string(&client.rules).unwrap(), broken);

        assert_eq!(client.force().await.status, StatusCode::OK);
    }
}

// Access

#[tokio::test]
async fn turn_off_signature_does_not_work_on_force() {
    let client = Client::new("");
    let signed = sign_request(&client.key, "POST", TURN_OFF).unwrap();
    let request = with_signature(lan("POST", FORCE), signed);
    let reply = client.send(request.body(Body::empty()).unwrap()).await;
    assert_eq!(reply.status, StatusCode::UNAUTHORIZED);

    let unsigned = local("POST", FORCE).body(Body::empty()).unwrap();
    assert_eq!(client.send(unsigned).await.status, StatusCode::UNAUTHORIZED);
    assert_eq!(client.power(), []);
}

#[tokio::test]
async fn turn_off_with_origin_is_403() {
    let signed_client = Client::new("");
    for path in [TURN_OFF, FORCE] {
        let signed = sign_request(&signed_client.key, "POST", path).unwrap();
        let request = with_signature(lan("POST", path), signed);
        let request = request.header(header::ORIGIN, "http://192.168.0.20:3001");
        let reply = signed_client
            .send(request.body(Body::empty()).unwrap())
            .await;
        assert_eq!(reply.status, StatusCode::FORBIDDEN);
    }
    let unsigned_client = Client::unsigned("");
    for (path, origin) in [(TURN_OFF, "https://evil.example"), (FORCE, "null")] {
        let request = local("POST", path).header(header::ORIGIN, origin);
        let reply = unsigned_client
            .send(request.body(Body::empty()).unwrap())
            .await;
        assert_eq!(reply.status, StatusCode::FORBIDDEN);
    }
    assert_eq!(signed_client.power(), []);
    assert_eq!(unsigned_client.power(), []);
}

#[tokio::test]
async fn unsigned_client_hides_reasons() {
    let client = Client::unsigned("");
    client
        .hold(json!({"reason": "secret", "ttl_secs": 60}))
        .await;
    let request = || lan("POST", TURN_OFF).body(Body::empty()).unwrap();
    let busy = Client::refusal(&client.send(request()).await, AwakeState::Busy);
    assert!(busy.reasons.is_empty());
    assert_eq!(busy.retry_after_secs, 600);
    let force = lan("POST", FORCE).body(Body::empty()).unwrap();
    assert_eq!(client.send(force).await.status, StatusCode::OK);
}

/// Every configuration route with a valid body.
fn config_routes() -> [(&'static str, &'static str, Option<Value>); 5] {
    [
        ("GET", "/keep-awake", None),
        (
            "PUT",
            "/keep-awake",
            Some(json!({"revision": "absent", "rules": {}})),
        ),
        ("GET", "/processes", None),
        (
            "POST",
            "/holds",
            Some(json!({"reason": "x", "ttl_secs": 60})),
        ),
        ("DELETE", "/holds/1", None),
    ]
}

#[tokio::test]
async fn network_without_a_configured_key_is_403() {
    let client = Client::unsigned("");
    for (method, path, body) in config_routes() {
        client
            .send(json_body(lan(method, path), body))
            .await
            .assert_error(StatusCode::FORBIDDEN, Some(KeepAwakeErrorCode::KeyMissing));
    }
}

#[tokio::test]
async fn network_without_a_valid_signature_is_401() {
    let client = Client::new("");
    let rejected = Some(KeepAwakeErrorCode::KeyRejected);
    for (method, path, body) in config_routes() {
        client
            .send(json_body(lan(method, path), body.clone()))
            .await
            .assert_error(StatusCode::UNAUTHORIZED, rejected);

        let bytes = body.as_ref().map(Value::to_string).unwrap_or_default();
        let signed =
            sign_request_with_body(&generate_key(), method, path, bytes.as_bytes()).unwrap();
        client
            .send(json_body(with_signature(lan(method, path), signed), body))
            .await
            .assert_error(StatusCode::UNAUTHORIZED, rejected);
    }
}

#[tokio::test]
async fn a_request_without_a_known_peer_is_network() {
    let client = Client::new("");
    let request = Request::get("/keep-awake").header(header::HOST, HOST);
    client
        .send(request.body(Body::empty()).unwrap())
        .await
        .assert_error(
            StatusCode::UNAUTHORIZED,
            Some(KeepAwakeErrorCode::KeyRejected),
        );
}

/// A proxy on this computer can forward to its own LAN address. The peer is then
/// that address, and the visitor chooses the `Host`.
#[tokio::test]
async fn a_lan_peer_with_a_local_host_is_network() {
    let client = Client::new("");
    let request = |path| {
        from([192, 168, 0, 20], "GET", path)
            .header(header::HOST, HOST)
            .body(Body::empty())
            .unwrap()
    };
    client.send(request("/keep-awake")).await.assert_error(
        StatusCode::UNAUTHORIZED,
        Some(KeepAwakeErrorCode::KeyRejected),
    );
    let page = client.send(request("/local")).await;
    assert_eq!(page.status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn v1_signature_is_401_on_config_routes() {
    let client = Client::new("");
    for (method, path, body) in config_routes() {
        let signed = sign_request(&client.key, method, path).unwrap();
        client
            .send(json_body(with_signature(lan(method, path), signed), body))
            .await
            .assert_error(
                StatusCode::UNAUTHORIZED,
                Some(KeepAwakeErrorCode::KeyRejected),
            );
    }
}

#[tokio::test]
async fn swapped_body_is_401() {
    let client = Client::new("");
    let signed = sign_request_with_body(
        &client.key,
        "POST",
        "/holds",
        br#"{"reason":"x","ttl_secs":60}"#,
    )
    .unwrap();
    let request = with_signature(lan("POST", "/holds"), signed);
    client
        .send(json_body(
            request,
            Some(json!({"reason": "x", "ttl_secs": 61})),
        ))
        .await
        .assert_error(
            StatusCode::UNAUTHORIZED,
            Some(KeepAwakeErrorCode::KeyRejected),
        );
    assert_eq!(client.view().await.holds, []);
}

#[tokio::test]
async fn a_signed_request_works_only_once() {
    let client = Client::new("");
    let signed = sign_request_with_body(&client.key, "GET", "/keep-awake", b"").unwrap();
    let request = || {
        with_signature(lan("GET", "/keep-awake"), signed.clone())
            .body(Body::empty())
            .unwrap()
    };
    assert_eq!(client.send(request()).await.status, StatusCode::OK);
    assert_eq!(
        client.send(request()).await.status,
        StatusCode::UNAUTHORIZED
    );
}

#[tokio::test]
async fn local_access_needs_a_local_host() {
    let client = Client::new("");
    let send = |peer: SocketAddr, host: Option<&'static str>| {
        let mut request = Request::get("/keep-awake").extension(ConnectInfo(peer));
        if let Some(host) = host {
            request = request.header(header::HOST, host);
        }
        client.send(request.body(Body::empty()).unwrap())
    };
    for peer in [
        "127.0.0.1:5",
        "127.8.8.8:5",
        "[::1]:5",
        "[::ffff:127.0.0.1]:5",
    ] {
        for host in [
            "localhost",
            "localhost:3001",
            "127.0.0.1:3001",
            "[::1]",
            "[::1]:3001",
        ] {
            let reply = send(peer.parse().unwrap(), Some(host)).await;
            assert_eq!(reply.status, StatusCode::OK, "{peer} {host}");
        }
    }
    for host in [
        Some("evil.example:3001"),
        Some("localhost.evil.example"),
        Some("localhost:3001@evil.example"),
        Some("192.168.0.20:3001"),
        Some(""),
        None,
    ] {
        send("127.0.0.1:5".parse().unwrap(), host)
            .await
            .assert_error(StatusCode::FORBIDDEN, None);
    }
}

#[tokio::test]
async fn local_writes_need_the_own_origin_and_json() {
    let client = Client::new("");
    let body = || Body::from(r#"{"reason":"x","ttl_secs":60}"#);
    let json = "application/json; charset=utf-8";
    let post = |origin: Option<&'static str>, content_type: Option<&'static str>| {
        let mut request = local("POST", "/holds");
        for (name, value) in [
            (header::ORIGIN, origin),
            (header::CONTENT_TYPE, content_type),
        ] {
            if let Some(value) = value {
                request = request.header(name, value);
            }
        }
        client.send(request.body(body()).unwrap())
    };
    for origin in [None, Some("http://localhost:3001")] {
        let reply = post(origin, Some(json)).await;
        assert_eq!(reply.status, StatusCode::CREATED);
    }
    for origin in [
        "https://evil.example",
        "http://localhost:8080",
        "https://localhost:3001",
        "null",
    ] {
        post(Some(origin), Some(json))
            .await
            .assert_error(StatusCode::FORBIDDEN, None);
        let delete = local("DELETE", "/holds/1").header(header::ORIGIN, origin);
        client
            .send(delete.body(Body::empty()).unwrap())
            .await
            .assert_error(StatusCode::FORBIDDEN, None);
    }
    for content_type in [
        None,
        Some("text/plain"),
        Some("text/plain; application/json"),
    ] {
        post(None, content_type)
            .await
            .assert_error(StatusCode::UNSUPPORTED_MEDIA_TYPE, None);
    }
    assert_eq!(client.view().await.holds.len(), 2);
}

#[tokio::test]
async fn a_large_body_is_refused() {
    let client = Client::new("");
    let hold = |len| Some(json!({"reason": "x".repeat(len), "ttl_secs": 60}));
    let accepted = client.local("POST", "/holds", hold(60 * 1024)).await;
    assert_eq!(accepted.status, StatusCode::CREATED);
    client
        .local("POST", "/holds", hold(64 * 1024))
        .await
        .assert_error(StatusCode::PAYLOAD_TOO_LARGE, None);
}

// Local page

#[tokio::test]
async fn the_local_page_cannot_be_framed() {
    let client = Client::new("");
    let home = client.local("GET", "/", None).await;
    assert!(home.status.is_redirection());
    assert_eq!(home.headers[header::LOCATION], "/local");

    for path in ["/local", "/index.html"] {
        let page = client.local("GET", path, None).await;
        assert_eq!(page.status, StatusCode::OK);
        assert_eq!(page.headers[header::CONTENT_TYPE], "text/html");
        assert_eq!(
            page.headers[header::CONTENT_SECURITY_POLICY],
            "frame-ancestors 'none'"
        );
        assert_eq!(page.headers[header::X_FRAME_OPTIONS], "DENY");
    }
    for path in ["/missing.js", "/../Cargo.toml", "/other"] {
        let missing = client.local("GET", path, None).await;
        assert_eq!(missing.status, StatusCode::NOT_FOUND);
    }
}

/// The proxy reads an empty 404 as a client that is too old for a route.
#[tokio::test]
async fn unknown_routes_are_an_empty_404() {
    let client = Client::new("");
    for method in ["GET", "POST", "PUT", "PATCH", "DELETE"] {
        for request in [lan(method, "/new-route"), local(method, "/holds/1/extra")] {
            let reply = client.send(request.body(Body::empty()).unwrap()).await;
            assert_eq!(reply.status, StatusCode::NOT_FOUND, "{method}");
            assert_eq!(reply.text(), "");
        }
    }
}

#[tokio::test]
async fn network_cannot_open_the_local_page() {
    let client = Client::new("");
    let rebound = |path| from([127, 0, 0, 1], "GET", path).header(header::HOST, "evil.example");
    for path in ["/", "/local", "/index.html"] {
        for request in [lan("GET", path), rebound(path)] {
            let reply = client.send(request.body(Body::empty()).unwrap()).await;
            assert_eq!(reply.status, StatusCode::FORBIDDEN, "{path}");
        }
    }
}

// Programs

#[tokio::test(start_paused = true)]
async fn processes_lists_running_programs() {
    let client = Client::new("");
    let _process = Sleeper::new();
    let reply = client.network("GET", "/processes", None).await;
    assert_eq!(reply.status, StatusCode::OK);
    let programs: Vec<RunningProgram> = reply.json();
    let is_sleeper =
        |p: &&RunningProgram| p.name.to_lowercase().trim_end_matches(".exe") == Sleeper::name();
    assert_eq!(programs.iter().filter(is_sleeper).count(), 1);
    assert!(programs.is_sorted_by_key(|p| std::cmp::Reverse(p.io_kbps)));
}

// The real server

#[tokio::test]
async fn the_server_knows_that_a_loopback_peer_is_local() {
    let dir = tempfile::tempdir().unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/keep-awake", listener.local_addr().unwrap());
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let server = tokio::spawn(client_server::serve(
        listener,
        ClientOptions {
            shutdown_key: None,
            rules_path: dir.path().join("keep-awake.toml"),
            power: Arc::new(|_| panic!("no power action in this test")),
        },
        async {
            let _ = stopped.await;
        },
    ));

    let http = reqwest::Client::builder().no_proxy().build().unwrap();
    let local = http.get(&url).send().await.unwrap();
    assert_eq!(local.status().as_u16(), 200);
    let other_site = http.get(&url).header("host", "evil.example");
    assert_eq!(other_site.send().await.unwrap().status().as_u16(), 403);

    stop.send(()).unwrap();
    drop(http);
    server.await.unwrap().unwrap();
}
