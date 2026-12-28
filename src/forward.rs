use crate::access_log::{now_millis, AccessLog};
use crate::{config::Config, web::Machine, wol};
use anyhow::{Context, Result};
use reqwest::StatusCode;
use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::copy_bidirectional;
use tokio::net::TcpListener;
use tokio::sync::watch;
use tokio::sync::RwLock;
use tokio::time::Instant;
use tracing::{debug, error, info, warn};
use wakezilla_common::TurnOffRefusal;

use crate::shutdown_auth::{
    sign_request, SignedRequestHeaders, NONCE_HEADER, SIGNATURE_HEADER, TIMESTAMP_HEADER,
};

const REFUSAL_LIMIT: usize = 64 * 1024;
const RETRY_AFTER_FAILURE: Duration = Duration::from_secs(60);
const MAX_FAILURES_IN_A_ROW: u32 = 10;

pub(crate) struct ProxyRuntime {
    pub config: Arc<Config>,
    pub access_log: Arc<RwLock<AccessLog>>,
    pub machines: Option<Arc<RwLock<Vec<Machine>>>>,
}

pub(crate) fn is_this_computer(ip: IpAddr) -> bool {
    let ip = ip.to_canonical();
    ip.is_loopback() || ip.is_unspecified()
}

pub(crate) const LOCAL_CLIENT_TARGET: &str =
    "This target port belongs to the Wakezilla client on this computer";

/// The local client trusts connections from its own computer. A forward to it would
/// give that trust to the whole network.
pub(crate) fn is_local_client(target: SocketAddr, config: &Config) -> bool {
    target.port() == config.server.client_port && is_this_computer(target.ip())
}

/// HTTP client for requests to the Wakezilla client on a machine.
pub(crate) fn machine_http_client() -> reqwest::Result<reqwest::Client> {
    reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(5))
        .build()
}

pub(crate) fn add_signature(
    request: reqwest::RequestBuilder,
    signed: SignedRequestHeaders,
) -> reqwest::RequestBuilder {
    request
        .header(TIMESTAMP_HEADER, signed.timestamp)
        .header(NONCE_HEADER, signed.nonce)
        .header(SIGNATURE_HEADER, signed.signature)
}

/// Read the body of an answer. A client must not fill the memory of the proxy.
pub(crate) async fn read_body(mut answer: reqwest::Response, limit: usize) -> Result<Vec<u8>> {
    let mut body = Vec::new();
    while let Some(chunk) = answer.chunk().await? {
        anyhow::ensure!(
            body.len() + chunk.len() <= limit,
            "the answer is larger than {limit} bytes"
        );
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClientVerification {
    Verified,
    KeyMismatch,
    /// The client is older than the secure health check.
    Outdated,
    Unreachable,
}

pub async fn verify_remote_client(
    remote_ip: &str,
    client_port: u16,
    shutdown_auth_key: &str,
) -> ClientVerification {
    let client = match machine_http_client() {
        Ok(client) => client,
        Err(_) => return ClientVerification::Unreachable,
    };
    let signed = match sign_request(shutdown_auth_key, "GET", "/health/secure") {
        Ok(signed) => signed,
        Err(_) => return ClientVerification::KeyMismatch,
    };
    let url = format!("http://{remote_ip}:{client_port}/health/secure");
    match add_signature(client.get(url), signed).send().await {
        Ok(response) if response.status().is_success() => ClientVerification::Verified,
        Ok(response)
            if matches!(
                response.status(),
                StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN
            ) =>
        {
            ClientVerification::KeyMismatch
        }
        Ok(response) if response.status() == StatusCode::NOT_FOUND => ClientVerification::Outdated,
        Ok(_) | Err(_) => ClientVerification::Unreachable,
    }
}

struct MachineConfig {
    ip: Ipv4Addr,
    window: Duration,
    turn_off_port: u16,
    shutdown_auth_key: Option<String>,
    last_request: Instant,
    /// `None` after a request, until its answer schedules another one.
    next_attempt: Option<Instant>,
    /// Failures in a row since the client refused. `None` outside a retry chain.
    failures: Option<u32>,
    /// Identifies the requests sent since the last access or edit.
    generation: u64,
}

impl MachineConfig {
    fn restart_window(&mut self) {
        self.next_attempt = Some(self.last_request + self.window);
        self.failures = None;
        self.generation = next_generation();
    }
}

/// Unique in the process, because an edit can replace the whole `MachineConfig`.
fn next_generation() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

/// An automatic turn-off request that must be sent now.
struct DueTurnOff {
    mac: String,
    ip: Ipv4Addr,
    port: u16,
    key: Option<String>,
    generation: u64,
}

#[derive(Clone)]
pub struct TurnOffLimiter {
    machines: Arc<Mutex<HashMap<String, MachineConfig>>>,
}

impl Default for TurnOffLimiter {
    fn default() -> Self {
        Self::new()
    }
}

impl TurnOffLimiter {
    pub fn new() -> Self {
        Self {
            machines: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    pub fn initialize_machine(&self, machine: &Machine, turn_off_port: u16) {
        if !machine.can_be_turned_off || machine.inactivity_period == 0 {
            self.remove_machine(&machine.mac);
            return;
        }
        let window_minutes = machine.inactivity_period;
        let window_secs = window_minutes.saturating_mul(60);
        let window = Duration::from_secs(window_secs as u64);
        let last_request = Instant::now();
        let config = MachineConfig {
            ip: machine.ip,
            window,
            turn_off_port,
            shutdown_auth_key: machine.shutdown_auth_key.clone(),
            last_request,
            next_attempt: Some(last_request + window),
            failures: None,
            generation: next_generation(),
        };
        let mut machines = self.machines.lock().unwrap();
        machines.insert(machine.mac.clone(), config);
    }

    /// An edit starts a new inactivity window and ends a retry chain.
    pub fn update_machine(&self, machine: &Machine, turn_off_port: u16) {
        self.initialize_machine(machine, turn_off_port);
    }

    pub fn remove_machine(&self, mac: &str) {
        if let Ok(mut machines) = self.machines.lock() {
            machines.remove(mac);
        }
    }

    pub fn update_last_request(&self, mac: &str) {
        self.record_access(mac, Instant::now());
    }

    fn record_access(&self, mac: &str, now: Instant) {
        let mut machines = self.machines.lock().unwrap();
        if let Some(config) = machines.get_mut(mac) {
            config.last_request = now;
            config.restart_window();
            debug!(
                "Updated last_request for machine {} (IP: {})",
                mac, config.ip
            );
        }
    }

    /// Sign the next automatic requests with a new key.
    pub fn set_key(&self, mac: &str, key: Option<String>) {
        let mut machines = self.machines.lock().unwrap();
        if let Some(config) = machines.get_mut(mac) {
            config.shutdown_auth_key = key;
        }
    }

    /// Start a new window when the user wakes a machine that refused to turn off. An old retry
    /// could turn it off too early, but without any retry it could stay on for ever.
    pub fn restart_chain(&self, mac: &str) {
        let mut machines = self.machines.lock().unwrap();
        if let Some(config) = machines
            .get_mut(mac)
            .filter(|config| config.failures.is_some())
        {
            config.last_request = Instant::now();
            config.restart_window();
        }
    }

    /// Stop asking a machine that the user just turned off. Without this, an old retry could
    /// turn it off again. A window that still runs is not changed.
    pub fn cancel_retries(&self, mac: &str) {
        let mut machines = self.machines.lock().unwrap();
        // No next attempt means that the answer to a request can still arrive.
        if let Some(config) = machines
            .get_mut(mac)
            .filter(|config| config.failures.is_some() || config.next_attempt.is_none())
        {
            config.next_attempt = None;
            config.failures = None;
            config.generation = next_generation();
        }
    }

    fn take_due(&self, now: Instant) -> Vec<DueTurnOff> {
        let mut machines = self.machines.lock().unwrap();
        machines
            .iter_mut()
            .filter_map(|(mac, config)| {
                config.next_attempt.take_if(|at| now >= *at)?;
                Some(DueTurnOff {
                    mac: mac.clone(),
                    ip: config.ip,
                    port: config.turn_off_port,
                    key: config.shutdown_auth_key.clone(),
                    generation: config.generation,
                })
            })
            .collect()
    }

    /// Decide what follows the answer to an automatic request.
    fn settle(&self, request: &DueTurnOff, answer: Result<TurnOffOutcome>, now: Instant) {
        let DueTurnOff { mac, ip, port, .. } = request;
        let mut machines = self.machines.lock().unwrap();
        // An access or an edit made this answer obsolete.
        let Some(config) = machines
            .get_mut(mac)
            .filter(|config| config.generation == request.generation)
        else {
            return;
        };
        let retry = match answer {
            Ok(TurnOffOutcome::Accepted) => None,
            Ok(TurnOffOutcome::Refused(refusal)) => {
                let delay = Duration::from_secs(refusal.retry_after_secs.clamp(1, 3600));
                info!(
                    "Machine {mac} stays on ({}). Asking again in {delay:?}",
                    refusal.reasons.join(", ")
                );
                Some((delay, 0))
            }
            Err(error) => {
                error!(
                    "Failed to send turn-off signal for inactive machine {mac} on {ip}:{port}: {error}"
                );
                config
                    .failures
                    .map(|failures| failures + 1)
                    .filter(|failures| *failures < MAX_FAILURES_IN_A_ROW)
                    .map(|failures| (RETRY_AFTER_FAILURE, failures))
            }
        };
        config.next_attempt = retry.map(|(delay, _)| now + delay);
        config.failures = retry.map(|(_, failures)| failures);
    }

    pub fn start_inactivity_monitor(&self) -> tokio::task::AbortHandle {
        let limiter = self.clone();
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(Duration::from_secs(1));
            loop {
                interval.tick().await;
                for request in limiter.take_due(Instant::now()) {
                    debug!(
                        "Sending turn-off signal for inactive machine {} (IP: {})",
                        request.mac, request.ip
                    );
                    let limiter = limiter.clone();
                    tokio::spawn(async move {
                        let answer = request_turn_off(
                            &request.ip.to_string(),
                            request.port,
                            request.key.as_deref(),
                            false,
                        )
                        .await;
                        limiter.settle(&request, answer, Instant::now());
                    });
                }
            }
        })
        .abort_handle()
    }

    #[allow(dead_code)] // Retained for library callers; dashboard listeners use live mappings.
    pub async fn proxy_internal(
        &self,
        local_port: u16,
        remote_addr: SocketAddr,
        machine: Machine,
        rx: watch::Receiver<bool>,
        config: Arc<Config>,
        access_log: Arc<RwLock<AccessLog>>,
    ) -> Result<()> {
        let listen_addr = format!("0.0.0.0:{}", local_port);
        let listener = TcpListener::bind(&listen_addr)
            .await
            .with_context(|| format!("Failed to bind TCP listener on {}", listen_addr))?;
        self.proxy_listener(listener, remote_addr, machine, rx, config, access_log)
            .await
    }

    /// Serve a listener already reserved by a configuration transaction.
    #[allow(dead_code)] // Public compatibility wrapper for callers without live machine storage.
    pub async fn proxy_listener(
        &self,
        listener: TcpListener,
        remote_addr: SocketAddr,
        machine: Machine,
        rx: watch::Receiver<bool>,
        config: Arc<Config>,
        access_log: Arc<RwLock<AccessLog>>,
    ) -> Result<()> {
        self.run_listener(
            listener,
            remote_addr,
            machine,
            rx,
            ProxyRuntime {
                config,
                access_log,
                machines: None,
            },
        )
        .await
    }

    pub(crate) async fn run_listener(
        &self,
        listener: TcpListener,
        remote_addr: SocketAddr,
        machine: Machine,
        mut rx: watch::Receiver<bool>,
        runtime: ProxyRuntime,
    ) -> Result<()> {
        let ProxyRuntime {
            config,
            access_log,
            machines,
        } = runtime;
        let local_port = listener.local_addr()?.port();
        let listen_addr = listener.local_addr()?;
        info!(
            "TCP Forwarder listening on {}, proxying to {}, inactivity period: {}min",
            listen_addr, remote_addr, machine.inactivity_period
        );

        // Note: Monitor is started globally, not per proxy

        loop {
            tokio::select! {
                result = rx.changed() => {
                    if result.is_err() || !*rx.borrow() {
                        info!("Proxy for {} on port {} cancelled.", remote_addr, local_port);
                        return Ok(());
                    }
                }
                result = listener.accept() => {
                    let (mut inbound, client_addr) = result
                        .context("Failed to accept incoming connection")?;
                    // Read the current mapping per connection. Edits can reuse the bound
                    // socket, including when the target port or machine MAC changes.
                    let current = if let Some(machines) = &machines {
                        machines.read().await.iter().find_map(|m| {
                            m.port_forwards.iter().find(|p| p.local_port == local_port)
                                .map(|p| (m.clone(), SocketAddr::new(m.ip.into(), p.target_port)))
                        })
                    } else { Some((machine.clone(), remote_addr)) };
                    let Some((machine, remote_addr)) = current else { continue; };
                    if is_local_client(remote_addr, &config) {
                        warn!(
                            "Refused a connection from {} to the Wakezilla client on this computer",
                            client_addr
                        );
                        continue;
                    }
                    let service_key = crate::access_log::service_key(&machine.mac, local_port);
                    info!(
                        "Accepted connection from {} to forward to {}",
                        client_addr, remote_addr
                    );

                    access_log
                        .write()
                        .await
                        .record_from(&service_key, now_millis(), client_addr.ip());

                    let remote_addr_clone = remote_addr;
                    let mac_str_clone = machine.mac.clone();
                    let rate_limiter = self.clone();
                    let machine_mac_clone = machine.mac.clone();
                    let config_clone = Arc::clone(&config);

                    tokio::spawn(async move {
                        // Update last_request whenever we receive a connection
                        rate_limiter.update_last_request(&machine_mac_clone);

                        let connect_timeout = Duration::from_millis(1000);
                        if !wol::tcp_check(remote_addr_clone, connect_timeout).await {
                            info!(
                                "Host {} seems to be down. Sending WOL packet to MAC {}.",
                                remote_addr_clone, mac_str_clone
                            );

                            let mac = match wol::parse_mac(&mac_str_clone) {
                                Ok(m) => m,
                                Err(e) => {
                                    error!("Invalid MAC for WOL on proxy: {}: {}", mac_str_clone, e);
                                    return;
                                }
                            };

                            let wol_port = config_clone.wol.default_port;
                            let wol_count = config_clone.wol.default_packet_count;
                            let wol_broadcast = config_clone.get_default_broadcast_addr();
                            if let Err(e) = crate::wol::send_packets(
                                &mac,
                                wol_broadcast,
                                wol_port,
                                wol_count,
                                &config_clone,
                            )
                            .await
                            {
                                error!("Failed to send WOL packet for {}: {}", mac_str_clone, e);
                                return;
                            }

                            info!(
                                "WOL packet sent. Waiting up to 60s for {} to become reachable...",
                                remote_addr_clone
                            );

                            let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
                            let mut host_up = false;
                            while tokio::time::Instant::now() < deadline {
                                if wol::tcp_check(remote_addr_clone, connect_timeout).await {
                                    info!("Host {} is now up.", remote_addr_clone);
                                    host_up = true;
                                    break;
                                }
                                tokio::time::sleep(Duration::from_secs(2)).await;
                            }

                            if !host_up {
                                warn!(
                                    "Timeout waiting for host {} to come up. Dropping connection from {}.",
                                    remote_addr_clone, client_addr
                                );
                                return;
                            }
                        }

                        let mut outbound = match tokio::time::timeout(
                            Duration::from_secs(30),
                            tokio::net::TcpStream::connect(remote_addr_clone),
                        )
                        .await
                        {
                            Ok(Ok(stream)) => {
                                debug!("Successfully connected to {}", remote_addr_clone);
                                stream
                            }
                            Ok(Err(e)) => {
                                error!(
                                    "Failed to connect to remote {}: {}",
                                    remote_addr_clone, e
                                );
                                return;
                            }
                            Err(_) => {
                                error!("Timeout connecting to remote {}", remote_addr_clone);
                                return;
                            }
                        };

                        match copy_bidirectional(&mut inbound, &mut outbound).await {
                            Ok(_) => {
                                drop(outbound);
                                debug!(
                                    "Completed data transfer for {} (connection closed)",
                                    remote_addr_clone
                                );
                            }
                            Err(e) => {
                                drop(outbound);
                                warn!(
                                    "Error forwarding data between {} and {}: {}",
                                    client_addr, remote_addr_clone, e
                                );
                            }
                        }

                    });
                }
            }
        }
    }

    #[allow(dead_code)] // Public compatibility wrapper, also exercised by integration tests.
    pub async fn proxy(
        local_port: u16,
        remote_addr: SocketAddr,
        machine: Machine,
        rx: watch::Receiver<bool>,
        limiter: Arc<TurnOffLimiter>,
        config: Arc<Config>,
        access_log: Arc<RwLock<AccessLog>>,
    ) -> Result<()> {
        limiter
            .proxy_internal(local_port, remote_addr, machine, rx, config, access_log)
            .await
    }
}

/// Answer of a client to a turn-off request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TurnOffOutcome {
    Accepted,
    /// The machine works and stays on.
    Refused(TurnOffRefusal),
}

/// Ask a client to turn its machine off. `force` ignores the work of the machine.
pub async fn request_turn_off(
    ip: &str,
    port: u16,
    key: Option<&str>,
    force: bool,
) -> Result<TurnOffOutcome> {
    let path = if force {
        "/machines/turn-off/force"
    } else {
        "/machines/turn-off"
    };
    let url = format!("http://{ip}:{port}{path}");
    info!("Sending turn-off signal to {}", url);
    let mut request = machine_http_client()?.post(&url);
    if let Some(key) = key {
        let signed = sign_request(key, "POST", path).context("failed to sign turn-off request")?;
        request = add_signature(request, signed);
    }
    let response = request.send().await?;
    let status = response.status();
    if status == StatusCode::CONFLICT {
        let body = read_body(response, REFUSAL_LIMIT).await?;
        let refusal =
            serde_json::from_slice(&body).context("the client refused without a valid reason")?;
        return Ok(TurnOffOutcome::Refused(refusal));
    }
    anyhow::ensure!(status.is_success(), "the client answered {status}");
    info!("Successfully sent turn-off signal to {}:{}", ip, port);
    Ok(TurnOffOutcome::Accepted)
}

/// Like `request_turn_off`, for callers that treat a refusal as a failure.
pub async fn turn_off_remote_machine(
    remote_ip: &str,
    turn_off_port: u16,
    shutdown_auth_key: Option<&str>,
) -> Result<()> {
    match request_turn_off(remote_ip, turn_off_port, shutdown_auth_key, false).await? {
        TurnOffOutcome::Accepted => Ok(()),
        TurnOffOutcome::Refused(refusal) => {
            anyhow::bail!("the machine stays on: {}", refusal.reasons.join(", "))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;
    use std::io::ErrorKind;
    use std::sync::Arc;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;
    use tokio::sync::Mutex;
    use tower::ServiceExt;
    use wakezilla_common::AwakeState;

    const MONITORED_MAC: &str = "02:00:00:00:00:01";

    fn monitored_machine(minutes: u32) -> Machine {
        serde_json::from_value(serde_json::json!({
            "mac": MONITORED_MAC, "ip": "127.0.0.1", "name": "test",
            "description": null, "turn_off_port": 9, "can_be_turned_off": true,
            "inactivity_period": minutes, "port_forwards": []
        }))
        .expect("valid test machine")
    }

    #[test]
    fn zero_inactivity_does_not_schedule_shutdown() {
        let limiter = TurnOffLimiter::new();
        limiter.initialize_machine(&monitored_machine(0), 3001);
        assert!(limiter.machines.lock().unwrap().is_empty());
    }

    #[test]
    fn setting_zero_cancels_an_existing_shutdown_timer() {
        let limiter = TurnOffLimiter::new();
        limiter.initialize_machine(&monitored_machine(30), 3001);
        assert_eq!(limiter.machines.lock().unwrap().len(), 1);
        limiter.update_machine(&monitored_machine(0), 3001);
        assert!(limiter.machines.lock().unwrap().is_empty());
    }

    #[test]
    fn disabled_machine_with_shared_ip_does_not_cancel_another_timer() {
        let limiter = TurnOffLimiter::new();
        let monitored = monitored_machine(30);
        let mut disabled = monitored_machine(0);
        disabled.mac = "02:00:00:00:00:02".to_string();

        limiter.initialize_machine(&monitored, 3001);
        limiter.initialize_machine(&disabled, 3001);

        let machines = limiter.machines.lock().unwrap();
        assert_eq!(machines.len(), 1);
        assert!(machines.contains_key(&monitored.mac));
    }

    /// Runs the monitor on a simulated clock against scripted client answers.
    struct Simulation {
        limiter: TurnOffLimiter,
        start: Instant,
        elapsed: u64,
        answers: VecDeque<Result<TurnOffOutcome>>,
        asked_at: Vec<u64>,
    }

    impl Simulation {
        /// The machine has an inactivity window of one minute.
        fn new(answers: impl IntoIterator<Item = Result<TurnOffOutcome>>) -> Self {
            let limiter = TurnOffLimiter::new();
            limiter.initialize_machine(&monitored_machine(1), 9);
            Self {
                limiter,
                start: Instant::now(),
                elapsed: 0,
                answers: answers.into_iter().collect(),
                asked_at: Vec::new(),
            }
        }

        /// The real clock and the simulated clock agree at `seconds`.
        fn started_ago(
            seconds: u64,
            answers: impl IntoIterator<Item = Result<TurnOffOutcome>>,
        ) -> Self {
            let mut simulation = Self::new(answers);
            simulation.start -= Duration::from_secs(seconds);
            simulation
                .limiter
                .record_access(MONITORED_MAC, simulation.start);
            simulation
        }

        /// Send a request without a body to the dashboard API of this limiter.
        async fn post(&self, machine: Machine, action: &str) -> Machine {
            let directory = tempfile::tempdir().unwrap();
            let mut config = Config::default();
            config.wol.default_broadcast_ip = "127.0.0.1".into();
            config.storage.machines_db_path = directory
                .path()
                .join("machines.json")
                .to_string_lossy()
                .into_owned();
            let state = crate::web::AppState {
                machines: Arc::new(RwLock::new(vec![machine])),
                proxies: Default::default(),
                service_scans: Default::default(),
                config: Arc::new(config),
                turn_off_limiter: Arc::new(self.limiter.clone()),
                monitor_handle: Default::default(),
                access_log: Arc::new(RwLock::new(AccessLog::new(10))),
            };
            let request =
                axum::http::Request::post(format!("/api/machines/{MONITORED_MAC}/{action}"))
                    .body(axum::body::Body::empty())
                    .unwrap();
            let response = crate::proxy_server::api_routes(state.clone())
                .oneshot(request)
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::OK);
            let machines = state.machines.read().await;
            machines[0].clone()
        }

        fn now(&self) -> Instant {
            self.start + Duration::from_secs(self.elapsed)
        }

        fn run_until(&mut self, second: u64) {
            while self.elapsed < second {
                self.elapsed += 1;
                for request in self.limiter.take_due(self.now()) {
                    self.asked_at.push(self.elapsed);
                    let answer = self.answers.pop_front().expect("one request too many");
                    self.limiter.settle(&request, answer, self.now());
                }
            }
        }

        fn access(&self) {
            self.limiter.record_access(MONITORED_MAC, self.now());
        }
    }

    fn refused(retry_after_secs: u64) -> Result<TurnOffOutcome> {
        Ok(TurnOffOutcome::Refused(TurnOffRefusal {
            state: AwakeState::Busy,
            reasons: vec!["process rsync".into()],
            retry_after_secs,
        }))
    }

    fn accepted() -> Result<TurnOffOutcome> {
        Ok(TurnOffOutcome::Accepted)
    }

    fn unreachable() -> Result<TurnOffOutcome> {
        Err(anyhow::anyhow!("connection refused"))
    }

    #[test]
    fn refusal_is_retried_and_ends_in_shutdown() {
        let mut simulation = Simulation::new([refused(600), refused(240), accepted()]);
        simulation.run_until(10_000);
        assert_eq!(simulation.asked_at, [60, 660, 900]);
    }

    #[test]
    fn access_restarts_the_window() {
        let mut simulation = Simulation::new([refused(600), accepted()]);
        simulation.run_until(100);
        simulation.access();
        simulation.run_until(10_000);
        assert_eq!(simulation.asked_at, [60, 160]);
    }

    #[test]
    fn editing_the_machine_starts_a_new_window() {
        for first in [refused(600), accepted()] {
            let mut simulation = Simulation::started_ago(200, [first, accepted()]);
            simulation.run_until(200);
            simulation.limiter.update_machine(&monitored_machine(1), 9);
            simulation.run_until(5_000);
            let asked_at = simulation.asked_at;
            assert!(matches!(asked_at[..], [60, 260..=270]), "{asked_at:?}");
        }
    }

    #[tokio::test]
    async fn a_connection_through_a_forward_starts_a_new_window() {
        let mut simulation = Simulation::started_ago(200, [refused(600), accepted()]);
        simulation.run_until(200);

        let target = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let forwarder = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = forwarder.local_addr().unwrap();
        let remote = target.local_addr().unwrap();
        let limiter = simulation.limiter.clone();
        let (_stop, stopped) = watch::channel(true);
        tokio::spawn(async move {
            let access_log = Arc::new(RwLock::new(AccessLog::new(10)));
            let config = Arc::new(Config::default());
            limiter
                .proxy_listener(
                    forwarder,
                    remote,
                    monitored_machine(1),
                    stopped,
                    config,
                    access_log,
                )
                .await
        });
        let _connection = tokio::net::TcpStream::connect(address).await.unwrap();
        target.accept().await.unwrap();

        simulation.run_until(5_000);
        let asked_at = simulation.asked_at;
        assert!(matches!(asked_at[..], [60, 260..=270]), "{asked_at:?}");
    }

    #[tokio::test]
    async fn waking_the_machine_during_a_chain_starts_a_new_window() {
        let mut simulation = Simulation::started_ago(200, [refused(600), accepted()]);
        simulation.run_until(200);
        simulation.post(monitored_machine(1), "wake").await;
        simulation.run_until(5_000);
        let asked_at = simulation.asked_at;
        assert!(matches!(asked_at[..], [60, 260..=270]), "{asked_at:?}");
    }

    #[tokio::test]
    async fn waking_a_machine_after_its_shutdown_starts_no_window() {
        let mut simulation = Simulation::started_ago(200, [accepted()]);
        simulation.run_until(200);
        simulation.post(monitored_machine(1), "wake").await;
        simulation.run_until(5_000);
        assert_eq!(simulation.asked_at, [60]);
    }

    #[tokio::test]
    async fn a_wake_during_the_first_request_keeps_its_answer() {
        let mut simulation = Simulation::new([accepted()]);
        simulation.elapsed = 60;
        let first = simulation.limiter.take_due(simulation.now());
        simulation.post(monitored_machine(1), "wake").await;
        simulation
            .limiter
            .settle(&first[0], refused(600), simulation.now());
        simulation.run_until(5_000);
        assert_eq!(simulation.asked_at, [660]);
    }

    #[tokio::test]
    async fn a_manual_shutdown_through_the_api_ends_the_chain() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut machine = monitored_machine(1);
        machine.turn_off_port = Some(listener.local_addr().unwrap().port());
        let client = axum::Router::new().fallback(|| async { "ok" });
        tokio::spawn(async move { axum::serve(listener, client).await });

        let mut simulation = Simulation::new([refused(600)]);
        simulation.run_until(100);
        simulation.post(machine, "remote-turn-off").await;
        simulation.run_until(5_000);
        assert_eq!(simulation.asked_at, [60]);
    }

    #[test]
    fn late_answer_does_not_revive_a_cancelled_chain() {
        let mut simulation = Simulation::new([accepted()]);
        simulation.elapsed = 60;
        let old = simulation.limiter.take_due(simulation.now());
        simulation.access();
        simulation
            .limiter
            .settle(&old[0], refused(5), simulation.now());
        simulation.run_until(10_000);
        assert_eq!(simulation.asked_at, [120]);
    }

    #[test]
    fn late_answer_is_ignored_after_the_machine_is_replaced_or_removed() {
        let mut simulation = Simulation::new([accepted()]);
        simulation.elapsed = 60;
        let old = simulation.limiter.take_due(simulation.now());
        simulation.limiter.remove_machine(MONITORED_MAC);
        simulation
            .limiter
            .settle(&old[0], refused(5), simulation.now());
        simulation.run_until(1_000);
        assert!(simulation.asked_at.is_empty());

        simulation
            .limiter
            .initialize_machine(&monitored_machine(60), 9);
        simulation
            .limiter
            .settle(&old[0], refused(5), simulation.now());
        simulation.run_until(3_500);
        assert!(simulation.asked_at.is_empty());
    }

    #[test]
    fn one_network_failure_does_not_end_the_chain() {
        let mut simulation = Simulation::new([refused(10), unreachable(), refused(10), accepted()]);
        simulation.run_until(10_000);
        assert_eq!(simulation.asked_at, [60, 70, 130, 140]);
    }

    #[test]
    fn ten_failures_end_the_chain() {
        let mut answers = vec![refused(10)];
        answers.extend((0..10).map(|_| unreachable()));
        let mut simulation = Simulation::new(answers);
        simulation.run_until(10_000);
        assert_eq!(simulation.asked_at.len(), 11);
        assert_eq!(simulation.asked_at.last(), Some(&610));
    }

    #[test]
    fn an_answer_resets_the_failure_count() {
        let mut answers = vec![refused(10)];
        answers.extend((0..9).map(|_| unreachable()));
        answers.push(refused(10));
        answers.extend((0..9).map(|_| unreachable()));
        answers.push(accepted());
        let mut simulation = Simulation::new(answers);
        simulation.run_until(10_000);
        assert_eq!(simulation.asked_at.len(), 21);
    }

    #[test]
    fn first_failure_is_not_retried() {
        let mut simulation = Simulation::new([unreachable()]);
        simulation.run_until(10_000);
        assert_eq!(simulation.asked_at, [60]);
    }

    #[test]
    fn retry_after_is_clamped() {
        let mut simulation = Simulation::new([refused(0), refused(u64::MAX), accepted()]);
        simulation.run_until(10_000);
        assert_eq!(simulation.asked_at, [60, 61, 3_661]);
    }

    #[test]
    fn a_manual_shutdown_ends_the_chain_but_not_a_running_window() {
        let mut simulation = Simulation::new([refused(600), accepted()]);
        simulation.run_until(30);
        simulation.limiter.cancel_retries(MONITORED_MAC);
        simulation.run_until(100);
        assert_eq!(simulation.asked_at, [60]);
        simulation.limiter.cancel_retries(MONITORED_MAC);
        simulation.run_until(5_000);
        assert_eq!(simulation.asked_at, [60]);
    }

    #[tokio::test]
    async fn a_rotated_key_signs_the_next_automatic_request() {
        let mut machine = monitored_machine(1);
        machine.shutdown_auth_key = Some(crate::shutdown_auth::generate_key());
        let mut simulation = Simulation::new([]);
        simulation.limiter.initialize_machine(&machine, 9);
        let rotated = simulation
            .post(machine.clone(), "shutdown-setup/rotate")
            .await;
        assert_ne!(rotated.shutdown_auth_key, machine.shutdown_auth_key);

        simulation.elapsed = 61;
        let due = simulation.limiter.take_due(simulation.now());
        assert_eq!(due[0].key, rotated.shutdown_auth_key);
    }

    #[tokio::test]
    async fn a_verified_key_starts_a_new_window() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut machine = monitored_machine(1);
        machine.turn_off_port = Some(listener.local_addr().unwrap().port());
        machine.shutdown_auth_key = Some(crate::shutdown_auth::generate_key());
        let client = axum::Router::new().fallback(|| async { "ok" });
        tokio::spawn(async move { axum::serve(listener, client).await });

        let mut simulation = Simulation::started_ago(200, [unreachable(), accepted()]);
        simulation.run_until(200);
        simulation.post(machine, "shutdown-setup/verify").await;
        simulation.run_until(5_000);
        let asked_at = simulation.asked_at;
        assert!(matches!(asked_at[..], [60, 260..=270]), "{asked_at:?}");
    }

    #[test]
    fn a_manual_shutdown_cancels_the_first_request_in_flight() {
        let mut simulation = Simulation::new([]);
        simulation.elapsed = 60;
        let old = simulation.limiter.take_due(simulation.now());
        simulation.limiter.cancel_retries(MONITORED_MAC);
        simulation
            .limiter
            .settle(&old[0], refused(5), simulation.now());
        simulation.run_until(5_000);
    }

    #[tokio::test]
    async fn the_monitor_asks_a_real_client_again_after_a_refusal() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let requests = Arc::new(Mutex::new(Vec::new()));
        let seen = requests.clone();
        let client = tokio::spawn(async move {
            loop {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut buf = vec![0u8; 1024];
                let n = socket.read(&mut buf).await.unwrap();
                let mut seen = seen.lock().await;
                seen.push(
                    String::from_utf8_lossy(&buf[..n])
                        .lines()
                        .next()
                        .unwrap()
                        .to_owned(),
                );
                let (status, body) = if seen.len() == 1 {
                    (
                        "409 Conflict",
                        r#"{"state":"grace","reasons":[],"retry_after_secs":1}"#,
                    )
                } else {
                    ("200 OK", "ok")
                };
                let _ = socket
                    .write_all(
                        format!(
                            "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                            body.len()
                        )
                        .as_bytes(),
                    )
                    .await;
            }
        });

        let limiter = TurnOffLimiter::new();
        limiter.initialize_machine(&monitored_machine(1), port);
        limiter.record_access(MONITORED_MAC, Instant::now() - Duration::from_secs(61));
        let monitor = limiter.start_inactivity_monitor();
        tokio::time::sleep(Duration::from_secs(5)).await;
        monitor.abort();
        client.abort();

        assert_eq!(
            *requests.lock().await,
            ["POST /machines/turn-off HTTP/1.1"; 2]
        );
    }

    #[tokio::test]
    async fn turn_off_remote_machine_sends_expected_request() {
        let listener = match TcpListener::bind("127.0.0.1:0").await {
            Ok(listener) => listener,
            Err(err)
                if matches!(
                    err.kind(),
                    ErrorKind::PermissionDenied | ErrorKind::AddrNotAvailable
                ) =>
            {
                eprintln!(
                    "skipping test because binding TCP sockets is not permitted: {}",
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

        turn_off_remote_machine(&addr.ip().to_string(), addr.port(), None)
            .await
            .expect("turn_off_remote_machine should succeed");

        server_task.await.expect("server task panicked");

        let request = received.lock().await.clone().expect("no request captured");
        assert!(request.starts_with("POST /machines/turn-off"));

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
}
