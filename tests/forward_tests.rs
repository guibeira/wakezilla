use std::io::ErrorKind;
use std::sync::Arc;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::Mutex;

use wakezilla::forward;
use wakezilla::shutdown_auth::{
    generate_key, ReplayGuard, SignedRequestHeaders, NONCE_HEADER, SIGNATURE_HEADER,
    TIMESTAMP_HEADER,
};

#[tokio::test]
async fn turn_off_remote_machine_sends_post_request() {
    let listener = match TcpListener::bind("127.0.0.1:0").await {
        Ok(listener) => listener,
        Err(err) if err.kind() == ErrorKind::PermissionDenied => {
            eprintln!(
                "skipping forward test because binding TCP sockets is not permitted: {}",
                err
            );
            return;
        }
        Err(err) => panic!("failed to bind http test listener: {err}"),
    };
    let addr = listener.local_addr().expect("failed to read listener addr");

    let received = Arc::new(Mutex::new(None));
    let received_clone = received.clone();

    let server_task = tokio::spawn(async move {
        if let Ok((mut socket, _)) = listener.accept().await {
            let mut buf = vec![0u8; 1024];
            if let Ok(n) = socket.read(&mut buf).await {
                if n > 0 {
                    let request = String::from_utf8_lossy(&buf[..n]).to_string();
                    *received_clone.lock().await = Some(request);
                }
            }
            let _ = socket
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok")
                .await;
        }
    });

    let key = generate_key();
    forward::turn_off_remote_machine(&addr.ip().to_string(), addr.port(), Some(&key))
        .await
        .expect("turn_off_remote_machine should succeed");

    server_task.await.expect("server task panicked");

    let request = received.lock().await.clone().expect("no request captured");
    assert!(request.starts_with("POST /machines/turn-off"));

    let header = |name: &str| {
        request.lines().find_map(|line| {
            let (candidate, value) = line.split_once(':')?;
            candidate
                .eq_ignore_ascii_case(name)
                .then(|| value.trim().to_string())
        })
    };
    let signed = SignedRequestHeaders {
        timestamp: header(TIMESTAMP_HEADER).expect("timestamp header missing"),
        nonce: header(NONCE_HEADER).expect("nonce header missing"),
        signature: header(SIGNATURE_HEADER).expect("signature header missing"),
    };
    ReplayGuard::default()
        .verify(
            &key,
            "POST",
            "/machines/turn-off",
            &signed,
            wakezilla::shutdown_auth::unix_timestamp(),
        )
        .expect("proxy request should have a valid signature");

    let host_line = request
        .lines()
        .find(|line| line.to_ascii_lowercase().starts_with("host:"))
        .unwrap_or_else(|| panic!("Host header missing in request: {request}"));

    let host_value = host_line.split_once(':').map(|(_, value)| value.trim());
    let expected_ip = addr.ip().to_string();
    let expected_with_port = format!("{}:{}", expected_ip, addr.port());
    assert!(
        matches!(host_value, Some(value) if value.eq_ignore_ascii_case(&expected_ip) || value.eq_ignore_ascii_case(&expected_with_port)),
        "unexpected host header: {host_line}"
    );
}

#[tokio::test]
async fn verify_remote_client_sends_signed_secure_health_request() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let key = generate_key();
    let key_for_server = key.clone();

    let server_task = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut buf = vec![0u8; 2048];
        let n = socket.read(&mut buf).await.unwrap();
        let request = String::from_utf8_lossy(&buf[..n]);
        assert!(request.starts_with("GET /health/secure"));
        let header = |name: &str| {
            request.lines().find_map(|line| {
                let (candidate, value) = line.split_once(':')?;
                candidate
                    .eq_ignore_ascii_case(name)
                    .then(|| value.trim().to_string())
            })
        };
        let signed = SignedRequestHeaders {
            timestamp: header(TIMESTAMP_HEADER).unwrap(),
            nonce: header(NONCE_HEADER).unwrap(),
            signature: header(SIGNATURE_HEADER).unwrap(),
        };
        ReplayGuard::default()
            .verify(
                &key_for_server,
                "GET",
                "/health/secure",
                &signed,
                wakezilla::shutdown_auth::unix_timestamp(),
            )
            .unwrap();
        socket
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok")
            .await
            .unwrap();
    });

    let status = forward::verify_remote_client(&addr.ip().to_string(), addr.port(), &key).await;
    assert_eq!(status, forward::ClientVerification::Verified);
    server_task.await.unwrap();
}

#[tokio::test]
async fn verify_remote_client_distinguishes_key_mismatch() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server_task = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut buf = vec![0u8; 1024];
        let _ = socket.read(&mut buf).await.unwrap();
        socket
            .write_all(b"HTTP/1.1 401 Unauthorized\r\nContent-Length: 0\r\n\r\n")
            .await
            .unwrap();
    });

    let status =
        forward::verify_remote_client(&addr.ip().to_string(), addr.port(), &generate_key()).await;
    assert_eq!(status, forward::ClientVerification::KeyMismatch);
    server_task.await.unwrap();
}

#[tokio::test]
async fn turn_off_remote_machine_returns_error_for_rejected_request() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server_task = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut buf = vec![0u8; 1024];
        let _ = socket.read(&mut buf).await.unwrap();
        socket
            .write_all(b"HTTP/1.1 401 Unauthorized\r\nContent-Length: 0\r\n\r\n")
            .await
            .unwrap();
    });

    let result = forward::turn_off_remote_machine(
        &addr.ip().to_string(),
        addr.port(),
        Some(&generate_key()),
    )
    .await;

    assert!(result.is_err());
    server_task.await.unwrap();
}

/// Answers one request and returns what was received.
async fn answer_once(status: &str, body: &str) -> (u16, tokio::task::JoinHandle<String>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let response = format!(
        "HTTP/1.1 {status}\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    );
    let server = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut buf = vec![0u8; 2048];
        let n = socket.read(&mut buf).await.unwrap();
        socket.write_all(response.as_bytes()).await.unwrap();
        String::from_utf8_lossy(&buf[..n]).into_owned()
    });
    (port, server)
}

const REFUSAL: &str =
    r#"{"state":"busy","reasons":["process qbittorrent"],"retry_after_secs":600}"#;

#[tokio::test]
async fn request_turn_off_returns_the_refusal_of_a_busy_client() {
    let (port, server) = answer_once("409 Conflict", REFUSAL).await;
    let outcome = forward::request_turn_off("127.0.0.1", port, None, false)
        .await
        .unwrap();
    let forward::TurnOffOutcome::Refused(refusal) = outcome else {
        panic!("expected a refusal, got {outcome:?}");
    };
    assert_eq!(refusal.reasons, ["process qbittorrent"]);
    assert_eq!(refusal.retry_after_secs, 600);
    assert!(server
        .await
        .unwrap()
        .starts_with("POST /machines/turn-off HTTP/1.1"));
}

#[tokio::test]
async fn request_turn_off_signs_the_force_path() {
    let (port, server) = answer_once("200 OK", "ok").await;
    let key = generate_key();
    let outcome = forward::request_turn_off("127.0.0.1", port, Some(&key), true)
        .await
        .unwrap();
    assert_eq!(outcome, forward::TurnOffOutcome::Accepted);

    let request = server.await.unwrap();
    assert!(request.starts_with("POST /machines/turn-off/force HTTP/1.1"));
    let header = |name: &str| {
        request
            .lines()
            .find_map(|line| line.split_once(": ").filter(|(found, _)| *found == name))
            .map(|(_, value)| value.to_owned())
            .unwrap()
    };
    ReplayGuard::default()
        .verify(
            &key,
            "POST",
            "/machines/turn-off/force",
            &SignedRequestHeaders {
                timestamp: header(TIMESTAMP_HEADER),
                nonce: header(NONCE_HEADER),
                signature: header(SIGNATURE_HEADER),
            },
            wakezilla::shutdown_auth::unix_timestamp(),
        )
        .unwrap();
}

#[tokio::test]
async fn request_turn_off_fails_when_the_answer_is_not_a_decision() {
    for (status, body) in [
        ("409 Conflict", "not a refusal"),
        ("401 Unauthorized", ""),
        ("302 Found", ""),
        ("500 Internal Server Error", ""),
    ] {
        let (port, server) = answer_once(status, body).await;
        let result = forward::request_turn_off("127.0.0.1", port, None, false).await;
        assert!(result.is_err(), "{status} was accepted");
        server.await.unwrap();
    }
}

#[tokio::test]
async fn turn_off_remote_machine_fails_on_a_refusal() {
    let (port, server) = answer_once("409 Conflict", REFUSAL).await;
    let error = forward::turn_off_remote_machine("127.0.0.1", port, None)
        .await
        .unwrap_err();
    assert!(error.to_string().contains("process qbittorrent"), "{error}");
    server.await.unwrap();
}

/// Connects through a forward to `target` and reports whether the target was reached.
async fn forward_reaches(target_ip: &str, client_port_is_target: bool) -> bool {
    let target = TcpListener::bind("0.0.0.0:0").await.unwrap();
    let target_port = target.local_addr().unwrap().port();
    let mut config = wakezilla::config::Config::default();
    if client_port_is_target {
        config.server.client_port = target_port;
    }
    let machine = serde_json::from_value(serde_json::json!({
        "mac": "02:00:00:00:00:01", "ip": target_ip, "name": "local", "description": null,
        "turn_off_port": null, "can_be_turned_off": false, "port_forwards": []
    }))
    .unwrap();
    let forwarder = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = forwarder.local_addr().unwrap();
    let (_stop, stopped) = tokio::sync::watch::channel(true);
    let limiter = forward::TurnOffLimiter::new();
    let remote = std::net::SocketAddr::new(target_ip.parse().unwrap(), target_port);
    let access_log = Arc::new(tokio::sync::RwLock::new(
        wakezilla::access_log::AccessLog::new(10),
    ));
    tokio::spawn(async move {
        limiter
            .proxy_listener(
                forwarder,
                remote,
                machine,
                stopped,
                Arc::new(config),
                access_log,
            )
            .await
    });
    let _connection = tokio::net::TcpStream::connect(address).await.unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(1), target.accept())
        .await
        .is_ok()
}

#[tokio::test]
async fn forwarder_refuses_connections_to_the_local_client() {
    for ip in ["127.0.0.1", "127.8.8.8", "0.0.0.0"] {
        assert!(!forward_reaches(ip, true).await, "{ip} reached the client");
    }
    assert!(forward_reaches("127.0.0.1", false).await);
}

#[tokio::test]
async fn a_refusal_larger_than_64_kib_is_an_error() {
    let refusal = |size: usize| {
        let empty = r#"{"state":"busy","reasons":[""],"retry_after_secs":1}"#;
        empty.replace("\"\"", &format!("{:?}", "x".repeat(size - empty.len())))
    };
    for (size, readable) in [(64 * 1024, true), (64 * 1024 + 1, false)] {
        let (port, _server) = answer_once("409 Conflict", &refusal(size)).await;
        let result = forward::request_turn_off("127.0.0.1", port, None, false).await;
        assert_eq!(result.is_ok(), readable, "{size} bytes");
    }
}
