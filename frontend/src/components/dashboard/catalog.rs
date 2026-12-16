use super::{
    browser,
    history::service_activity_href,
    state::{DashboardRoute, DashboardState, MachineStatus},
    widgets::{ErrorMessage, Icon, ModalHeader, ServiceDescription, ServiceFavicon},
};
use crate::{
    api,
    models::{Machine, PortForward, ServiceProtocol},
};
use leptos::prelude::*;

fn name(service: &PortForward) -> String {
    service
        .name
        .clone()
        .filter(|n| !n.trim().is_empty())
        .unwrap_or_else(|| format!("Port {}", service.target_port))
}
fn fallback_icon(protocol: ServiceProtocol) -> &'static str {
    match protocol {
        ServiceProtocol::Tcp => "terminal",
        _ => "globe",
    }
}

pub fn access_url(service: &PortForward, host: &str, direct: bool) -> String {
    let port = if direct {
        service.target_port
    } else {
        service.local_port
    };
    let host = if host.contains(':') && !host.starts_with('[') {
        format!("[{host}]")
    } else {
        host.to_owned()
    };
    if service.protocol == ServiceProtocol::Tcp {
        format!("{host}:{port}")
    } else {
        format!("{}://{host}:{port}", service.protocol.scheme())
    }
}

#[component]
fn ServiceAccess(
    state: DashboardState,
    address: String,
    web: bool,
    direct: bool,
    service_name: String,
) -> impl IntoView {
    let label = if direct { "DIRECT" } else { "VIA WAKEZILLA" };
    let class = if direct {
        "service-access direct"
    } else {
        "service-access via-wakezilla"
    };
    if web {
        view! {
            <a
                class=class
                href=address.clone()
                target="_blank"
                rel="noopener noreferrer"
                aria-label=format!(
                    "Open {service_name} {}",
                    if direct { "directly" } else { "via Wakezilla" },
                )
            >
                <span>
                    <small>{label}</small>
                    <code>{address.clone()}</code>
                </span>
                <Icon name="external" />
            </a>
        }
        .into_any()
    } else {
        let copy = address.clone();
        view! {
            <button
                type="button"
                class=class
                title="Copy TCP address"
                aria-label=format!(
                    "Copy {service_name} TCP address {}",
                    if direct { "directly" } else { "via Wakezilla" },
                )
                on:click=move |_| {
                    let address = copy.clone();
                    state
                        .spawn(async move {
                            match browser::copy(&address).await {
                                Ok(()) => state.notify("TCP address copied.", false),
                                Err(message) => state.notify(message, true),
                            }
                        });
                }
            >
                <span>
                    <small>{label}</small>
                    <code>{address.clone()}</code>
                </span>
                <Icon name="copy" />
            </button>
        }
        .into_any()
    }
}

#[component]
pub fn MachineGlyph(
    state: DashboardState,
    mac: String,
    #[prop(default = false)] large: bool,
) -> impl IntoView {
    let mac = StoredValue::new(mac);
    let status = move || state.status(&mac.get_value());
    view! {
        <span
            class="machine-glyph"
            class:large=large
            class:online=move || status() == MachineStatus::Online
            class:unreachable=move || status() == MachineStatus::Unreachable
            class:checking=move || status() == MachineStatus::Checking
            role="img"
            aria-label=move || status().label()
            title=move || status().label()
        >
            <Icon name="server" />
            <Show when=move || status() == MachineStatus::Checking>
                <svg class="machine-check-trail" aria-hidden="true" focusable="false">
                    <rect class="trail-tail" width="100%" height="100%" rx="26%" pathLength="100" />
                    <rect class="trail-body" width="100%" height="100%" rx="26%" pathLength="100" />
                    <rect class="trail-tip" width="100%" height="100%" rx="26%" pathLength="100" />
                </svg>
            </Show>
        </span>
    }
}

#[component]
pub fn ServiceCard(
    state: DashboardState,
    machine: Machine,
    service: PortForward,
    #[prop(default = true)] show_machine: bool,
) -> impl IntoView {
    let service_name = name(&service);
    let web = service.protocol != ServiceProtocol::Tcp;
    let host = web_sys::window()
        .and_then(|window| window.location().hostname().ok())
        .unwrap_or_default();
    let proxy = access_url(&service, &host, false);
    let direct = access_url(&service, &machine.ip, true);
    let favicon =
        wakezilla_common::service_favicon_url(&machine.ip, service.protocol, service.target_port);
    let known_icon =
        wakezilla_common::known_service_icon(service.service_kind.as_deref(), service.target_port);

    let local_port = service.local_port;
    let activity_href = service_activity_href(&machine.mac, local_port);
    let activity_label = format!("View activity for {service_name}");
    let fallback = fallback_icon(service.protocol);
    let custom_icon = service.icon_url.clone();
    let description = service.description.clone();
    let machine_name = machine.name.clone();
    let machine_mac = machine.mac.clone();
    let machine = StoredValue::new(machine);
    let service = StoredValue::new(service);
    let edit_service = move |_| {
        state.edit_service(machine.get_value(), Some(service.get_value()));
    };

    view! {
        <article class="glass service-card" data-service-port=local_port>
            <div class="service-card-heading">
                <span class="app-icon">
                    <ServiceFavicon custom=custom_icon src=favicon fallback known=known_icon />
                </span>
                <div>
                    <h3>{service_name.clone()}</h3>
                    <ServiceDescription text=description />
                </div>
                <button
                    class="icon-button"
                    aria-label=format!("Edit {service_name}")
                    title="Edit service"
                    on:click=edit_service
                >
                    <Icon name="more" />
                </button>
            </div>

            <Show when=move || show_machine>
                <p class="small-label source-label">"MACHINE"</p>
                <button
                    class="service-source"
                    aria-label=format!("Open machine {machine_name}")
                    on:click=move |_| state.open(machine.get_value(), false)
                >
                    <MachineGlyph state mac=machine_mac.clone() />
                    <strong>{machine_name.clone()}</strong>
                    <Icon name="chevron" />
                </button>
            </Show>

            <ServiceAccess state address=proxy web direct=false service_name=service_name.clone() />
            <ServiceAccess state address=direct web direct=true service_name />
            <a class="service-activity-link" href=activity_href aria-label=activity_label>
                <Icon name="activity" />
                <span>"View activity"</span>
                <Icon name="chevron" />
            </a>
        </article>
    }
}

#[component]
pub fn ServiceCatalog(
    state: DashboardState,
    #[prop(optional)] mac: Option<String>,
    #[prop(optional)] on_search: Option<Callback<()>>,
) -> impl IntoView {
    let mac = StoredValue::new(mac);
    let query = RwSignal::new(String::new());
    let source = RwSignal::new(String::new());
    let sort = RwSignal::new("name".to_string());
    let saved = Memo::new(move |_| {
        state
            .machines
            .get()
            .into_iter()
            .filter(|m| mac.with_value(|mac| mac.as_ref().is_none_or(|v| *v == m.mac)))
            .flat_map(|mut m| {
                // Cards need the source identity, not a copy of every sibling service.
                std::mem::take(&mut m.port_forwards)
                    .into_iter()
                    .map(move |s| (m.clone(), s))
            })
            .collect::<Vec<_>>()
    });
    let visible = Memo::new(move |_| {
        let q = query.get().trim().to_lowercase();
        let selected = source.get();
        let mut items = saved
            .get()
            .into_iter()
            .filter(|(m, s)| {
                (selected.is_empty() || selected == m.mac)
                    && (q.is_empty()
                        || format!(
                            "{} {} {} {} {} {}",
                            name(s),
                            m.name,
                            m.ip,
                            s.local_port,
                            s.target_port,
                            s.description.as_deref().unwrap_or_default()
                        )
                        .to_lowercase()
                        .contains(&q))
            })
            .collect::<Vec<_>>();
        items.sort_by_key(|(m, s)| {
            if sort.get() == "machine" {
                (
                    m.name.to_lowercase(),
                    name(s).to_lowercase(),
                    m.mac.clone(),
                    s.local_port,
                )
            } else {
                (
                    name(s).to_lowercase(),
                    m.name.to_lowercase(),
                    m.mac.clone(),
                    s.local_port,
                )
            }
        });
        items
    });
    let machine = move || {
        mac.with_value(|mac| {
            state
                .machines
                .with(|ms| ms.iter().find(|m| Some(&m.mac) == mac.as_ref()).cloned())
        })
    };
    view! {
        <section class="service-catalog" aria-label="Saved services">
            <div class="section-heading">
                <div>
                    <h1>
                        {if mac.get_value().is_some() { "Your services" } else { "All services" }}
                    </h1>
                    <p>
                        {if mac.get_value().is_some() {
                            "Your saved services, ready to open."
                        } else {
                            "Services from all your machines in one place."
                        }}
                    </p>
                </div>
                <Show when=move || mac.get_value().is_some()>
                    <div class="heading-actions">
                        <button
                            class="button add-service-button"
                            on:click=move |_| {
                                if let Some(m) = machine() {
                                    state.edit_service(m, None);
                                }
                            }
                        >
                            <Icon name="plus" />
                            "Add service"
                        </button>
                        <Show when=move || !saved.get().is_empty()>
                            <button
                                class="button button-primary"
                                on:click=move |_| {
                                    if let Some(m) = machine() {
                                        if let Some(callback) = on_search {
                                            callback.run(());
                                        } else {
                                            state.open_services(m);
                                        }
                                    }
                                }
                            >
                                <Icon name="search" />
                                "Find services"
                            </button>
                        </Show>
                    </div>
                </Show>
            </div>
            <Show when=move || !saved.get().is_empty()>
                <div class="catalog-toolbar">
                    <label class="search-field">
                        <Icon name="search" />
                        <input
                            type="search"
                            aria-label="Filter saved services"
                            placeholder="Filter by service, machine or IP"
                            prop:value=move || query.get()
                            on:input=move |e| query.set(event_target_value(&e))
                        />
                    </label>
                    <Show when=move || mac.get_value().is_none()>
                        <select
                            aria-label="Filter by machine"
                            prop:value=move || source.get()
                            on:change=move |e| source.set(event_target_value(&e))
                        >
                            <option value="">"All machines"</option>
                            {move || {
                                state
                                    .machines
                                    .get()
                                    .into_iter()
                                    .map(|m| view! { <option value=m.mac>{m.name}</option> })
                                    .collect_view()
                            }}
                        </select>
                    </Show>
                </div>
                <div class="catalog-caption">
                    <span role="status">
                        {move || {
                            if visible.get().len() == saved.get().len() {
                                format!("{} services", saved.get().len())
                            } else {
                                format!("{} of {} services", visible.get().len(), saved.get().len())
                            }
                        }}
                    </span>
                    <label>
                        <span class="sr-only">"Sort services"</span>
                        <select
                            aria-label="Sort services"
                            prop:value=move || sort.get()
                            on:change=move |e| sort.set(event_target_value(&e))
                        >
                            <option value="name">"Name: A–Z"</option>
                            <option value="machine">"Machine: A–Z"</option>
                        </select>
                    </label>
                </div>
            </Show>
            <div class="service-scroll" tabindex="0" aria-label="Service list">
                <div class="service-grid">
                    <For
                        each=move || visible.get()
                        key=|(m, s)| format!("{}:{}:{}:{:?}", m.mac, m.name, m.ip, s)
                        children=move |(machine, service)| {
                            view! {
                                <ServiceCard
                                    state
                                    machine
                                    service
                                    show_machine=mac.get_value().is_none()
                                />
                            }
                        }
                    />
                </div>
                <Show when=move || visible.get().is_empty()>
                    <div class="glass empty-state">
                        <Icon name="grid" />
                        <h2>
                            {move || {
                                if saved.get().is_empty() {
                                    "No services yet"
                                } else {
                                    "No matching services"
                                }
                            }}
                        </h2>
                        <p>
                            {move || {
                                if saved.get().is_empty() {
                                    if state.machines.get().is_empty() {
                                        "Add your first machine to connect its services."
                                    } else {
                                        "Find services on a machine or add a service manually."
                                    }
                                } else {
                                    "Try a different name, machine, IP address or port."
                                }
                            }}
                        </p>
                        <Show
                            when=move || saved.get().is_empty()
                            fallback=move || {
                                view! {
                                    <button
                                        class="button"
                                        on:click=move |_| {
                                            query.set(String::new());
                                            source.set(String::new());
                                        }
                                    >
                                        "Clear filters"
                                    </button>
                                }
                            }
                        >
                            <button
                                class="button button-primary"
                                on:click=move |_| {
                                    if let Some(m) = machine() {
                                        if let Some(callback) = on_search {
                                            callback.run(());
                                        } else {
                                            state.open_services(m);
                                        }
                                    } else if state.machines.get_untracked().is_empty() {
                                        state.add_machine();
                                    } else {
                                        state.go(DashboardRoute::Machines);
                                    }
                                }
                            >
                                {move || {
                                    if mac.get_value().is_some() {
                                        "Find services"
                                    } else if state.machines.get().is_empty() {
                                        "Add machine"
                                    } else {
                                        "Choose a machine"
                                    }
                                }}
                            </button>
                        </Show>
                    </div>
                </Show>
            </div>
            <p class="catalog-help">
                <Icon name="info" />
                "Open through Wakezilla or directly on the machine."
            </p>
        </section>
    }
}

#[component]
pub fn ServiceEditor(
    state: DashboardState,
    machine: Machine,
    original: Option<PortForward>,
) -> impl IntoView {
    let machine = StoredValue::new(machine);
    let original = StoredValue::new(original);
    let initial = original.get_value().unwrap_or_default();
    let icon_url = RwSignal::new(initial.icon_url.clone());
    let prepared_icon = RwSignal::new(None::<browser::PreparedServiceIcon>);
    let preparing = RwSignal::new(false);
    let file_input = NodeRef::<leptos::html::Input>::new();
    let name = RwSignal::new(initial.name.unwrap_or_default());
    let description = RwSignal::new(initial.description.unwrap_or_default());
    let local = RwSignal::new(if initial.local_port == 0 {
        String::new()
    } else {
        initial.local_port.to_string()
    });
    let target = RwSignal::new(if initial.target_port == 0 {
        String::new()
    } else {
        initial.target_port.to_string()
    });
    let protocol = RwSignal::new(initial.protocol);
    let saving = RwSignal::new(false);
    let error = RwSignal::new(None);
    let deleting = RwSignal::new(false);
    let choose_icon = move |event| {
        let input = event_target::<web_sys::HtmlInputElement>(&event);
        let Some(file) = input.files().and_then(|files| files.get(0)) else {
            return;
        };
        input.set_value("");
        preparing.set(true);
        error.set(None);
        state.spawn(async move {
            let result = browser::prepare_icon(&file).await;
            if preparing.try_get_untracked().is_none() {
                return;
            }
            match result {
                Ok(icon) => prepared_icon.set(Some(icon)),
                Err(message) => error.set(Some(message)),
            }
            preparing.set(false);
        });
    };
    let save = move |event: web_sys::SubmitEvent| {
        event.prevent_default();
        if saving.get_untracked() || preparing.get_untracked() {
            return;
        }
        let ports = local
            .get_untracked()
            .parse::<u16>()
            .ok()
            .zip(target.get_untracked().parse::<u16>().ok())
            .filter(|(a, b)| *a > 0 && *b > 0);
        let Some((local_port, target_port)) = ports else {
            error.set(Some("Enter ports from 1 to 65535.".into()));
            return;
        };
        let label = name.get_untracked().trim().to_owned();
        if label.is_empty() {
            error.set(Some("Enter a service name.".into()));
            return;
        }
        let mut service = PortForward {
            name: Some(label),
            icon_url: icon_url.get_untracked(),
            description: Some(description.get_untracked().trim().to_owned())
                .filter(|d| !d.is_empty()),
            local_port,
            target_port,
            protocol: protocol.get_untracked(),
            ..original.get_value().unwrap_or_default()
        };
        saving.set(true);
        error.set(None);
        let upload = prepared_icon.get_untracked();
        let mac = machine.get_value().mac;
        let expected = original.get_value();
        let original_port = expected.as_ref().map(|previous| previous.local_port);
        let ports = original_port.into_iter().chain([local_port]);
        state.spawn_service_write(&mac.clone(), ports, async move {
            let result = async {
                if let Some(icon) = upload {
                    service.icon_url = Some(api::upload_service_icon(&icon.bytes).await?);
                }
                api::save_service(&mac, expected.as_ref(), &service).await
            }
            .await;
            match result {
                Ok(updated) => {
                    let removed_port = original_port.filter(|port| *port != local_port);
                    let saved = updated
                        .port_forwards
                        .into_iter()
                        .find(|saved| saved.local_port == local_port);
                    state.save_service_changes(&mac, removed_port, saved);
                    if saving.try_get_untracked().is_some() {
                        state.dialog.set(None);
                    }
                    state.notify("Service saved.", false);
                }
                Err(message) => {
                    if saving.try_get_untracked().is_some() {
                        error.set(Some(message));
                        saving.set(false);
                    } else {
                        state.notify(message, true);
                    }
                }
            }
        });
    };
    let remove = move |_| {
        if saving.get_untracked() {
            return;
        }
        let Some(service) = original.get_value() else {
            return;
        };
        saving.set(true);
        error.set(None);
        let mac = machine.get_value().mac;
        state.spawn_service_write(&mac.clone(), [service.local_port], async move {
            match api::delete_service(&mac, &service).await {
                Ok(_) => {
                    state.save_service_changes(&mac, Some(service.local_port), None);
                    if saving.try_get_untracked().is_some() {
                        state.dialog.set(None);
                    }
                    state.notify("Service removed.", false);
                }
                Err(message) => {
                    if saving.try_get_untracked().is_some() {
                        error.set(Some(message));
                        saving.set(false);
                    } else {
                        state.notify(message, true);
                    }
                }
            }
        });
    };
    view! {
        <ModalHeader
            state
            title=Signal::derive(move || {
                if original.get_value().is_some() {
                    "Edit service".into()
                } else {
                    "Add service".into()
                }
            })
            subtitle="Update your service details."
            eyebrow="SERVICE"
        />
        <p class="editor-origin">
            {format!("{} · {}", machine.get_value().name, machine.get_value().ip)}
        </p>
        <form on:submit=save>
            <fieldset disabled=move || saving.get()>
                <div class="field">
                    <label for="service-name">"Service name"</label>
                    <input
                        id="service-name"
                        required
                        maxlength="80"
                        prop:value=move || name.get()
                        on:input=move |e| name.set(event_target_value(&e))
                    />
                </div>
                <div class="field service-icon-editor">
                    <span class="field-label">"Service icon"</span>
                    <div class="service-icon-controls">
                        <span
                            class="app-icon service-icon-preview"
                            role="img"
                            aria-label="Service icon preview"
                        >
                            {move || {
                                let mut service = original.get_value().unwrap_or_default();
                                service.protocol = protocol.get();
                                service.target_port = target.get().parse().unwrap_or(0);
                                let custom = prepared_icon
                                    .with(|icon| icon.as_ref().map(|icon| icon.preview.clone()))
                                    .or_else(|| icon_url.get());
                                let fallback = fallback_icon(service.protocol);
                                view! {
                                    <ServiceFavicon
                                        custom
                                        src=wakezilla_common::service_favicon_url(
                                            &machine.get_value().ip,
                                            service.protocol,
                                            service.target_port,
                                        )
                                        fallback
                                        known=wakezilla_common::known_service_icon(
                                            service.service_kind.as_deref(),
                                            service.target_port,
                                        )
                                    />
                                }
                            }}
                        </span>
                        <div>
                            <div class="service-icon-actions">
                                <input
                                    node_ref=file_input
                                    id="service-icon-upload"
                                    type="file"
                                    accept="image/png,image/jpeg,image/webp,image/svg+xml,image/gif,image/x-icon,image/vnd.microsoft.icon,.ico"
                                    aria-label="Upload service icon"
                                    hidden
                                    on:change=choose_icon
                                />
                                <button
                                    type="button"
                                    class="button"
                                    disabled=move || preparing.get()
                                    on:click=move |_| {
                                        if let Some(input) = file_input.get() {
                                            input.click();
                                        }
                                    }
                                >
                                    "Upload icon"
                                </button>
                                <Show when=move || {
                                    prepared_icon.with(|icon| icon.is_some())
                                        || icon_url.get().is_some()
                                }>
                                    <button
                                        type="button"
                                        class="button"
                                        disabled=move || preparing.get()
                                        on:click=move |_| {
                                            prepared_icon.set(None);
                                            icon_url.set(None);
                                            error.set(None);
                                        }
                                    >
                                        "Use automatic icon"
                                    </button>
                                </Show>
                            </div>
                            <small class="service-icon-filename" aria-live="polite">
                                {move || {
                                    if preparing.get() {
                                        "Preparing image...".into()
                                    } else {
                                        prepared_icon
                                            .with(|icon| {
                                                icon.as_ref().map(|icon| icon.filename.clone())
                                            })
                                            .unwrap_or_else(|| {
                                                if icon_url.get().is_some() {
                                                    "Custom icon".into()
                                                } else {
                                                    "Automatic icon".into()
                                                }
                                            })
                                    }
                                }}
                            </small>
                        </div>
                    </div>
                    <small>
                        "PNG, JPG, WebP, SVG, GIF or ICO. Up to 2 MB. Large images are resized."
                    </small>
                </div>
                <div class="field">
                    <label for="service-description">"Description (optional)"</label>
                    <textarea
                        id="service-description"
                        rows="3"
                        maxlength="1024"
                        prop:value=move || description.get()
                        on:input=move |e| description.set(event_target_value(&e))
                    />
                    <small>
                        {move || {
                            if protocol.get() == ServiceProtocol::Tcp {
                                "Add a description for this TCP service."
                            } else {
                                "From the site. You can edit this text."
                            }
                        }}
                    </small>
                </div>
                <div class="field">
                    <label for="service-local-port">"Local port"</label>
                    <input
                        id="service-local-port"
                        type="number"
                        required
                        min="1"
                        max="65535"
                        prop:value=move || local.get()
                        on:input=move |e| local.set(event_target_value(&e))
                    />
                    <small>"The port used to open the service through Wakezilla."</small>
                </div>
                <div class="field">
                    <label for="service-target-port">"Target port"</label>
                    <input
                        id="service-target-port"
                        type="number"
                        required
                        min="1"
                        max="65535"
                        prop:value=move || target.get()
                        on:input=move |e| target.set(event_target_value(&e))
                    />
                    <small>{format!("Target: {}", machine.get_value().ip)}</small>
                </div>
                <div class="field">
                    <label for="service-protocol">"Protocol"</label>
                    <select
                        id="service-protocol"
                        prop:value=move || protocol.get().scheme()
                        on:change=move |e| {
                            protocol
                                .set(
                                    match event_target_value(&e).as_str() {
                                        "https" => ServiceProtocol::Https,
                                        "tcp" => ServiceProtocol::Tcp,
                                        _ => ServiceProtocol::Http,
                                    },
                                )
                        }
                    >
                        <option value="http">"HTTP"</option>
                        <option value="https">"HTTPS"</option>
                        <option value="tcp">"TCP"</option>
                    </select>
                </div>
                <p class="services-empty">"The service stays on the same machine."</p>
            </fieldset>
            <ErrorMessage message=error.into() />
            <div class="modal-actions">
                <button
                    type="button"
                    class="button"
                    disabled=move || saving.get()
                    on:click=move |_| state.dialog.set(None)
                >
                    "Cancel"
                </button>
                <button
                    class="button button-primary"
                    disabled=move || saving.get() || preparing.get()
                >
                    {move || if saving.get() { "Saving..." } else { "Save service" }}
                </button>
            </div>
        </form>
        <Show when=move || original.get_value().is_some()>
            <div class="service-delete">
                <Show
                    when=move || deleting.get()
                    fallback=move || {
                        view! {
                            <button
                                class="button button-danger"
                                disabled=move || saving.get()
                                on:click=move |_| deleting.set(true)
                            >
                                "Remove service"
                            </button>
                        }
                    }
                >
                    <p>
                        "Remove this service and its port forwarding? The service on the machine will keep running."
                    </p>
                    <div class="modal-actions">
                        <button
                            class="button"
                            disabled=move || saving.get()
                            on:click=move |_| deleting.set(false)
                        >
                            "Keep service"
                        </button>
                        <button
                            class="button button-danger"
                            disabled=move || saving.get()
                            on:click=remove
                        >
                            "Remove service"
                        </button>
                    </div>
                </Show>
            </div>
        </Show>
    }
}
