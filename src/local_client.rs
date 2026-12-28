//! HTTP access to the client service on this machine, over loopback.

use anyhow::{anyhow, Context, Result};
use reqwest::{redirect::Policy, RequestBuilder, Response, StatusCode};
use std::time::Duration;
use wakezilla_common::{HoldCreated, KeepAwakeError, KeepAwakeView, NewHold};

/// The settings page, for a browser on this machine.
pub fn settings_url(port: u16) -> String {
    format!("http://localhost:{port}/local")
}

/// The service knows the route but not the thing asked for.
#[derive(Debug)]
pub struct NotFound(String);

impl std::fmt::Display for NotFound {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for NotFound {}

pub struct LocalClient {
    port: u16,
}

impl LocalClient {
    pub fn new(port: u16) -> Self {
        Self { port }
    }

    pub async fn view(&self) -> Result<KeepAwakeView> {
        self.json(|http, base| http.get(format!("{base}/keep-awake")))
            .await
    }

    pub async fn hold(&self, hold: &NewHold) -> Result<u64> {
        let created: HoldCreated = self
            .json(|http, base| http.post(format!("{base}/holds")).json(hold))
            .await?;
        Ok(created.id)
    }

    pub async fn release(&self, id: u64) -> Result<()> {
        self.send(|http, base| http.delete(format!("{base}/holds/{id}")))
            .await?;
        Ok(())
    }

    async fn json<T: serde::de::DeserializeOwned>(
        &self,
        request: impl FnOnce(&reqwest::Client, &str) -> RequestBuilder,
    ) -> Result<T> {
        self.send(request)
            .await?
            .json()
            .await
            .context("The Wakezilla client service sent an answer that is not valid")
    }

    async fn send(
        &self,
        request: impl FnOnce(&reqwest::Client, &str) -> RequestBuilder,
    ) -> Result<Response> {
        // The service is on this machine, so a system proxy must not see the call.
        let http = reqwest::Client::builder()
            .no_proxy()
            .redirect(Policy::none())
            .timeout(Duration::from_secs(3))
            .build()?;
        let port = self.port;
        let response = request(&http, &format!("http://127.0.0.1:{port}"))
            .send()
            .await
            .with_context(|| {
                format!("Could not reach the Wakezilla client service on port {port}")
            })?;
        let status = response.status();
        if status.is_success() {
            return Ok(response);
        }
        let body = response.text().await.unwrap_or_default();
        if status == StatusCode::NOT_FOUND && body.is_empty() {
            return Err(anyhow!(
                "The Wakezilla client service on port {port} has no keep-awake. Update it."
            ));
        }
        Err(match serde_json::from_str::<KeepAwakeError>(&body) {
            Ok(error) if status == StatusCode::NOT_FOUND => NotFound(error.message).into(),
            Ok(error) => anyhow!(error.message),
            Err(_) => anyhow!("The Wakezilla client service answered {status}"),
        })
    }
}

/// A loopback stand-in for the client service.
#[cfg(test)]
pub(crate) mod fake {
    use axum::{
        extract::{Path, State},
        http::StatusCode,
        routing::{delete, get, post},
        Json, Router,
    };
    use std::sync::{Arc, Mutex};
    use wakezilla_common::{Hold, HoldCreated, KeepAwakeView, NewHold};

    #[derive(Clone, Default)]
    pub(crate) struct Fake {
        pub holds: Arc<Mutex<Vec<Hold>>>,
        pub added: Arc<Mutex<Vec<NewHold>>>,
        /// Releases that fail with this status.
        pub refused: Arc<Mutex<std::collections::HashMap<u64, StatusCode>>>,
    }

    pub(crate) async fn serve(router: Router) -> u16 {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move { axum::serve(listener, router).await });
        port
    }

    pub(crate) async fn start(fake: Fake) -> u16 {
        let router = Router::new()
            .route(
                "/keep-awake",
                get(|State(fake): State<Fake>| async move {
                    Json(KeepAwakeView {
                        hostname: "box".into(),
                        holds: fake.holds.lock().unwrap().clone(),
                        ..Default::default()
                    })
                }),
            )
            .route(
                "/holds",
                post(
                    |State(fake): State<Fake>, Json(hold): Json<NewHold>| async move {
                        fake.added.lock().unwrap().push(hold);
                        (StatusCode::CREATED, Json(HoldCreated { id: 7 }))
                    },
                ),
            )
            .route(
                "/holds/:id",
                delete(|State(fake): State<Fake>, Path(id): Path<u64>| async move {
                    if let Some(status) = fake.refused.lock().unwrap().get(&id) {
                        return (*status, r#"{"message":"No such hold"}"#.to_string());
                    }
                    let mut holds = fake.holds.lock().unwrap();
                    let before = holds.len();
                    holds.retain(|hold| hold.id != id);
                    if holds.len() < before {
                        (StatusCode::NO_CONTENT, String::new())
                    } else {
                        (
                            StatusCode::NOT_FOUND,
                            r#"{"message":"No such hold"}"#.to_string(),
                        )
                    }
                }),
            )
            .with_state(fake);
        serve(router).await
    }
}

#[cfg(test)]
mod tests {
    use super::{fake, settings_url, LocalClient};
    use axum::{http::StatusCode, routing::get, routing::post, Router};
    use wakezilla_common::{Hold, HoldSource, NewHold};

    #[tokio::test]
    async fn reads_the_view_adds_and_releases_holds() {
        let fake = fake::Fake::default();
        fake.holds.lock().unwrap().push(Hold {
            id: 3,
            reason: "rsync".into(),
            source: HoldSource::Cli,
            pid: Some(10),
            remaining_secs: None,
        });
        let client = LocalClient::new(fake::start(fake.clone()).await);
        let hold = NewHold {
            reason: "x".into(),
            ttl_secs: Some(60),
            ..Default::default()
        };

        assert_eq!(client.view().await.unwrap().hostname, "box");
        assert_eq!(client.hold(&hold).await.unwrap(), 7);
        assert_eq!(*fake.added.lock().unwrap(), [hold]);
        client.release(3).await.unwrap();
        assert!(fake.holds.lock().unwrap().is_empty());
        let error = client.release(3).await.unwrap_err();
        assert_eq!(error.to_string(), "No such hold");
    }

    #[tokio::test]
    async fn explains_an_old_client_and_a_refusal() {
        let old = LocalClient::new(fake::serve(Router::new()).await);
        let error = old.view().await.unwrap_err().to_string();
        assert!(error.contains("Update it"), "{error}");

        let router = Router::new().route(
            "/holds",
            post(|| async {
                (
                    StatusCode::CONFLICT,
                    r#"{"message":"The machine is shutting down","code":"shutting_down"}"#,
                )
            }),
        );
        let client = LocalClient::new(fake::serve(router).await);
        let error = client.hold(&NewHold::default()).await.unwrap_err();
        assert_eq!(error.to_string(), "The machine is shutting down");
    }

    #[tokio::test]
    async fn redirects_are_not_followed() {
        let router = Router::new()
            .route(
                "/keep-awake",
                get(|| async { axum::response::Redirect::temporary("/elsewhere") }),
            )
            .route("/elsewhere", get(|| async { "{}" }));
        let client = LocalClient::new(fake::serve(router).await);

        assert!(client.view().await.is_err());
    }

    #[test]
    fn settings_open_the_local_page() {
        assert_eq!(settings_url(4001), "http://localhost:4001/local");
    }
}
