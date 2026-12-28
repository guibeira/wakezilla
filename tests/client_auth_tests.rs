use axum::body::Body;
use axum::http::{Request, StatusCode};
use axum::Router;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use tower::ServiceExt;
use wakezilla::client_server::{self, ClientOptions};
use wakezilla::shutdown_auth::{
    generate_key, sign_request, NONCE_HEADER, SIGNATURE_HEADER, TIMESTAMP_HEADER,
};

/// A client that cannot turn this computer off, and the number of times it tried.
fn client(key: String) -> (Router, Arc<AtomicUsize>) {
    let power_calls = Arc::new(AtomicUsize::new(0));
    let calls = power_calls.clone();
    let dir = tempfile::tempdir().unwrap();
    let app = client_server::build_router_with(ClientOptions {
        shutdown_key: Some(key),
        rules_path: dir.path().join("keep-awake.toml"),
        power: Arc::new(move |_| {
            calls.fetch_add(1, Ordering::Relaxed);
        }),
    });
    (app, power_calls)
}

#[tokio::test]
async fn secure_health_rejects_unsigned_request_when_key_is_configured() {
    let (app, _) = client(generate_key());
    let response = app
        .oneshot(
            Request::builder()
                .uri("/health/secure")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn secure_health_accepts_request_signed_with_configured_key() {
    let key = generate_key();
    let signed = sign_request(&key, "GET", "/health/secure").unwrap();
    let (app, _) = client(key);
    let response = app
        .oneshot(
            Request::builder()
                .uri("/health/secure")
                .header(TIMESTAMP_HEADER, signed.timestamp)
                .header(NONCE_HEADER, signed.nonce)
                .header(SIGNATURE_HEADER, signed.signature)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);
}

#[tokio::test]
async fn configured_client_rejects_unsigned_shutdown() {
    let (app, power_calls) = client(generate_key());
    let response = app
        .oneshot(
            Request::post("/machines/turn-off")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(power_calls.load(Ordering::Relaxed), 0);
}

#[tokio::test]
async fn public_health_remains_available_with_key_configured() {
    let (app, _) = client(generate_key());
    let response = app
        .oneshot(Request::get("/health").body(Body::empty()).unwrap())
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);
}
