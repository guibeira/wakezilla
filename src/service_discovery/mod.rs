//! Bounded, cancellable discovery of TCP services with optional HTTP metadata.

pub mod api;
pub mod icons;
mod identify;

use crate::{config::DiscoveryConfig, web::Machine};
use futures_util::{stream, StreamExt};
use reqwest::{header, Client, Url};
use std::{
    collections::HashMap,
    fmt,
    net::Ipv4Addr,
    path::PathBuf,
    sync::{Arc, Mutex, MutexGuard},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use tokio::{
    net::TcpStream,
    sync::{watch, Semaphore},
};
use wakezilla_common::{
    parse_service_ports, DiscoveredService, ServicePortMode, ServiceProtocol, ServiceScan,
    ServiceScanErrors, ServiceScanIssue, ServiceScanState, StartServiceScan,
};

#[derive(Debug)]
pub enum DiscoveryError {
    Invalid(String),
    NotFound,
    Expired,
    Busy(String),
    Internal(String),
}

impl fmt::Display for DiscoveryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Invalid(message) | Self::Busy(message) | Self::Internal(message) => {
                f.write_str(message)
            }
            Self::NotFound => f.write_str("Scan not found."),
            Self::Expired => f.write_str("The results for this scan expired. Start a new scan."),
        }
    }
}

impl std::error::Error for DiscoveryError {}

struct JobData {
    scan: ServiceScan,
    created: Instant,
    finished: Option<Instant>,
}

struct ScanJob {
    data: Mutex<JobData>,
    cancel: watch::Sender<bool>,
}

struct ProbeContext {
    client: Client,
    insecure: bool,
    icon_directory: PathBuf,
}

impl ScanJob {
    fn data(&self) -> Result<MutexGuard<'_, JobData>, DiscoveryError> {
        self.data
            .lock()
            .map_err(|_| DiscoveryError::Internal("Could not access the scan.".into()))
    }
}

/// Holds short-lived jobs and a shared connection budget across clients.
pub struct ServiceScanManager {
    config: DiscoveryConfig,
    jobs: Mutex<HashMap<String, Arc<ScanJob>>>,
    permits: Arc<Semaphore>,
}

impl Default for ServiceScanManager {
    fn default() -> Self {
        Self::new(DiscoveryConfig::default())
    }
}

impl ServiceScanManager {
    pub fn new(config: DiscoveryConfig) -> Self {
        let permits = Arc::new(Semaphore::new(config.global_concurrency.clamp(1, 256)));
        Self {
            config,
            jobs: Mutex::new(HashMap::new()),
            permits,
        }
    }

    fn jobs(&self) -> Result<MutexGuard<'_, HashMap<String, Arc<ScanJob>>>, DiscoveryError> {
        self.jobs
            .lock()
            .map_err(|_| DiscoveryError::Internal("Could not access the scans.".into()))
    }

    fn expired(&self, data: &JobData) -> bool {
        data.finished
            .is_some_and(|t| t.elapsed() >= Duration::from_secs(self.config.result_ttl_secs))
    }

    /// Remove completed jobs after their retention period.
    pub fn cleanup(&self) -> Result<(), DiscoveryError> {
        self.jobs()?
            .retain(|_, job| job.data().is_ok_and(|data| !self.expired(&data)));
        Ok(())
    }

    pub fn get(&self, id: &str) -> Result<ServiceScan, DiscoveryError> {
        let job = self
            .jobs()?
            .get(id)
            .cloned()
            .ok_or(DiscoveryError::NotFound)?;
        let data = job.data()?;
        if self.expired(&data) {
            return Err(DiscoveryError::Expired);
        }
        Ok(data.scan.clone())
    }

    pub fn latest(&self, mac: &str) -> Result<Option<ServiceScan>, DiscoveryError> {
        let jobs = self.jobs()?;
        let mut latest: Option<(Instant, ServiceScan)> = None;
        for job in jobs.values() {
            let data = job.data()?;
            if data.scan.machine_mac == mac
                && !self.expired(&data)
                && latest
                    .as_ref()
                    .is_none_or(|(created, _)| *created < data.created)
            {
                latest = Some((data.created, data.scan.clone()));
            }
        }
        Ok(latest.map(|(_, scan)| scan))
    }

    pub fn cancel(&self, id: &str) -> Result<ServiceScan, DiscoveryError> {
        let job = self
            .jobs()?
            .get(id)
            .cloned()
            .ok_or(DiscoveryError::NotFound)?;
        let mut data = job.data()?;
        if self.expired(&data) {
            return Err(DiscoveryError::Expired);
        }
        if data.scan.state.is_active() {
            data.scan.state = ServiceScanState::Cancelling;
            job.cancel.send_replace(true);
        }
        Ok(data.scan.clone())
    }

    pub fn cancel_for_machine(&self, mac: &str) -> Result<(), DiscoveryError> {
        for job in self.jobs()?.values() {
            let mut data = job.data()?;
            if data.scan.machine_mac == mac && data.scan.state.is_active() {
                data.scan.state = ServiceScanState::Cancelling;
                job.cancel.send_replace(true);
            }
        }
        Ok(())
    }

    pub fn start(
        self: &Arc<Self>,
        machine: &Machine,
        request: StartServiceScan,
        icon_directory: PathBuf,
    ) -> Result<ServiceScan, DiscoveryError> {
        self.validate_config()?;
        let ports = match request.mode {
            ServicePortMode::All => (1..=u16::MAX).collect(),
            ServicePortMode::Custom => {
                parse_service_ports(&request.ports).map_err(DiscoveryError::Invalid)?
            }
        };
        let client = Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_millis(self.config.connect_timeout_ms))
            .timeout(Duration::from_millis(self.config.request_timeout_ms))
            .pool_max_idle_per_host(0)
            .danger_accept_invalid_certs(request.allow_invalid_certificates)
            .user_agent(concat!(
                "Wakezilla-Service-Discovery/",
                env!("CARGO_PKG_VERSION")
            ))
            .build()
            .map_err(|_| DiscoveryError::Internal("Could not start the HTTP client.".into()))?;
        self.cleanup()?;
        let mut jobs = self.jobs()?;
        let mut active = 0;
        for job in jobs.values() {
            let data = job.data()?;
            if data.scan.state.is_active() {
                active += 1;
                if data.scan.machine_mac == machine.mac {
                    return Err(DiscoveryError::Busy(
                        "This machine already has a scan in progress.".into(),
                    ));
                }
            }
        }
        if active >= self.config.max_active_jobs {
            return Err(DiscoveryError::Busy(
                "The active scan limit was reached. Try again shortly.".into(),
            ));
        }
        if jobs.len() >= self.config.max_stored_jobs {
            // Never discard a live job; retain completed results until their documented expiry.
            return Err(DiscoveryError::Busy(
                "The stored scan limit was reached. Wait for results to expire.".into(),
            ));
        }
        let id = format!("{:032x}", rand::random::<u128>());
        let scan = ServiceScan {
            id: id.clone(),
            machine_mac: machine.mac.clone(),
            machine_ip: machine.ip.to_string(),
            state: ServiceScanState::Running,
            total_ports: ports.len() as u32,
            checked_ports: 0,
            results: vec![],
            errors: ServiceScanErrors::default(),
            issues: vec![],
            created_at_ms: now_ms(),
            finished_at_ms: None,
            message: None,
        };
        let (cancel, receiver) = watch::channel(false);
        let job = Arc::new(ScanJob {
            data: Mutex::new(JobData {
                scan: scan.clone(),
                created: Instant::now(),
                finished: None,
            }),
            cancel,
        });
        jobs.insert(id, job.clone());
        drop(jobs);
        let manager = self.clone();
        let machine = machine.clone();
        let context = ProbeContext {
            client,
            insecure: request.allow_invalid_certificates,
            icon_directory,
        };
        tokio::spawn(async move {
            manager.run(job, receiver, machine, ports, context).await;
        });
        Ok(scan)
    }

    fn validate_config(&self) -> Result<(), DiscoveryError> {
        let c = &self.config;
        if !(1..=256).contains(&c.concurrency)
            || !(1..=256).contains(&c.global_concurrency)
            || !(1..=64).contains(&c.max_active_jobs)
            || c.max_stored_jobs < c.max_active_jobs
            || c.max_stored_jobs > 256
            || !(1..=60_000).contains(&c.connect_timeout_ms)
            || !(1..=60_000).contains(&c.request_timeout_ms)
            || !(1..=1024 * 1024).contains(&c.max_body_bytes)
            || !(1..=65535).contains(&c.max_results)
            || !(1..=604_800).contains(&c.result_ttl_secs)
            || !(1..=86_400).contains(&c.max_duration_secs)
            || c.max_redirects > 10
        {
            return Err(DiscoveryError::Invalid(
                "Service discovery limits are invalid.".into(),
            ));
        }
        Ok(())
    }

    async fn run(
        &self,
        job: Arc<ScanJob>,
        mut cancel: watch::Receiver<bool>,
        machine: Machine,
        ports: Vec<u16>,
        context: ProbeContext,
    ) {
        let allowed = Arc::new(
            ports
                .iter()
                .copied()
                .collect::<std::collections::HashSet<_>>(),
        );
        let probes = stream::iter(ports)
            .map(|port| {
                let context = &context;
                let allowed = allowed.clone();
                async move {
                    let _permit = self
                        .permits
                        .acquire()
                        .await
                        .map_err(|_| ProbeError::Connection)?;
                    probe_port(context, machine.ip, port, &allowed, &self.config).await
                }
            })
            .buffer_unordered(self.config.concurrency);
        let mut probes = Box::pin(probes);
        let deadline = tokio::time::sleep(Duration::from_secs(self.config.max_duration_secs));
        tokio::pin!(deadline);
        let (state, message) = loop {
            tokio::select! {
                biased;
                _ = cancel.changed() => break (ServiceScanState::Cancelled, None),
                _ = &mut deadline => break (ServiceScanState::Failed, Some("The scan reached its time limit. Available results were kept.".into())),
                outcome = probes.next() => {
                    let Some(outcome) = outcome else { break (ServiceScanState::Completed, None) };
                    let Ok(mut data) = job.data() else { return };
                    if !data.scan.state.is_active() { return; }
                    // A cancellation observed between select and this lock wins over a late result.
                    if *cancel.borrow() { break (ServiceScanState::Cancelled, None); }
                    data.scan.checked_ports += 1;
                    match outcome {
                        Ok(mut service) => {
                            if service.http_probe_error.as_deref() == Some("tls") {
                                data.scan.errors.tls += 1;
                                if data.scan.issues.len() < 100 {
                                    data.scan.issues.push(ServiceScanIssue { target_port:service.target_port, kind:"tls".into(), message:"TCP is open, but HTTPS could not be verified. The service was kept as TCP.".into() });
                                }
                            }
                            if let Some(existing) = machine.port_forwards.iter().find(|p| p.target_port == service.target_port && (p.protocol == service.protocol || p.protocol == ServiceProtocol::Tcp || service.protocol == ServiceProtocol::Tcp)) {
                                service.already_configured = true;
                                service.local_port = Some(existing.local_port);
                            }
                            data.scan.results.push(service);
                            data.scan.results.sort_by_key(|s| s.target_port);
                            if data.scan.results.len() >= self.config.max_results && data.scan.checked_ports < data.scan.total_ports {
                                break (ServiceScanState::Failed, Some("The result limit was reached. Review the services found.".into()));
                            }
                        }
                        Err(ProbeError::Port { port, kind }) => {
                            match kind {
                                ProbeFailure::Connection => data.scan.errors.connection += 1,
                                ProbeFailure::Timeout => data.scan.errors.timeout += 1,
                                ProbeFailure::Tls => data.scan.errors.tls += 1,
                                ProbeFailure::Invalid => data.scan.errors.invalid_response += 1,
                            }
                            if !matches!(kind, ProbeFailure::Connection) && data.scan.issues.len() < 100 {
                                data.scan.issues.push(ServiceScanIssue { target_port: port, kind: kind.code().into(), message: kind.message().into() });
                            }
                        }
                        Err(ProbeError::Connection) => data.scan.errors.connection += 1,
                    }
                }
            }
        };
        // Dropping the stream cancels active I/O and releases all connection permits.
        drop(probes);
        if let Ok(mut data) = job.data() {
            let cancelled = data.scan.state == ServiceScanState::Cancelling;
            data.scan.state = if cancelled {
                ServiceScanState::Cancelled
            } else {
                state
            };
            data.scan.message = if cancelled { None } else { message };
            data.scan.finished_at_ms = Some(now_ms());
            data.finished = Some(Instant::now());
        }
    }
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis().min(i64::MAX as u128) as i64)
        .unwrap_or(0)
}

enum ProbeError {
    Connection,
    Port { port: u16, kind: ProbeFailure },
}

#[derive(Clone, Copy)]
enum ProbeFailure {
    Connection,
    Timeout,
    Tls,
    Invalid,
}

impl ProbeFailure {
    fn code(self) -> &'static str {
        match self {
            Self::Connection => "connection",
            Self::Timeout => "timeout",
            Self::Tls => "tls",
            Self::Invalid => "invalid_response",
        }
    }
    fn message(self) -> &'static str {
        match self {
            Self::Connection => "Could not connect.",
            Self::Timeout => "The request timed out.",
            Self::Tls => "Could not verify the certificate or negotiate HTTPS.",
            Self::Invalid => "The port did not return a valid HTTP response.",
        }
    }
}

async fn probe_port(
    context: &ProbeContext,
    ip: Ipv4Addr,
    port: u16,
    allowed: &std::collections::HashSet<u16>,
    config: &DiscoveryConfig,
) -> Result<DiscoveredService, ProbeError> {
    // A successful TCP handshake is enough to retain a service. HTTP metadata is optional.
    match tokio::time::timeout(
        Duration::from_millis(config.connect_timeout_ms),
        TcpStream::connect((ip, port)),
    )
    .await
    {
        Ok(Ok(socket)) => drop(socket),
        Ok(Err(_)) => {
            return Err(ProbeError::Port {
                port,
                kind: ProbeFailure::Connection,
            })
        }
        Err(_) => {
            return Err(ProbeError::Port {
                port,
                kind: ProbeFailure::Timeout,
            })
        }
    }
    let protocols = if matches!(port, 443 | 5001 | 8006 | 8443 | 9443) {
        [ServiceProtocol::Https, ServiceProtocol::Http]
    } else {
        [ServiceProtocol::Http, ServiceProtocol::Https]
    };
    let mut failure = ProbeFailure::Connection;
    for protocol in protocols {
        match probe_http(context, ip, port, protocol, allowed, config).await {
            Ok(service) => return Ok(service),
            Err(kind) => {
                if !matches!(failure, ProbeFailure::Tls)
                    && (!matches!(kind, ProbeFailure::Connection)
                        || matches!(failure, ProbeFailure::Connection))
                {
                    failure = kind;
                }
            }
        }
    }
    let mut identity = identify::identify(&[], None, false);
    identity.suggest_known_port(port);
    let mut evidence = vec![
        "TCP connection accepted".into(),
        "No valid HTTP or HTTPS response. Application metadata is unavailable.".into(),
    ];
    evidence.extend(identity.evidence);
    Ok(DiscoveredService {
        id: format!("tcp:{port}"),
        target_port: port,
        protocol: ServiceProtocol::Tcp,
        http_status: None,
        http_probe_error: Some(failure.code().into()),
        suggested_name: identity.name,
        service_kind: None,
        page_title: None,
        page_description: None,
        favicon_url: None,
        server: None,
        evidence,
        body_truncated: false,
        certificate_unverified: false,
        already_configured: false,
        local_port: None,
    })
}

async fn probe_http(
    context: &ProbeContext,
    ip: Ipv4Addr,
    port: u16,
    protocol: ServiceProtocol,
    allowed: &std::collections::HashSet<u16>,
    config: &DiscoveryConfig,
) -> Result<DiscoveredService, ProbeFailure> {
    let mut url = Url::parse(&format!("{}://{ip}:{port}/", protocol.scheme()))
        .map_err(|_| ProbeFailure::Invalid)?;
    let mut original_status = None;
    let mut evidence = Vec::new();
    let mut fallback = None::<DiscoveredService>;
    let mut certificate_unverified = false;
    for redirect in 0..=config.max_redirects {
        certificate_unverified |= context.insecure && url.scheme() == "https";
        let response = context
            .client
            .get(url.clone())
            .send()
            .await
            .map_err(|error| {
                let mut source: Option<&(dyn std::error::Error + 'static)> = Some(&error);
                let mut tls = false;
                while let Some(cause) = source {
                    let detail = cause.to_string().to_ascii_lowercase();
                    tls |= detail.contains("certificate")
                        || detail.contains("tls")
                        || detail.contains("invalid peer");
                    source = cause.source();
                }
                if error.is_timeout() {
                    ProbeFailure::Timeout
                } else if url.scheme() == "https" && tls {
                    ProbeFailure::Tls
                } else if error.is_connect() {
                    ProbeFailure::Connection
                } else {
                    ProbeFailure::Invalid
                }
            });
        let mut response = match response {
            Ok(response) => response,
            Err(error) => {
                if let Some(mut service) = fallback {
                    service.http_probe_error = Some(error.code().into());
                    service.evidence.push(format!(
                        "Could not follow the HTTP redirect: {}",
                        error.message()
                    ));
                    service.certificate_unverified = certificate_unverified;
                    return Ok(service);
                }
                return Err(error);
            }
        };
        let status = *original_status.get_or_insert(response.status().as_u16());
        let server = response
            .headers()
            .get(header::SERVER)
            .and_then(|s| s.to_str().ok())
            .map(|s| s.chars().take(160).collect::<String>());
        let plex = response
            .headers()
            .keys()
            .any(|h| h.as_str().starts_with("x-plex-"));
        let next = response
            .headers()
            .get(header::LOCATION)
            .and_then(|h| h.to_str().ok())
            .and_then(|location| url.join(location).ok());
        if response.status().is_redirection() && redirect < config.max_redirects {
            if let Some(next) = next.filter(|next| {
                matches!(next.scheme(), "http" | "https")
                    && next.host_str() == Some(ip.to_string().as_str())
                    && next
                        .port_or_known_default()
                        .is_some_and(|p| allowed.contains(&p))
                    && next.username().is_empty()
                    && next.password().is_none()
            }) {
                evidence.push(format!("HTTP redirect {}", response.status().as_u16()));
                if fallback.is_none() {
                    let mut identity = identify::identify(&[], server.as_deref(), plex);
                    identity.suggest_known_port(port);
                    fallback = Some(DiscoveredService {
                        id: format!("{}:{port}", protocol.scheme()),
                        target_port: port,
                        protocol,
                        http_status: Some(status),
                        http_probe_error: None,
                        suggested_name: identity.name,
                        service_kind: identity.kind,
                        page_title: None,
                        page_description: None,
                        favicon_url: None,
                        server: server.clone(),
                        evidence: evidence.clone(),
                        body_truncated: false,
                        certificate_unverified,
                        already_configured: false,
                        local_port: None,
                    });
                }
                url = next;
                continue;
            }
        }
        let mut body = Vec::with_capacity(config.max_body_bytes.min(8192));
        let mut truncated = false;
        loop {
            let chunk = match response.chunk().await {
                Ok(Some(chunk)) => chunk,
                Ok(None) => break,
                Err(_) => {
                    truncated = true;
                    evidence.push(
                        "Reading the body stopped after the HTTP headers were received.".into(),
                    );
                    break;
                }
            };
            let remaining = config.max_body_bytes.saturating_sub(body.len());
            if chunk.len() > remaining {
                body.extend_from_slice(&chunk[..remaining]);
                truncated = true;
                break;
            }
            body.extend_from_slice(&chunk);
            if body.len() == config.max_body_bytes {
                truncated = true;
                break;
            }
        }
        // Several TLS endpoints return this explanatory 400 to a plain HTTP request.
        let lower = String::from_utf8_lossy(&body).to_ascii_lowercase();
        if protocol == ServiceProtocol::Http
            && status == 400
            && (lower.contains("plain http request was sent to https")
                || lower.contains("client sent an http request to an https server"))
        {
            return Err(ProbeFailure::Tls);
        }
        let mut product = identify::identify(&body, server.as_deref(), plex);
        product.suggest_known_port(port);
        let icon_url = wakezilla_common::service_favicon_url(&ip.to_string(), protocol, port);
        let favicon_url = if let Some(icon_url) = icon_url {
            let key = icon_url.rsplit('/').next().unwrap_or_default();
            // Store absent descriptions too, so a later scan can remove stale detected text.
            icons::save_metadata(&context.icon_directory, key, product.description.as_deref())
                .await;
            if icons::download(
                &context.client,
                &url,
                &product,
                allowed,
                config.max_redirects,
                &context.icon_directory,
                key,
            )
            .await
            {
                evidence.push("Favicon downloaded and stored locally".into());
                Some(icon_url)
            } else {
                None
            }
        } else {
            None
        };
        evidence.extend(product.evidence);
        return Ok(DiscoveredService {
            id: format!("{}:{port}", protocol.scheme()),
            target_port: port,
            protocol,
            http_status: Some(status),
            http_probe_error: None,
            suggested_name: product.name,
            service_kind: product.kind,
            page_title: product.title,
            page_description: product.description,
            favicon_url,
            server,
            evidence,
            body_truncated: truncated,
            certificate_unverified,
            already_configured: false,
            local_port: None,
        });
    }
    Err(ProbeFailure::Invalid)
}
