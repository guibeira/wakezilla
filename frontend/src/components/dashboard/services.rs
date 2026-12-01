//! Client service discovery, review, and import connected to the backend API.

use super::{
    state::DashboardState,
    widgets::{ErrorMessage, Icon, ServiceDescription, ServiceFavicon},
};
use crate::{api, models::*};
use leptos::prelude::*;
use std::{collections::HashSet, future::Future};

fn spawn_for_page(owner: StoredValue<Option<Owner>>, future: impl Future<Output = ()> + 'static) {
    owner.with_value(move |owner| {
        if let Some(owner) = owner {
            owner.with(move || leptos::task::spawn_local_scoped_with_cancellation(future));
        } else {
            leptos::task::spawn_local(future);
        }
    });
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    Entry,
    Configure,
    Running,
    Review,
    Saved,
}

#[derive(Clone)]
struct SelectionDraft {
    result: DiscoveredService,
    selected: ArcRwSignal<bool>,
    name: ArcRwSignal<String>,
    description: ArcRwSignal<String>,
    local_port: ArcRwSignal<String>,
}

impl SelectionDraft {
    fn new(result: &DiscoveredService) -> Self {
        Self {
            result: result.clone(),
            selected: ArcRwSignal::new(result.service_kind.is_some() && !result.already_configured),
            name: ArcRwSignal::new(result.suggested_name.clone().unwrap_or_else(|| {
                if result.protocol == ServiceProtocol::Tcp {
                    format!("TCP service {}", result.target_port)
                } else {
                    format!("Service {}", result.target_port)
                }
            })),
            description: ArcRwSignal::new(result.page_description.clone().unwrap_or_default()),
            local_port: ArcRwSignal::new(
                result.local_port.unwrap_or(result.target_port).to_string(),
            ),
        }
    }
}

fn service_icon(kind: Option<&str>, protocol: ServiceProtocol) -> &'static str {
    if protocol == ServiceProtocol::Tcp {
        return "terminal";
    }
    match kind {
        Some("jellyfin") => "film",
        Some("grafana") => "chart",
        Some("portainer") => "box",
        Some("home_assistant") => "home",
        _ => "globe",
    }
}

fn service_url(ip: &str, result: &DiscoveredService) -> String {
    if result.protocol == ServiceProtocol::Tcp {
        return format!("{ip}:{}", result.target_port);
    }
    format!(
        "{}://{}:{}/",
        result.protocol.scheme(),
        ip,
        result.target_port
    )
}

fn quantity(count: usize, singular: &str, plural: &str) -> String {
    format!("{count} {}", if count == 1 { singular } else { plural })
}

fn http_status(status: Option<u16>) -> String {
    match status {
        Some(200) => "200 OK".into(),
        Some(401) => "401 · Login".into(),
        Some(403) => "403 · Restricted".into(),
        Some(status) => format!("HTTP {status}"),
        None => "TCP open".into(),
    }
}

#[component]
fn ServiceAddress(url: String, protocol: ServiceProtocol) -> impl IntoView {
    if protocol == ServiceProtocol::Tcp {
        view! { <code>{url}</code> }.into_any()
    } else {
        view! {
            <a
                class="discovery-service-link"
                href=url.clone()
                target="_blank"
                rel="noopener noreferrer"
                aria-label=format!("Open service at {url} in a new tab")
            >
                <code>{url.clone()}</code>
                <Icon name="external" />
            </a>
        }
        .into_any()
    }
}

#[component]
pub fn ServicesPage(
    state: DashboardState,
    initial: Machine,
    #[prop(default = false)] start: bool,
) -> impl IntoView {
    // Child views change for each phase; polling belongs to the whole services page.
    let owner = StoredValue::new(Owner::current());
    let mac = StoredValue::new(initial.mac.clone());
    let machine = Memo::new(move |_| {
        state
            .machines
            .with(|items| items.iter().find(|m| m.mac == mac.get_value()).cloned())
            .unwrap_or_else(|| initial.clone())
    });
    let phase = RwSignal::new(if start {
        Phase::Configure
    } else {
        Phase::Entry
    });
    let mode = RwSignal::new(ServicePortMode::All);
    let ports = RwSignal::new(String::new());
    let insecure = RwSignal::new(false);
    let job = RwSignal::<Option<ServiceScan>>::new(None);
    let drafts = RwSignal::<Vec<SelectionDraft>>::new(vec![]);
    let editing = RwSignal::<Option<SelectionDraft>>::new(None);
    let error = RwSignal::<Option<String>>::new(None);
    let pending = RwSignal::new(false);
    let restoring = RwSignal::new(true);
    let generation = RwSignal::new(0u64);
    let added = RwSignal::new(0usize);
    let title = NodeRef::<leptos::html::H1>::new();
    let selected =
        Memo::new(move |_| drafts.with(|items| items.iter().filter(|d| d.selected.get()).count()));

    Effect::new(move |_| {
        phase.get();
        if let Some(title) = title.get() {
            let _ = title.focus();
        }
    });

    let accept = Callback::new(move |scan: ServiceScan| {
        if job.with_untracked(|previous| {
            previous.as_ref().is_some_and(|previous| {
                previous == &scan
                    || (previous.id == scan.id
                        && !previous.state.is_active()
                        && scan.state.is_active())
            })
        }) {
            return;
        }
        let active = scan.state.is_active();
        if !active {
            drafts.set(scan.results.iter().map(SelectionDraft::new).collect());
            let original = state.machines.with_untracked(|machines| {
                machines
                    .iter()
                    .find(|machine| machine.mac == mac.get_value())
                    .cloned()
            });
            spawn_for_page(owner, async move {
                if let Ok(updated) = api::get_details_machine(&mac.get_value()).await {
                    let unchanged = state.machines.with_untracked(|machines| {
                        machines
                            .iter()
                            .find(|machine| machine.mac == mac.get_value())
                            .cloned()
                    }) == original;
                    if unchanged {
                        state.saved(&mac.get_value(), updated, false);
                    }
                }
            });
        }
        job.set(Some(scan));
        let next = if active {
            Phase::Running
        } else {
            Phase::Review
        };
        if phase.get_untracked() != next {
            phase.set(next);
        }
    });
    let follow = Callback::new(move |id: String| {
        generation.update(|n| *n += 1);
        let current = generation.get_untracked();
        spawn_for_page(owner, async move {
            loop {
                if generation.try_get_untracked() != Some(current) {
                    break;
                }
                let response = api::get_service_scan(&id).await;
                if generation.try_get_untracked() != Some(current) {
                    break;
                }
                match response {
                    Ok(Some(scan)) => {
                        let active = scan.state.is_active();
                        error.set(None);
                        accept.run(scan);
                        if !active {
                            break;
                        }
                    }
                    Ok(None) => {
                        error.set(Some(
                            "The scan expired or the server restarted. Start a new scan.".into(),
                        ));
                        job.set(None);
                        phase.set(Phase::Configure);
                        break;
                    }
                    Err(message) => {
                        error.set(Some(format!("Could not refresh the scan. {message}")))
                    }
                }
                gloo_timers::future::TimeoutFuture::new(1000).await;
            }
        });
    });
    spawn_for_page(owner, async move {
        match api::latest_service_scan(&mac.get_value()).await {
            Ok(Some(scan))
                if scan.machine_ip == machine.get_untracked().ip
                    && (scan.state.is_active()
                        || scan.results.iter().any(|r| !r.already_configured)) =>
            {
                let active = scan.state.is_active();
                let id = scan.id.clone();
                accept.run(scan);
                if active {
                    follow.run(id);
                }
            }
            Ok(_) => {}
            Err(message) => error.set(Some(message)),
        }
        restoring.set(false);
    });
    let configure = Callback::new(move |()| {
        error.set(None);
        phase.set(Phase::Configure);
    });
    let start = Callback::new(move |()| {
        if pending.get_untracked() {
            return;
        }
        if mode.get_untracked() == ServicePortMode::Custom
            && let Err(message) = parse_service_ports(&ports.get_untracked())
        {
            error.set(Some(message));
            return;
        }
        pending.set(true);
        error.set(None);
        let request = StartServiceScan {
            mode: mode.get_untracked(),
            ports: ports.get_untracked(),
            allow_invalid_certificates: insecure.get_untracked(),
        };
        spawn_for_page(owner, async move {
            match api::start_service_scan(&mac.get_value(), &request).await {
                Ok(scan) => {
                    let id = scan.id.clone();
                    accept.run(scan);
                    follow.run(id);
                }
                Err(message) => error.set(Some(message)),
            }
            pending.set(false);
        });
    });
    let cancel = Callback::new(move |()| {
        let Some(scan) = job.get_untracked() else {
            return;
        };
        pending.set(true);
        spawn_for_page(owner, async move {
            match api::cancel_service_scan(&scan.id).await {
                Ok(scan) => accept.run(scan),
                Err(message) => error.set(Some(message)),
            }
            pending.set(false);
        });
    });
    let save = Callback::new(move |()| {
        let Some(scan) = job.get_untracked() else {
            return;
        };
        if pending.get_untracked() {
            return;
        }
        let mut selections = Vec::new();
        for draft in drafts
            .get_untracked()
            .into_iter()
            .filter(|d| d.selected.get_untracked())
        {
            let name = draft.name.get_untracked().trim().to_owned();
            let local_port = draft
                .local_port
                .get_untracked()
                .parse::<u16>()
                .ok()
                .filter(|p| *p > 0);
            let Some(local_port) = local_port else {
                error.set(Some("Enter local ports from 1 to 65535.".into()));
                return;
            };
            if name.is_empty() || name.chars().count() > 80 {
                error.set(Some(
                    "Enter a name of up to 80 characters for each service.".into(),
                ));
                return;
            }
            let description = draft.description.with_untracked(|text| {
                let text = text.trim();
                (text != draft.result.page_description.as_deref().unwrap_or_default())
                    .then(|| text.to_owned())
            });
            selections.push(ImportServiceSelection {
                result_id: draft.result.id,
                name,
                local_port,
                description,
            });
        }
        if selections.is_empty() {
            return;
        }
        pending.set(true);
        error.set(None);
        let selected_ports: HashSet<_> = selections
            .iter()
            .map(|service| service.local_port)
            .collect();
        state.spawn_service_write(
            &scan.machine_mac.clone(),
            selected_ports.clone(),
            async move {
                match api::import_services(
                    &scan.id,
                    &ImportServices {
                        services: selections,
                    },
                )
                .await
                {
                    Ok(response) => {
                        let imported = response
                            .machine
                            .port_forwards
                            .into_iter()
                            .filter(|service| selected_ports.contains(&service.local_port));
                        state.save_service_changes(&scan.machine_mac, None, imported);
                        if phase.try_get_untracked().is_some() {
                            added.set(response.added);
                            phase.set(Phase::Saved);
                        } else {
                            state.notify("Services added to the machine.", false);
                        }
                    }
                    Err(message) => {
                        if error.try_get_untracked().is_some() {
                            error.set(Some(message));
                        } else {
                            state.notify(message, true);
                        }
                    }
                }
                if pending.try_get_untracked().is_some() {
                    pending.set(false);
                }
            },
        );
    });
    let busy = Signal::derive(move || pending.get() || restoring.get());
    view! {
        <section class="discovery-page" lang="en" aria-labelledby="services-title">
            <button class="discovery-back" on:click=move |_| state.discovery.set(None)>
                <Icon name="arrow" />
                "Machine dashboard"
            </button>
            <p class="eyebrow">"SERVICE DISCOVERY"</p>
            <h1 class="discovery-title" id="services-title" node_ref=title tabindex="-1">
                {move || {
                    if phase.get() == Phase::Saved {
                        "Your services are ready."
                    } else {
                        "Find what is running."
                    }
                }}
            </h1>
            <p class="discovery-subtitle">"Find and organize a machine’s services."</p>
            <div class="glass discovery-client">
                <super::catalog::MachineGlyph state mac=mac.get_value() />
                <div>
                    <strong>{move || machine.get().name}</strong>
                    <code>{move || machine.get().ip}</code>
                </div>
                <span class="discovery-client-label">"Client"</span>
            </div>
            <ErrorMessage message=error.into() />
            {move || match phase.get() {
                Phase::Entry => {
                    view! {
                        <SavedServices state machine on_search=configure disabled=busy added=None />
                    }
                        .into_any()
                }
                Phase::Saved => {
                    view! {
                        <SavedServices
                            state
                            machine
                            on_search=configure
                            disabled=busy
                            added=Some(added.get())
                        />
                    }
                        .into_any()
                }
                Phase::Configure => {
                    view! {
                        <SearchConfiguration
                            mode
                            ports
                            insecure
                            busy
                            on_start=start
                            on_back=Callback::new(move |()| state.discovery.set(None))
                        />
                    }
                        .into_any()
                }
                Phase::Running => view! { <SearchProgress job busy on_cancel=cancel /> }.into_any(),
                Phase::Review => {
                    job.get()
                        .map(|scan| {
                            view! {
                                <SearchReview
                                    scan
                                    drafts
                                    selected
                                    busy
                                    on_search=configure
                                    on_save=save
                                    on_details=Callback::new(move |draft| editing.set(Some(draft)))
                                />
                            }
                        })
                        .into_any()
                }
            }}
            <Show when=move || restoring.get()>
                <p class="services-empty" role="status">
                    "Loading the latest scan for this machine…"
                </p>
            </Show>
            {move || {
                editing
                    .get()
                    .map(|draft| {
                        view! {
                            <ServiceDetails
                                draft
                                ip=machine.get_untracked().ip
                                on_close=Callback::new(move |()| editing.set(None))
                            />
                        }
                    })
            }}
        </section>
    }
}

#[component]
fn SavedServices(
    state: DashboardState,
    machine: Memo<Machine>,
    on_search: Callback<()>,
    disabled: Signal<bool>,
    added: Option<usize>,
) -> impl IntoView {
    view! {
        {added
            .map(|count| {
                view! {
                    <div class="glass discovery-success" role="status">
                        <Icon name="check" />
                        <div>
                            <strong>
                                {if count == 0 {
                                    "The services were already configured.".to_owned()
                                } else {
                                    quantity(
                                        count,
                                        "service added to the machine.",
                                        "services added to the machine.",
                                    )
                                }}
                            </strong>
                            <p>"The selected services are ready in your dashboard."</p>
                        </div>
                    </div>
                }
            })}
        <fieldset disabled=move || disabled.get()>
            <super::catalog::ServiceCatalog state mac=machine.get_untracked().mac on_search />
        </fieldset>
    }
}

#[component]
fn SearchSteps(active: usize) -> impl IntoView {
    view! {
        <ol class="discovery-steps" aria-label="Scan steps">
            {["Configure", "Scan", "Review"]
                .into_iter()
                .enumerate()
                .map(|(i, label)| {
                    view! {
                        <li
                            class:current=i == active
                            class:done=i < active
                            aria-current=if i == active { Some("step") } else { None }
                        >
                            <span>
                                {if i < active {
                                    view! { <Icon name="check" /> }.into_any()
                                } else {
                                    (i + 1).to_string().into_any()
                                }}
                            </span>
                            {label}
                        </li>
                    }
                })
                .collect_view()}
        </ol>
    }
}

#[component]
fn SearchConfiguration(
    mode: RwSignal<ServicePortMode>,
    ports: RwSignal<String>,
    insecure: RwSignal<bool>,
    busy: Signal<bool>,
    on_start: Callback<()>,
    on_back: Callback<()>,
) -> impl IntoView {
    view! {
        <SearchSteps active=0 />
        <form
            class="discovery-config-form"
            on:submit=move |event: web_sys::SubmitEvent| {
                event.prevent_default();
                on_start.run(());
            }
        >
            <div class="discovery-config-grid">
                <fieldset class="glass discovery-config" disabled=move || busy.get()>
                    <legend class="visually-hidden">"Port configuration"</legend>
                    <h2>"Where do you want to scan?"</h2>
                    <p>"The target is this machine’s saved IP address."</p>
                    {[
                        (
                            ServicePortMode::All,
                            "All ports",
                            "Ports 1 to 65535. This scan may take longer.",
                        ),
                        (
                            ServicePortMode::Custom,
                            "Custom ports",
                            "Enter comma-separated ports or a range.",
                        ),
                    ]
                        .into_iter()
                        .map(move |(value, label, description)| {
                            view! {
                                <label
                                    class="discovery-port-option"
                                    class:selected=move || mode.get() == value
                                >
                                    <input
                                        type="radio"
                                        name="service-port-mode"
                                        value=format!("{value:?}")
                                        prop:checked=move || mode.get() == value
                                        on:change=move |_| mode.set(value)
                                    />
                                    <span>
                                        <strong>{label}</strong>
                                        <small>{description}</small>
                                    </span>
                                </label>
                            }
                        })
                        .collect_view()}
                    <Show when=move || mode.get() == ServicePortMode::Custom>
                        <div class="field discovery-custom-ports">
                            <label for="discovery-ports">"Ports and ranges"</label>
                            <input
                                id="discovery-ports"
                                placeholder="80, 443, 3000, 8000–8100"
                                required
                                maxlength="4096"
                                prop:value=move || ports.get()
                                on:input=move |event| ports.set(event_target_value(&event))
                            />
                        </div>
                    </Show>
                    <p class="discovery-help">
                        <Icon name="lock" />
                        "Check TCP ports, then try HTTP and HTTPS for service details."
                    </p>
                    <label class="checkbox-field discovery-tls-option">
                        <input
                            type="checkbox"
                            prop:checked=move || insecure.get()
                            on:change=move |event| insecure.set(event_target_checked(&event))
                        />
                        <span>
                            "Allow unverified local certificates for this scan."
                            <small>
                                "Use this option for self-signed certificates. The browser still checks the certificate when you open the service."
                            </small>
                        </span>
                    </label>
                </fieldset>
                <aside class="glass discovery-explanation">
                    <h2>"From port to service."</h2>
                    <p>"One scan, three checks."</p>
                    {[
                        (
                            "scan",
                            "Find open TCP ports",
                            "Checks if the machine accepts a connection.",
                        ),
                        ("globe", "Try HTTP and HTTPS", "Requests page data when available."),
                        (
                            "search",
                            "Collect service details",
                            "Reads the title, description, and favicon.",
                        ),
                    ]
                        .into_iter()
                        .map(|(icon, title, detail)| {
                            view! {
                                <div>
                                    <span class="discovery-app-icon">
                                        <Icon name=icon />
                                    </span>
                                    <span>
                                        <strong>{title}</strong>
                                        <small>{detail}</small>
                                    </span>
                                </div>
                            }
                        })
                        .collect_view()}
                    <p class="discovery-explanation-note">
                        "Choose what to save when the scan finishes."
                    </p>
                </aside>
            </div>
            <div class="discovery-actions">
                <button
                    type="button"
                    class="button"
                    disabled=move || busy.get()
                    on:click=move |_| on_back.run(())
                >
                    "Back"
                </button>
                <button class="button button-primary" type="submit" disabled=move || busy.get()>
                    <Icon name="scan" />
                    {move || if busy.get() { "Starting…" } else { "Start scan" }}
                </button>
            </div>
        </form>
    }
}

#[component]
fn SearchProgress(
    job: RwSignal<Option<ServiceScan>>,
    busy: Signal<bool>,
    on_cancel: Callback<()>,
) -> impl IntoView {
    let progress = Memo::new(move |_| {
        job.with(|scan| {
            scan.as_ref()
                .map(|s| {
                    (
                        s.checked_ports,
                        s.total_ports,
                        s.state == ServiceScanState::Cancelling,
                    )
                })
                .unwrap_or((0, 1, false))
        })
    });
    let percent = move || {
        let (checked, total, _) = progress.get();
        checked.saturating_mul(100) / total.max(1)
    };
    let checked = Signal::derive(move || progress.get().0 as usize);
    let responses = Signal::derive(move || {
        job.with(|scan| scan.as_ref().map(|s| s.results.len()).unwrap_or(0))
    });
    let identified = Signal::derive(move || {
        job.with(|scan| {
            scan.as_ref()
                .map(|s| {
                    s.results
                        .iter()
                        .filter(|r| r.service_kind.is_some())
                        .count()
                })
                .unwrap_or(0)
        })
    });
    view! {
        <SearchSteps active=1 />
        <div class="glass discovery-progress" role="status" aria-live="polite">
            <div>
                <span class="discovery-app-icon">
                    <Icon name="scan" />
                </span>
                <span>
                    <h2>
                        {move || {
                            if progress.get().2 {
                                "Stopping the scan…"
                            } else {
                                "Scanning the machine for services…"
                            }
                        }}
                    </h2>
                    <p>
                        {move || {
                            job
                                .with(|scan| {
                                    scan
                                        .as_ref()
                                        .map(|s| format!("Checking ports on {}.", s.machine_ip))
                                })
                        }}
                    </p>
                </span>
            </div>
            <div class="discovery-progress-count">
                <span>
                    {move || {
                        let (checked, total, _) = progress.get();
                        format!("{checked} of {total} ports checked")
                    }}
                </span>
                <strong>{move || format!("{}%", percent())}</strong>
            </div>
            <progress
                value=move || progress.get().0
                max=move || progress.get().1
                aria-label="Ports checked"
            ></progress>
            <p>"Results appear during the scan."</p>
        </div>
        <div class="discovery-stats">
            {[
                (checked, "Ports checked"),
                (responses, "Open TCP ports"),
                (identified, "Services identified"),
            ]
                .into_iter()
                .map(|(count, label)| {
                    view! {
                        <div class="glass">
                            <strong>{move || count.get()}</strong>
                            <span>{label}</span>
                        </div>
                    }
                })
                .collect_view()}
        </div>
        <Show when=move || job.with(|scan| scan.as_ref().is_some_and(|s| !s.results.is_empty()))>
            <div class="glass discovery-live">
                <p class="small-label">"JUST FOUND"</p>
                <div>
                    {move || {
                        job
                            .with(|scan| {
                                scan
                                    .as_ref()
                                    .map(|scan| {
                                        scan
                                            .results
                                            .iter()
                                            .take(6)
                                            .map(|r| {
                                                view! {
                                                    <span>
                                                        <ServiceFavicon
                                                            src=r.favicon_url.clone()
                                                            fallback=service_icon(r.service_kind.as_deref(), r.protocol)
                                                            known=wakezilla_common::known_service_icon(
                                                                r.service_kind.as_deref(),
                                                                r.target_port,
                                                            )
                                                        />
                                                        {r
                                                            .suggested_name
                                                            .clone()
                                                            .unwrap_or_else(|| {
                                                                format!(
                                                                    "{} service :{}",
                                                                    if r.protocol == ServiceProtocol::Tcp {
                                                                        "TCP"
                                                                    } else {
                                                                        "HTTP"
                                                                    },
                                                                    r.target_port,
                                                                )
                                                            })}
                                                    </span>
                                                }
                                            })
                                            .collect_view()
                                    })
                            })
                    }}
                </div>
            </div>
        </Show>
        <div class="discovery-actions">
            <p>"Stop the scan to review the available results."</p>
            <button
                class="button"
                disabled=move || busy.get() || progress.get().2
                on:click=move |_| on_cancel.run(())
            >
                <Icon name="close" />
                "Stop scan"
            </button>
        </div>
    }
}

#[component]
fn SearchReview(
    scan: ServiceScan,
    drafts: RwSignal<Vec<SelectionDraft>>,
    selected: Memo<usize>,
    busy: Signal<bool>,
    on_search: Callback<()>,
    on_save: Callback<()>,
    on_details: Callback<SelectionDraft>,
) -> impl IntoView {
    let no_results = scan.results.is_empty();
    let tls_errors = scan.errors.tls;
    let has_issues = !scan.issues.is_empty();
    let identified = scan
        .results
        .iter()
        .filter(|r| r.service_kind.is_some() && !r.already_configured)
        .count();
    let unknown = scan
        .results
        .iter()
        .filter(|r| r.service_kind.is_none() && !r.already_configured)
        .count();
    let configured = scan.results.iter().filter(|r| r.already_configured).count();
    let status_label = match scan.state {
        ServiceScanState::Cancelled => "Scan stopped",
        ServiceScanState::Failed => "Scan incomplete",
        _ => "Scan complete",
    };
    let ip = StoredValue::new(scan.machine_ip.clone());
    view! {
        <SearchSteps active=2 />
        {scan
            .message
            .map(|message| {
                view! {
                    <p class="discovery-warning" role="status">
                        {message}
                    </p>
                }
            })}
        <div class="glass discovery-result-summary" role="status">
            <Icon name="check" />
            <div>
                <strong>{status_label}</strong>
                <p>
                    {format!(
                        "{} of {} ports checked · {} open TCP ports",
                        scan.checked_ports,
                        scan.total_ports,
                        scan.results.len(),
                    )}
                </p>
            </div>
            <div class="discovery-result-badges">
                <span class="discovery-badge positive">
                    {quantity(identified, "identified", "identified")}
                </span>
                <span class="discovery-badge warning">
                    {quantity(unknown, "unknown", "unknown")}
                </span>
                <span class="discovery-badge">
                    {quantity(configured, "already saved", "already saved")}
                </span>
            </div>
        </div>
        <Show when=move || no_results>
            <div class="glass discovery-no-results">
                <span class="discovery-app-icon">
                    <Icon name="search" />
                </span>
                <h2>
                    {if scan.state == ServiceScanState::Failed {
                        "Could not complete the scan."
                    } else if scan.state == ServiceScanState::Cancelled {
                        "Scan stopped without results."
                    } else {
                        "No open TCP ports found."
                    }}
                </h2>
                <p>
                    "None of the checked TCP ports accepted a connection. Try other ports or check that the machine is on."
                </p>
                <button class="button button-primary" on:click=move |_| on_search.run(())>
                    "Change ports"
                </button>
            </div>
        </Show>
        <Show when=move || !no_results>
            <form
                class="discovery-review-form"
                on:submit=move |event: web_sys::SubmitEvent| {
                    event.prevent_default();
                    on_save.run(());
                }
            >
                <div class="glass discovery-results">
                    <table>
                        <thead>
                            <tr>
                                <th>
                                    <span class="visually-hidden">"Selection"</span>
                                </th>
                                <th>"Service"</th>
                                <th>"Machine address"</th>
                                <th>"Response"</th>
                                <th>"Local port"</th>
                                <th>
                                    <span class="visually-hidden">"Details"</span>
                                </th>
                            </tr>
                        </thead>
                        <tbody>
                            <For
                                each=move || drafts.get()
                                key=|d| d.result.id.clone()
                                children=move |draft| {
                                    view! { <ResultRow draft ip=ip.get_value() busy on_details /> }
                                }
                            />
                        </tbody>
                    </table>
                </div>
                <div class="discovery-actions">
                    <div>
                        <strong>
                            {move || quantity(
                                selected.get(),
                                "service selected",
                                "services selected",
                            )}
                        </strong>
                        <p>"Existing services will be kept."</p>
                    </div>
                    <div>
                        <button
                            class="button"
                            type="button"
                            disabled=move || busy.get()
                            on:click=move |_| on_search.run(())
                        >
                            <Icon name="refresh" />
                            "New scan"
                        </button>
                        <button
                            class="button button-primary"
                            type="submit"
                            disabled=move || busy.get() || selected.get() == 0
                        >
                            <Icon name="plus" />
                            {move || {
                                if busy.get() {
                                    "Adding…".into()
                                } else {
                                    format!(
                                        "Add {}",
                                        quantity(selected.get(), "service", "services"),
                                    )
                                }
                            }}
                        </button>
                    </div>
                </div>
            </form>
        </Show>
        <Show when=move || { tls_errors > 0 }>
            <p class="discovery-warning">
                <Icon name="lock" />
                {format!(
                    "{} ports accepted TCP but could not verify HTTPS. They are listed as TCP. Review the certificate options to retry HTTPS.",
                    tls_errors,
                )}
            </p>
        </Show>
        <Show when=move || has_issues>
            <details class="discovery-issues">
                <summary>"Connection details"</summary>
                <ul>
                    {scan
                        .issues
                        .iter()
                        .map(|issue| {
                            view! {
                                <li>{format!("Port {}: {}", issue.target_port, issue.message)}</li>
                            }
                        })
                        .collect_view()}
                </ul>
            </details>
        </Show>
    }
}

#[component]
fn ResultRow(
    draft: SelectionDraft,
    ip: String,
    busy: Signal<bool>,
    on_details: Callback<SelectionDraft>,
) -> impl IntoView {
    let draft = StoredValue::new(draft);
    let result = draft.get_value().result;
    let existing = result.already_configured;
    let unknown = result.service_kind.is_none();
    let url = service_url(&ip, &result);
    let initial_name = StoredValue::new(result.suggested_name.clone().unwrap_or_else(|| {
        if result.protocol == ServiceProtocol::Tcp {
            format!("TCP service {}", result.target_port)
        } else {
            format!("Service {}", result.target_port)
        }
    }));
    let input_id = format!("local-{}", result.id.replace(':', "-"));
    let local_label = format!("Local port for {}", initial_name.get_value());
    view! {
        <tr class:unknown=unknown && !existing class:configured=existing>
            <td class="result-select">
                <input
                    type="checkbox"
                    aria-label=format!(
                        "Select {} on port {}",
                        initial_name.get_value(),
                        result.target_port,
                    )
                    disabled=move || existing || busy.get()
                    prop:checked=move || draft.with_value(|d| d.selected.get())
                    on:change=move |event| {
                        draft.with_value(|d| d.selected.set(event_target_checked(&event)))
                    }
                />
            </td>
            <td class="result-name">
                <span class="discovery-app-icon">
                    <ServiceFavicon
                        src=result.favicon_url.clone()
                        fallback=service_icon(result.service_kind.as_deref(), result.protocol)
                        known=wakezilla_common::known_service_icon(
                            result.service_kind.as_deref(),
                            result.target_port,
                        )
                    />
                </span>
                <div>
                    <strong>{move || draft.with_value(|draft| draft.name.get())}</strong>
                    {move || {
                        let text = draft.with_value(|draft| draft.description.get());
                        view! { <ServiceDescription text=Some(text) /> }
                    }}
                    <Show when=move || existing>
                        <small class="result-configured">"Already saved"</small>
                    </Show>
                </div>
            </td>
            <td class="result-address">
                <ServiceAddress url protocol=result.protocol />
                {result
                    .certificate_unverified
                    .then(|| {
                        view! {
                            <small class="discovery-certificate">"Unverified certificate"</small>
                        }
                    })}
            </td>
            <td class="result-http">
                <span
                    class="discovery-badge"
                    class:warning=result.http_status.is_some_and(|status| status >= 400)
                >
                    {http_status(result.http_status)}
                </span>
            </td>
            <td class="result-port">
                <label class="visually-hidden" for=input_id.clone()>
                    {local_label.clone()}
                </label>
                <input
                    id=input_id
                    aria-label=local_label
                    type="number"
                    min="1"
                    max="65535"
                    required
                    disabled=move || {
                        existing || busy.get() || !draft.with_value(|d| d.selected.get())
                    }
                    prop:value=move || draft.with_value(|d| d.local_port.get())
                    on:input=move |event| {
                        draft.with_value(|d| d.local_port.set(event_target_value(&event)))
                    }
                />
            </td>
            <td class="result-details">
                <button
                    type="button"
                    class="icon-button"
                    aria-label=format!("Details for port {}", result.target_port)
                    disabled=move || busy.get()
                    on:click=move |_| on_details.run(draft.get_value())
                >
                    <Icon name="chevron" />
                </button>
            </td>
        </tr>
    }
}

#[component]
fn ServiceDetails(draft: SelectionDraft, ip: String, on_close: Callback<()>) -> impl IntoView {
    let draft = StoredValue::new(draft);
    let result = draft.get_value().result;
    let name = RwSignal::new(draft.get_value().name.get_untracked());
    let description = RwSignal::new(draft.with_value(|d| d.description.get_untracked()));
    let local_port = RwSignal::new(draft.get_value().local_port.get_untracked());
    let dialog = NodeRef::<leptos::html::Dialog>::new();
    let unknown = result.service_kind.is_none();
    Effect::new(move |_| {
        if let Some(dialog) = dialog.get() {
            let _ = dialog.show_modal();
        }
    });
    let existing = result.already_configured;
    let close = move |_| {
        if let Some(dialog) = dialog.get() {
            dialog.close();
        }
    };
    let apply_details = move |event: web_sys::SubmitEvent| {
        event.prevent_default();
        if existing {
            return;
        }
        draft.with_value(|details| {
            details.name.set(name.get_untracked());
            details
                .description
                .set(description.with_untracked(|text| text.trim().to_owned()));
            details.local_port.set(local_port.get_untracked());
            details.selected.set(true);
        });
        if let Some(dialog) = dialog.get() {
            dialog.close();
        }
    };
    let url = service_url(&ip, &result);
    let evidence = result
        .evidence
        .into_iter()
        .map(|detail| {
            view! {
                <div>
                    <dt>"Evidence"</dt>
                    <dd>{detail}</dd>
                </div>
            }
        })
        .collect_view();

    view! {
        <dialog
            class="discovery-details-dialog"
            node_ref=dialog
            lang="en"
            aria-labelledby="service-detail-title"
            on:close=move |_| on_close.run(())
        >
            <form on:submit=apply_details>
                <div class="discovery-details-heading">
                    <span class="discovery-badge warning">
                        {if unknown { "UNIDENTIFIED" } else { "SERVICE DETAILS" }}
                    </span>
                    <button
                        type="button"
                        class="icon-button"
                        aria-label="Close details"
                        on:click=close
                    >
                        <Icon name="close" />
                    </button>
                </div>
                <h2 id="service-detail-title">
                    {if unknown {
                        "One response. One service."
                    } else {
                        "Review the service details."
                    }}
                </h2>
                <p>"Review the detected details before adding this service."</p>
                <dl class="glass discovery-evidence">
                    <div>
                        <dt>"Address"</dt>
                        <dd>
                            <ServiceAddress url protocol=result.protocol />
                        </dd>
                    </div>
                    <div>
                        <dt>"Response"</dt>
                        <dd>{http_status(result.http_status)}</dd>
                    </div>
                    <div>
                        <dt>"Page title"</dt>
                        <dd>{result.page_title.unwrap_or_else(|| "Not provided".into())}</dd>
                    </div>
                    <div>
                        <dt>"Detected description"</dt>
                        <dd>{result.page_description.unwrap_or_else(|| "Not provided".into())}</dd>
                    </div>
                    <div>
                        <dt>"Server"</dt>
                        <dd>{result.server.unwrap_or_else(|| "Not provided".into())}</dd>
                    </div>
                    {evidence}
                    {result
                        .body_truncated
                        .then(|| {
                            view! {
                                <div>
                                    <dt>"Response body"</dt>
                                    <dd>"Response partially read."</dd>
                                </div>
                            }
                        })}
                </dl>

                <div class="field">
                    <label for="discovery-service-name">"Service name"</label>
                    <input
                        id="discovery-service-name"
                        autofocus
                        required
                        maxlength="80"
                        disabled=existing
                        prop:value=move || name.get()
                        on:input=move |event| name.set(event_target_value(&event))
                    />
                </div>
                <div class="field discovery-description-field">
                    <label for="discovery-service-description">"Description (optional)"</label>
                    <textarea
                        id="discovery-service-description"
                        rows="3"
                        maxlength=MAX_SERVICE_DESCRIPTION_CHARS
                        disabled=existing
                        prop:value=move || description.get()
                        on:input=move |event| description.set(event_target_value(&event))
                    />
                </div>
                <div class="field-grid">
                    <div class="field">
                        <label for="discovery-detail-target-port">"Target port"</label>
                        <input
                            id="discovery-detail-target-port"
                            readonly
                            prop:value=result.target_port.to_string()
                        />
                    </div>
                    <div class="field">
                        <label for="discovery-detail-local-port">"Local port"</label>
                        <input
                            id="discovery-detail-local-port"
                            type="number"
                            min="1"
                            max="65535"
                            required
                            disabled=existing
                            prop:value=move || local_port.get()
                            on:input=move |event| local_port.set(event_target_value(&event))
                        />
                    </div>
                </div>
                <p class="discovery-help">
                    <Icon name="info" />
                    "The local port opens the service through Wakezilla. You can change it."
                </p>
                <div class="discovery-actions">
                    <button class="button" type="button" on:click=close>
                        "Back"
                    </button>
                    <button class="button button-primary" type="submit" disabled=existing>
                        <Icon name="check" />
                        "Apply changes"
                    </button>
                </div>
            </form>
        </dialog>
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn http_error_responses_remain_visible_service_statuses() {
        assert_eq!(http_status(Some(401)), "401 · Login");
        assert_eq!(http_status(Some(500)), "HTTP 500");
    }
}
