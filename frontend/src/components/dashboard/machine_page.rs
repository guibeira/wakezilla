use super::{
    catalog::{MachineGlyph, ServiceCatalog},
    history::HistoryPanel,
    keep_awake::KeepAwakePanel,
    machine::MachineDialog,
    state::{DashboardRoute, DashboardState, DialogView, MachineStatus, client_ready},
    widgets::{Icon, MACHINE_TYPES},
};
use crate::{
    api::{self, KeepAwakeSource},
    models::Machine,
};
use leptos::prelude::*;

#[component]
pub fn MachinePage(state: DashboardState, mac: String, tab: String) -> impl IntoView {
    let route_mac = StoredValue::new(mac);
    let tab = StoredValue::new(tab);
    let current = Memo::new(move |_| {
        state.machines.with(|ms| {
            ms.iter()
                .find(|m| m.mac.eq_ignore_ascii_case(&route_mac.get_value()))
                .cloned()
        })
    });
    view! {
        <Show
            when=move || current.get().is_some()
            fallback=move || {
                view! {
                    <div class="glass empty-state">
                        <h1>"Machine not found"</h1>
                        <p>"It may have been removed from the dashboard."</p>
                        <button class="button" on:click=move |_| state.go(DashboardRoute::Machines)>
                            "All machines"
                        </button>
                    </div>
                }
            }
        >
            {move || {
                current
                    .get_untracked()
                    .map(|machine| view! { <MachineDashboard state machine current tab /> })
            }}
        </Show>
    }
}

#[component]
fn MachineDashboard(
    state: DashboardState,
    machine: Machine,
    current: Memo<Option<Machine>>,
    tab: StoredValue<String>,
) -> impl IntoView {
    let mac = StoredValue::new(machine.mac.clone());
    let route = move |tab: &str| DashboardRoute::Machine {
        mac: mac.get_value(),
        tab: tab.into(),
    };
    let machine_name = move || {
        current
            .get()
            .map(|machine| machine.name)
            .unwrap_or_default()
    };
    let machine_details = move || {
        current.with(|machine| {
            let Some(machine) = machine else {
                return String::new();
            };
            let kind = MACHINE_TYPES
                .iter()
                .find(|(kind, _, _)| *kind == machine.machine_type)
                .map_or("Machine", |(_, _, label)| *label);
            format!("{kind} · {}", machine.ip)
        })
    };
    let power_pending = move || {
        state
            .pending
            .with(|pending| pending.contains_key(&mac.get_value()))
    };
    let shutdown_target = Memo::new(move |_| {
        current.with(|machine| {
            machine
                .as_ref()
                .filter(|machine| machine.can_be_turned_off)
                .map(|machine| {
                    (
                        machine.mac.clone(),
                        machine.ip.clone(),
                        machine.turn_off_port,
                    )
                })
        })
    });
    let shutdown_setup = LocalResource::new(move || {
        let target = shutdown_target.get();
        let revision = state.shutdown_setup_epoch.get();
        async move {
            let ready = match &target {
                Some((mac, _, _)) => api::get_shutdown_setup(mac)
                    .await
                    .map(|setup| client_ready(setup.status))
                    .map_err(|_| ()),
                None => Ok(false),
            };
            (target, revision, ready)
        }
    });
    let shutdown_readiness = move || {
        let target = shutdown_target.get();
        if target.is_none() {
            return Some(Ok(false));
        }
        let revision = state.shutdown_setup_epoch.get();
        shutdown_setup
            .map(|(loaded_target, loaded_revision, ready)| {
                (*loaded_target == target && *loaded_revision == revision).then_some(*ready)
            })
            .flatten()
    };
    let power_disabled = move || {
        power_pending()
            || (state.status(&mac.get_value()) == MachineStatus::Online
                && shutdown_readiness().is_none())
    };
    let power_label = move || {
        if power_pending() {
            "Please wait..."
        } else if state.status(&mac.get_value()) != MachineStatus::Online {
            "Wake machine"
        } else {
            match shutdown_readiness() {
                Some(Ok(true)) => "Shut down",
                Some(Ok(false)) => "Set up client",
                Some(Err(())) => "Retry client status",
                None => "Checking client...",
            }
        }
    };
    let on_power = move |_| {
        let Some(machine) = current.get_untracked() else {
            return;
        };
        if state.status(&machine.mac) != MachineStatus::Online {
            state.wake(machine);
        } else {
            match shutdown_readiness() {
                Some(Ok(true)) => state.dialog.set(Some(DialogView::Shutdown {
                    machine: Box::new(machine),
                })),
                Some(Ok(false)) => state.go(route("settings")),
                Some(Err(())) => state.shutdown_setup_epoch.update(|epoch| *epoch += 1),
                None => {}
            }
        }
    };

    const TABS: [(&str, &str, &str); 4] = [
        ("services", "Services", "grid"),
        ("activity", "Activity", "activity"),
        ("keep-awake", "Keep awake", "coffee"),
        ("settings", "Settings", "sliders"),
    ];
    let on_tab_key = move |position: usize, event: web_sys::KeyboardEvent| {
        let next = match event.key().as_str() {
            "ArrowRight" => (position + 1) % TABS.len(),
            "ArrowLeft" => (position + TABS.len() - 1) % TABS.len(),
            "Home" => 0,
            "End" => TABS.len() - 1,
            _ => return,
        };
        event.prevent_default();
        state.go(route(TABS[next].0));
        super::browser::focus_machine_tab();
    };
    let tabs = TABS
        .into_iter()
        .enumerate()
        .map(|(position, (value, label, icon))| {
            let active = tab.with_value(|tab| tab == value);
            let href = route(value).path();
            let open_tab = move |event: web_sys::MouseEvent| {
                if event.button() != 0
                    || event.ctrl_key()
                    || event.meta_key()
                    || event.shift_key()
                    || event.alt_key()
                {
                    return;
                }
                event.prevent_default();
                state.go(route(value));
            };
            view! {
                <a
                    href=href
                    class:active=active
                    aria-current=active.then_some("page")
                    on:click=open_tab
                    on:keydown=move |event| on_tab_key(position, event)
                >
                    <Icon name=icon />
                    {label}
                </a>
            }
        })
        .collect_view();

    let panel = tab.with_value(|tab| match tab.as_str() {
        "activity" => view! {
            <section class="machine-activity">
                <div class="section-heading">
                    <div>
                        <h1>"Machine activity"</h1>
                        <p>"Visits to services saved on this machine."</p>
                    </div>
                </div>
                <HistoryPanel
                    mac=mac.get_value()
                    show_back=false
                    sync_service_query=true
                    on_back=Callback::new(move |()| state.go(route("services")))
                />
            </section>
        }
        .into_any(),
        "keep-awake" => view! {
            <section class="machine-keep-awake">
                <div class="section-heading">
                    <div>
                        <h1>"Keep awake"</h1>
                        <p>
                            {move || {
                                format!(
                                    "{} stays on while its work is not finished.",
                                    machine_name(),
                                )
                            }}
                        </p>
                    </div>
                </div>
                <KeepAwakePanel
                    source=KeepAwakeSource::Proxy {
                        mac: mac.get_value(),
                    }
                    view=RwSignal::new(None)
                    machine=Signal::derive(machine_name)
                    dashboard=state
                />
            </section>
        }
        .into_any(),
        "settings" => view! {
            <section class="machine-settings">
                <div class="section-heading">
                    <div>
                        <h1>"Machine settings"</h1>
                        <p>"Edit the machine details and preferences."</p>
                    </div>
                </div>
                <MachineDialog state initial=machine creating=false embedded=true />
            </section>
        }
        .into_any(),
        _ => view! { <ServiceCatalog state mac=mac.get_value() /> }.into_any(),
    });

    view! {
        <section class="machine-dashboard">
            <nav class="breadcrumbs" aria-label="Breadcrumb">
                <button on:click=move |_| state.go(DashboardRoute::Machines)>
                    <Icon name="arrow" />
                    "Machines"
                </button>
                <Icon name="chevron" />
                <span>{machine_name}</span>
            </nav>

            <header class="machine-page-header">
                <MachineGlyph state mac=mac.get_value() large=true />
                <div>
                    <h1>{machine_name}</h1>
                    <p>{machine_details}</p>
                </div>
                <button class="button machine-power" disabled=power_disabled on:click=on_power>
                    <Icon name="power" />
                    {power_label}
                </button>
            </header>

            <nav class="machine-page-tabs" aria-label="Machine sections">
                {tabs}
            </nav>

            {panel}
        </section>
    }
}

#[component]
pub fn MachineList(state: DashboardState) -> impl IntoView {
    let query = RwSignal::new(String::new());
    let filter = RwSignal::new("all");
    let count = move |status| {
        state
            .machines
            .with(|ms| ms.iter().filter(|m| state.status(&m.mac) == status).count())
    };
    let visible = Memo::new(move |_| {
        let q = query.get().trim().to_lowercase();
        state
            .machines
            .get()
            .into_iter()
            .filter(|m| {
                let matches = match filter.get() {
                    "online" => state.status(&m.mac) == MachineStatus::Online,
                    "unreachable" => state.status(&m.mac) == MachineStatus::Unreachable,
                    _ => true,
                };
                matches
                    && (q.is_empty() || format!("{} {}", m.name, m.ip).to_lowercase().contains(&q))
            })
            .collect::<Vec<_>>()
    });
    view! {
        <section class="all-machines">
            <div class="section-heading">
                <div>
                    <h1>"All machines"</h1>
                    <p>"Your machines and their connection status."</p>
                </div>
                <button class="button button-primary" on:click=move |_| state.add_machine()>
                    <Icon name="plus" />
                    "Add machine"
                </button>
            </div>
            <div class="machine-statistics">
                <div class="glass">
                    <span>"Total machines"</span>
                    <strong>{move || state.machines.get().len()}</strong>
                </div>
                <div class="glass">
                    <span>"Online"</span>
                    <strong>{move || count(MachineStatus::Online)}</strong>
                </div>
                <div class="glass">
                    <span>"Unreachable"</span>
                    <strong>{move || count(MachineStatus::Unreachable)}</strong>
                </div>
            </div>
            <div class="catalog-toolbar">
                <label class="search-field">
                    <Icon name="search" />
                    <input
                        aria-label="Filter machines"
                        placeholder="Filter by machine or IP"
                        type="search"
                        prop:value=move || query.get()
                        on:input=move |e| query.set(event_target_value(&e))
                    />
                </label>
                <select
                    aria-label="Machine status"
                    prop:value=move || filter.get()
                    on:change=move |e| {
                        filter
                            .set(
                                match event_target_value(&e).as_str() {
                                    "online" => "online",
                                    "unreachable" => "unreachable",
                                    _ => "all",
                                },
                            )
                    }
                >
                    <option value="all">"All statuses"</option>
                    <option value="online">"Online"</option>
                    <option value="unreachable">"Unreachable"</option>
                </select>
            </div>
            <div class="machine-list-scroll">
                <div class="machine-grid">
                    <For
                        each=move || visible.get()
                        key=|m| format!("{}-{}-{}-{}", m.mac, m.name, m.ip, m.port_forwards.len())
                        children=move |m| view! { <MachineSummary state machine=m /> }
                    />
                </div>
                <Show when=move || visible.get().is_empty()>
                    <div class="glass empty-state">
                        <Icon name="server" />
                        <h2>
                            {move || {
                                if state.machines.get().is_empty() {
                                    "No machines yet"
                                } else {
                                    "No matching machines"
                                }
                            }}
                        </h2>
                        <p>
                            {move || {
                                if state.machines.get().is_empty() {
                                    "Add a machine to connect your services."
                                } else {
                                    "Try another name, IP address or status."
                                }
                            }}
                        </p>
                        <button
                            class="button button-primary"
                            on:click=move |_| {
                                if state.machines.get_untracked().is_empty() {
                                    state.add_machine();
                                } else {
                                    query.set(String::new());
                                    filter.set("all");
                                }
                            }
                        >
                            {move || {
                                if state.machines.get().is_empty() {
                                    "Add machine"
                                } else {
                                    "Clear filters"
                                }
                            }}
                        </button>
                    </div>
                </Show>
            </div>
        </section>
    }
}

#[component]
fn MachineSummary(state: DashboardState, machine: Machine) -> impl IntoView {
    let machine = StoredValue::new(machine);
    view! {
        <article class="glass machine-summary">
            <button
                class="machine-summary-link"
                aria-label=format!("Open {}", machine.get_value().name)
                on:click=move |_| state.open(machine.get_value(), false)
            >
                <MachineGlyph state mac=machine.get_value().mac large=true />
                <h2>{machine.get_value().name}</h2>
                <code>{machine.get_value().ip}</code>
                <p>{format!("{} services", machine.get_value().port_forwards.len())}</p>
                <span>"Open dashboard"<Icon name="arrow" /></span>
            </button>
        </article>
    }
}
