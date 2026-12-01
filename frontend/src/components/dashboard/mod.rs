mod browser;
mod catalog;
mod history;
mod machine;
mod machine_page;
mod onboarding;
mod services;
mod setup;
mod state;
mod widgets;

use crate::{api, models::Machine};
use futures::{StreamExt, stream};
use leptos::prelude::*;
use state::{DashboardRoute, DashboardState, DialogView, MachineStatus, RegistrationStage};
use wasm_bindgen::JsCast;
use widgets::Icon;

pub fn new_machine() -> Machine {
    Machine {
        can_be_turned_off: true,
        turn_off_port: Some(3001),
        inactivity_period: 0,
        ..Default::default()
    }
}

#[component]
pub fn HomePage() -> impl IntoView {
    let state = DashboardState::new();
    let light = RwSignal::new(browser::initial_theme());
    let menu = RwSignal::new(false);
    let booted = RwSignal::new(false);
    let onboarding_error = RwSignal::new(None::<String>);
    let onboarding_loading = RwSignal::new(false);
    let dialog = NodeRef::<leptos::html::Dialog>::new();
    let location = leptos_router::hooks::use_location();
    let navigate = leptos_router::hooks::use_navigate();
    state
        .navigate
        .set_value(Some(Callback::new(move |url: String| {
            navigate(&url, Default::default())
        })));
    Effect::new(move |_| {
        let route = DashboardRoute::from_path(&location.pathname.get());
        if route != state.route.get_untracked() {
            state.discovery.set(None);
            if state.registration.get_untracked().is_some() {
                booted.set(true);
                state.registration.set(None);
            }
            state.dialog.set(None);
            state.route.set(route);
        }
        menu.set(false);
    });
    let load_onboarding = Callback::new(move |()| {
        if onboarding_loading.get_untracked() {
            return;
        }
        onboarding_loading.set(true);
        onboarding_error.set(None);
        let epoch = state.onboarding_epoch.get_untracked();
        state.spawn(async move {
            let result = api::get_onboarding().await;
            if state.onboarding_epoch.get_untracked() != epoch {
                // A completed user action owns the newer setup state.
                booted.set(true);
                onboarding_loading.set(false);
                return;
            }
            match result {
                Ok(progress) => {
                    if !booted.get_untracked() {
                        if state.registration.get_untracked().is_none()
                            && progress.disposition
                                == wakezilla_common::OnboardingDisposition::Welcome
                        {
                            if let Some(machine) = &progress.pending_machine {
                                state.draft_machine.set(machine.clone());
                                state.registration.set(Some(if progress.pending_registered {
                                    RegistrationStage::Resume
                                } else {
                                    RegistrationStage::Identity
                                }));
                            } else {
                                state.registration.set(Some(RegistrationStage::Welcome));
                            }
                        }
                        booted.set(true);
                    }
                    state.set_onboarding(progress);
                }
                Err(message) => onboarding_error.set(Some(message)),
            }
            onboarding_loading.set(false);
        });
    });
    load_onboarding.run(());
    Effect::new(move |_| {
        state.refresh.get();
        state.loading.set(true);
        state.error.set(None);
        state.spawn(async move {
            match api::fetch_machines().await {
                Ok(machines) => state.machines.set(machines),
                Err(message) => state.error.set(Some(message)),
            }
            state.loading.set(false);
        });
    });
    state.spawn(async move {
        loop {
            let epoch = state.status_epoch.get_untracked();
            let statuses = stream::iter(state.machines.get_untracked().into_iter().map(
                |m| async move {
                    let status = match api::get_machine_status(&m.mac).await {
                        Ok(true) => MachineStatus::Online,
                        Ok(false) => MachineStatus::Unreachable,
                        Err(_) => MachineStatus::Error,
                    };
                    (m.mac, status)
                },
            ))
            .buffer_unordered(8)
            .collect::<Vec<_>>()
            .await;
            if epoch == state.status_epoch.get_untracked() {
                state.statuses.set(statuses.into_iter().collect());
            }
            gloo_timers::future::TimeoutFuture::new(5000).await;
        }
    });
    Effect::new(move |_| {
        let open = state.dialog.get().is_some();
        if let Some(element) = dialog.get() {
            if open && !element.open() {
                let _ = element.show_modal();
                browser::focus_dialog();
            } else if !open && element.open() {
                element.close();
            }
        }
    });
    let resume = move || {
        if let Some(progress) = state.onboarding.get_untracked()
            && let Some(machine) = progress.pending_machine
        {
            state.draft_machine.set(machine);
            state.registration.set(Some(if progress.pending_registered {
                RegistrationStage::Resume
            } else {
                RegistrationStage::Identity
            }));
        }
    };
    view! {
        <div class="landscape" aria-hidden="true"></div>
        <div
            class="app-shell dashboard-v2"
            data-onboarding-loading=move || onboarding_loading.get().to_string()
            data-pending-machine=move || {
                state
                    .onboarding
                    .get()
                    .and_then(|progress| progress.pending_machine.map(|machine| machine.mac))
                    .unwrap_or_default()
            }
            class:setup-active=move || state.registration.get().is_some()
            on:keydown=move |e: web_sys::KeyboardEvent| {
                if e.key() == "Escape" {
                    menu.set(false);
                }
            }
        >
            <header class="topbar">
                <a class="brand" href="/" aria-label="Wakezilla home">
                    <img src="/images/wakezilla.png" alt="" width="47" height="40" />
                    <span>"wakezilla"<span class="brand-period">"."</span></span>
                </a>
                <div class="topbar-actions">
                    <Show when=move || state.registration.get().is_none()>
                        <button
                            class="icon-button mobile-menu-toggle"
                            aria-label="Open navigation"
                            aria-expanded=move || menu.get().to_string()
                            on:click=move |_| menu.update(|m| *m = !*m)
                        >
                            <Icon name="list" />
                        </button>
                    </Show>
                    <button
                        class="icon-button"
                        id="theme-toggle"
                        aria-label="Light theme"
                        aria-pressed=move || light.get().to_string()
                        title=move || if light.get() { "Use dark theme" } else { "Use light theme" }
                        on:click=move |_| {
                            light.update(|v| *v = !*v);
                            browser::apply_theme(light.get_untracked());
                        }
                    >
                        {move || view! { <Icon name=if light.get() { "moon" } else { "sun" } /> }}
                    </button>
                </div>
            </header>
            <Show
                when=move || !state.loading.get() && state.error.get().is_none()
                fallback=move || {
                    view! {
                        <main class="startup-state">
                            <Show
                                when=move || state.loading.get()
                                fallback=move || {
                                    view! {
                                        <div class="glass empty-state" role="alert">
                                            <h1>"Could not load Wakezilla"</h1>
                                            <p>{move || state.error.get()}</p>
                                            <button
                                                class="button"
                                                on:click=move |_| state.refresh.update(|v| *v += 1)
                                            >
                                                "Try again"
                                            </button>
                                        </div>
                                    }
                                }
                            >
                                <p role="status">"Loading your space..."</p>
                            </Show>
                        </main>
                    }
                }
            >
                <Show
                    when=move || state.registration.get().is_none()
                    fallback=move || view! { <onboarding::Registration state /> }
                >
                    <main class="workspace">
                        <Show when=move || menu.get()>
                            <button
                                class="menu-scrim"
                                aria-label="Close navigation"
                                on:click=move |_| menu.set(false)
                            ></button>
                        </Show>
                        <aside
                            class="sidebar"
                            class:menu-open=move || menu.get()
                            aria-label="Main navigation"
                        >
                            <nav class="global-navigation">
                                <button
                                    class:active=move || {
                                        state.route.get() == DashboardRoute::Services
                                    }
                                    on:click=move |_| {
                                        menu.set(false);
                                        state.go(DashboardRoute::Services);
                                    }
                                >
                                    <Icon name="grid" />
                                    "All services"
                                </button>
                                <button
                                    class:active=move || {
                                        state.route.get() == DashboardRoute::Machines
                                    }
                                    on:click=move |_| {
                                        menu.set(false);
                                        state.go(DashboardRoute::Machines);
                                    }
                                >
                                    <Icon name="server" />
                                    "All machines"
                                </button>
                            </nav>
                            <div class="sidebar-connection">
                                <Icon name="network" />
                                <span>"Connected to Wakezilla"</span>
                            </div>
                        </aside>
                        <div class="main-content">
                            <Show when=move || onboarding_error.get().is_some()>
                                <div class="pending-setup" role="alert">
                                    <span>{move || onboarding_error.get()}</span>
                                    <button
                                        class="button"
                                        disabled=move || onboarding_loading.get()
                                        on:click=move |_| load_onboarding.run(())
                                    >
                                        "Retry setup status"
                                    </button>
                                </div>
                            </Show>
                            <Show when=move || {
                                state.onboarding.get().is_some_and(|p| p.pending_machine.is_some())
                            }>
                                <div class="pending-setup">
                                    <Icon name="terminal" />
                                    <span>"A client setup is waiting to be completed."</span>
                                    <button class="button" on:click=move |_| resume()>
                                        "Continue setup"
                                        <Icon name="arrow" />
                                    </button>
                                </div>
                            </Show>
                            <Show
                                when=move || state.discovery.get().is_none()
                                fallback=move || {
                                    state
                                        .discovery
                                        .get()
                                        .map(|machine| {
                                            view! {
                                                <services::ServicesPage state initial=machine start=true />
                                            }
                                        })
                                }
                            >
                                {move || match state.route.get() {
                                    DashboardRoute::Services => {
                                        view! { <catalog::ServiceCatalog state /> }.into_any()
                                    }
                                    DashboardRoute::Machines => {
                                        view! { <machine_page::MachineList state /> }.into_any()
                                    }
                                    DashboardRoute::Machine { mac, tab } => {
                                        view! { <machine_page::MachinePage state mac tab /> }
                                            .into_any()
                                    }
                                }}
                            </Show>
                            <footer class="footer">
                                <span>"Wakezilla · your services, within reach."</span>
                            </footer>
                        </div>
                    </main>
                </Show>
            </Show>
            <dialog
                node_ref=dialog
                aria-labelledby="modal-title"
                data-view=move || match state.dialog.get() {
                    Some(DialogView::Service { .. }) => "service",
                    _ => "detail",
                }
                on:cancel=move |e: web_sys::Event| {
                    e.prevent_default();
                    state.dialog.set(None);
                }
                on:close=move |_| state.dialog.set(None)
                on:click=move |e| {
                    if e
                        .target()
                        .is_some_and(|t| t.dyn_ref::<web_sys::HtmlDialogElement>().is_some())
                    {
                        state.dialog.set(None);
                    }
                }
            >
                <div id="modal-content">
                    {move || {
                        state
                            .dialog
                            .get()
                            .map(|v| match v {
                                DialogView::Service { machine, service } => {
                                    view! {
                                        <catalog::ServiceEditor
                                            state
                                            machine=*machine
                                            original=service
                                        />
                                    }
                                        .into_any()
                                }
                                DialogView::Shutdown { machine } => {
                                    let machine = StoredValue::new(*machine);
                                    view! {
                                        <widgets::ModalHeader
                                            state
                                            title=Signal::derive(move || {
                                                format!("Shut down {}?", machine.get_value().name)
                                            })
                                            subtitle="This machine's services will be unavailable after shutdown."
                                            eyebrow="POWER"
                                        />
                                        <div class="modal-actions">
                                            <button
                                                class="button"
                                                on:click=move |_| state.dialog.set(None)
                                            >
                                                "Cancel"
                                            </button>
                                            <button
                                                class="button button-danger"
                                                on:click=move |_| {
                                                    state.power(machine.get_value(), false);
                                                    state.dialog.set(None);
                                                }
                                            >
                                                "Shut down"
                                            </button>
                                        </div>
                                    }
                                        .into_any()
                                }
                            })
                    }}
                </div>
            </dialog>
            <div
                class="toast"
                class:visible=move || state.toast.get().is_some()
                class:error-toast=move || state.toast.get().is_some_and(|(_, e)| e)
                role="status"
                aria-live="polite"
                aria-atomic="true"
            >
                {move || state.toast.get().map(|(m, _)| m)}
            </div>
        </div>
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn new_machines_disable_automatic_shutdown() {
        assert_eq!(super::new_machine().inactivity_period, 0);
    }
}
