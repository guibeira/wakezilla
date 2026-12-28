//! Runs the real `wakezilla hold` against a loopback stand-in for the client service.
//! Every call passes `--port`, so a real client on this machine is never reached.

use axum::{extract::State, http::StatusCode, routing::post, Json, Router};
use std::process::{Command, Output, Stdio};
use std::sync::{Arc, Mutex};
use wakezilla_common::{HoldCreated, HoldSource, NewHold};

type Added = Arc<Mutex<Vec<NewHold>>>;

async fn service(status: StatusCode) -> (u16, Added) {
    let added = Added::default();
    let router = Router::new()
        .route(
            "/holds",
            post(
                move |State(added): State<Added>, Json(hold): Json<NewHold>| async move {
                    added.lock().unwrap().push(hold);
                    (status, Json(HoldCreated { id: 1 }))
                },
            ),
        )
        .with_state(added.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move { axum::serve(listener, router).await });
    (port, added)
}

fn hold(port: u16, args: &[&str]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_wakezilla"));
    command
        .args(["hold", "--port", &port.to_string()])
        .args(args)
        .env("WAKEZILLA_DISABLE_POWER", "1")
        // Loopback calls must ignore the system proxy.
        .env("HTTP_PROXY", "http://127.0.0.1:9")
        .env("http_proxy", "http://127.0.0.1:9")
        .env_remove("NO_PROXY")
        .env_remove("no_proxy")
        .stdin(Stdio::null());
    command
}

/// The fake service must keep answering while the binary runs.
async fn run(mut command: Command) -> Output {
    tokio::task::spawn_blocking(move || command.output().unwrap())
        .await
        .unwrap()
}

#[cfg(unix)]
#[tokio::test]
async fn command_exit_code_is_returned() {
    let (port, added) = service(StatusCode::CREATED).await;

    let status = run(hold(port, &["--", "sh", "-c", "exit 7"])).await.status;

    assert_eq!(status.code(), Some(7));
    assert_eq!(added.lock().unwrap().len(), 1);
}

#[cfg(unix)]
#[tokio::test]
async fn command_does_not_start_without_the_service() {
    let free = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let closed = free.local_addr().unwrap().port();
    drop(free);
    let (refusing, _) = service(StatusCode::CONFLICT).await;
    let dir = tempfile::tempdir().unwrap();
    let marker = dir.path().join("started");

    for port in [closed, refusing] {
        let output = run(hold(port, &["--", "touch", marker.to_str().unwrap()])).await;

        assert_eq!(output.status.code(), Some(1));
        assert!(!output.stderr.is_empty());
        assert!(!marker.exists());
    }
}

#[cfg(unix)]
#[tokio::test]
async fn exec_keeps_the_registered_pid() {
    let (port, added) = service(StatusCode::CREATED).await;

    let child = hold(port, &["--", "sh", "-c", "echo $$"])
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let pid = child.id();
    let output = tokio::task::spawn_blocking(move || child.wait_with_output().unwrap())
        .await
        .unwrap();

    assert_eq!(
        String::from_utf8_lossy(&output.stdout).trim(),
        pid.to_string()
    );
    let added = added.lock().unwrap();
    assert_eq!(added[0].pid, Some(pid));
    assert_eq!(added[0].ttl_secs, None);
}

#[cfg(unix)]
#[tokio::test]
async fn arguments_are_not_sent() {
    let (port, added) = service(StatusCode::CREATED).await;

    let status = run(hold(
        port,
        &["--", "/bin/sh", "-c", "true", "--password=hunter2"],
    ))
    .await
    .status;

    assert!(status.success());
    let added = added.lock().unwrap();
    assert_eq!(added[0].reason, "sh");
    assert_eq!(added[0].source, HoldSource::Cli);
    assert!(!serde_json::to_string(&*added).unwrap().contains("hunter2"));
}

#[tokio::test]
async fn pid_and_duration_register_and_return() {
    let (port, added) = service(StatusCode::CREATED).await;

    let output = run(hold(port, &["--for", "1h30m"])).await;
    assert!(output.status.success());
    assert!(String::from_utf8_lossy(&output.stdout).contains("Hold 1"));
    let status = run(hold(port, &["--pid", "4242", "--reason", "backup"]))
        .await
        .status;
    assert!(status.success());

    let added = added.lock().unwrap();
    assert_eq!((added[0].ttl_secs, added[0].pid), (Some(5400), None));
    assert_eq!((added[1].ttl_secs, added[1].pid), (None, Some(4242)));
    assert_eq!(added[1].reason, "backup");
}
