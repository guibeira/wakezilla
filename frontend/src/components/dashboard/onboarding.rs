use super::{
    new_machine,
    setup::SetupPanel,
    state::{DashboardRoute, DashboardState, RegistrationStage},
    widgets::{ErrorMessage, Icon, MACHINE_TYPES, parse_type, type_value},
};
use crate::{
    api,
    models::{
        DiscoveredMachine, Machine, NetworkInterface, UpdateMachinePayload,
        group_discovered_machines, validate_machine_form,
    },
};
use leptos::prelude::*;
use wakezilla_common::OnboardingAction;

#[component]
pub fn Registration(state: DashboardState) -> impl IntoView {
    let busy = RwSignal::new(false);
    let error = RwSignal::new(None);
    let completion_failed = RwSignal::new(false);
    let completed = RwSignal::new(false);
    let verified = RwSignal::new(false);
    let skip = Callback::new(move |()| {
        if busy.get_untracked() {
            return;
        }
        busy.set(true);
        error.set(None);
        let epoch = state.onboarding_epoch.get_untracked();
        state.spawn(async move {
            match api::change_onboarding(&OnboardingAction::Skip).await {
                Ok(progress) => {
                    if state.onboarding_epoch.get_untracked() == epoch {
                        state.set_onboarding(progress);
                    }
                    if busy.try_get_untracked().is_some() {
                        state.registration.set(None);
                    }
                }
                Err(message) => {
                    if error.try_get_untracked().is_some() {
                        error.set(Some(message));
                    }
                }
            }
            if busy.try_get_untracked().is_some() {
                busy.set(false);
            }
        });
    });
    let complete = Callback::new(move |()| {
        verified.set(true);
        if busy.get_untracked() || completed.get_untracked() {
            return;
        }
        busy.set(true);
        error.set(None);
        completion_failed.set(false);
        let submitted_machine = state.draft_machine.get_untracked();
        let epoch = state.onboarding_epoch.get_untracked();
        state.spawn(async move {
            match api::change_onboarding(&OnboardingAction::Complete {
                mac: submitted_machine.mac.clone(),
            })
            .await
            {
                Ok(progress) => {
                    if state.onboarding_epoch.get_untracked() == epoch {
                        state.set_onboarding(progress);
                    }
                    if completed.try_get_untracked().is_some() {
                        completed.set(true);
                        state.draft_machine.set(submitted_machine);
                        state.registration.set(Some(RegistrationStage::Success));
                    }
                }
                Err(message) => {
                    if error.try_get_untracked().is_some() {
                        completion_failed.set(true);
                        error.set(Some(message));
                    }
                }
            }
            if busy.try_get_untracked().is_some() {
                busy.set(false);
            }
        });
    });
    view! {
        <main class="onboarding" lang="en">
            <div class="onboarding-top">
                <a href="https://wakezilla.dev" target="_blank" rel="noopener noreferrer">
                    <Icon name="info" />
                    "Need help?"
                </a>
            </div>
            <ErrorMessage message=error.into() />
            {move || match state.registration.get().unwrap_or(RegistrationStage::Welcome) {
                RegistrationStage::Welcome => {
                    view! {
                        <section class="welcome-layout">
                            <div class="welcome-copy">
                                <p class="eyebrow">"YOUR FIRST WAKEZILLA"</p>
                                <img
                                    class="welcome-mobile-mascot"
                                    src="/images/wakezilla.png"
                                    alt="Wakezilla mascot"
                                />
                                <h1>"Your space starts"<br />"with one machine."</h1>
                                <p>
                                    "Bring your services and machines together in your own space."
                                </p>
                                <div class="welcome-actions">
                                    <button
                                        class="button button-primary"
                                        disabled=move || busy.get()
                                        on:click=move |_| {
                                            state.registration.set(Some(RegistrationStage::Choose))
                                        }
                                    >
                                        <Icon name="arrow" />
                                        "Set up my first machine"
                                    </button>
                                    <button
                                        class="button button-quiet"
                                        disabled=move || busy.get()
                                        on:click=move |_| skip.run(())
                                    >
                                        "Skip for now"
                                    </button>
                                </div>
                                <small>"Connect your machine first. Then find its services."</small>
                            </div>
                            <div class="glass welcome-illustration">
                                <img src="/images/wakezilla.png" alt="Wakezilla mascot" />
                                <h2>"Hello. Ready to connect your network?"</h2>
                                <div class="connection-diagram">
                                    <span>
                                        <Icon name="globe" />
                                        "Wakezilla"
                                    </span>
                                    <span class="connection-line"></span>
                                    <span>
                                        <Icon name="server" />
                                        "Machine"
                                    </span>
                                </div>
                                <p>"Your first connection appears here."</p>
                            </div>
                        </section>
                        <ol class="glass welcome-steps">
                            <li>
                                <span>"1"</span>
                                <div>
                                    <h3>"Choose a machine"</h3>
                                    <p>"Find it on the network or enter its details."</p>
                                </div>
                            </li>
                            <li>
                                <span>"2"</span>
                                <div>
                                    <h3>"Install the client"</h3>
                                    <p>"Run two commands on the machine."</p>
                                </div>
                            </li>
                            <li>
                                <span>"3"</span>
                                <div>
                                    <h3>"Confirm the connection"</h3>
                                    <p>"Ready to discover your services."</p>
                                </div>
                            </li>
                        </ol>
                    }
                        .into_any()
                }
                RegistrationStage::Choose => {
                    view! {
                        <ChooseMachine
                            state
                            busy=Signal::derive(move || busy.get())
                            on_cancel=skip
                        />
                    }
                        .into_any()
                }
                RegistrationStage::Identity => view! { <MachineIdentity state /> }.into_any(),
                RegistrationStage::Install => {
                    verified.set(false);
                    completed.set(false);
                    completion_failed.set(false);
                    let machine = state.draft_machine.get_untracked();
                    view! {
                        <section class="onboarding-content install-content">
                            <h1>{format!("Install the client on {}.", machine.name)}</h1>
                            <p class="section-intro">
                                "The client connects this machine to Wakezilla. Run these commands on the selected machine."
                            </p>
                            <SetupPanel
                                state
                                machine
                                busy=Signal::derive(move || busy.get())
                                on_back=Callback::new(move |()| {
                                    state.registration.set(Some(RegistrationStage::Identity))
                                })
                                on_verified=complete
                                on_later=Callback::new(move |()| {
                                    if verified.get_untracked() {
                                        complete.run(());
                                    } else {
                                        skip.run(());
                                    }
                                })
                            />
                            <Show when=move || completion_failed.get()>
                                <button
                                    class="button button-primary"
                                    disabled=move || busy.get()
                                    on:click=move |_| complete.run(())
                                >
                                    "Retry setup completion"
                                </button>
                            </Show>
                        </section>
                    }
                        .into_any()
                }
                RegistrationStage::Resume => {
                    view! {
                        <section class="onboarding-content resume-content">
                            <p class="eyebrow">"CONTINUE SETUP"</p>
                            <h1>
                                {move || format!("{} is saved.", state.draft_machine.get().name)}
                            </h1>
                            <p>"Pick up where you left off to finish the connection."</p>
                            <div class="glass resume-machine">
                                <Icon name="server" />
                                <strong>{move || state.draft_machine.get().name}</strong>
                                <code>{move || state.draft_machine.get().ip}</code>
                                <span>"Install and connect the client to continue."</span>
                            </div>
                            <div class="modal-actions">
                                <button
                                    class="button"
                                    disabled=move || busy.get()
                                    on:click=move |_| {
                                        state.registration.set(Some(RegistrationStage::Identity))
                                    }
                                >
                                    "Review machine details"
                                </button>
                                <button
                                    class="button button-primary"
                                    disabled=move || busy.get()
                                    on:click=move |_| {
                                        state.registration.set(Some(RegistrationStage::Install))
                                    }
                                >
                                    "Continue setup"
                                    <Icon name="arrow" />
                                </button>
                            </div>
                            <button
                                class="button button-quiet"
                                disabled=move || busy.get()
                                on:click=move |_| skip.run(())
                            >
                                "Continue later"
                            </button>
                        </section>
                    }
                        .into_any()
                }
                RegistrationStage::Success => {
                    view! {
                        <section class="onboarding-content connection-success">
                            <span class="success-mark">
                                <Icon name="check" />
                            </span>
                            <p class="eyebrow">"YOUR FIRST CONNECTION IS READY"</p>
                            <h1>
                                {move || {
                                    format!("{} is connected.", state.draft_machine.get().name)
                                }}
                            </h1>
                            <p>
                                "Your client is authenticated. Find the services running on this machine."
                            </p>
                            <button
                                class="button button-primary"
                                on:click=move |_| {
                                    state.open_services(state.draft_machine.get_untracked())
                                }
                            >
                                <Icon name="search" />
                                "Find services"
                            </button>
                            <button
                                class="button button-quiet"
                                on:click=move |_| {
                                    state
                                        .go(DashboardRoute::Machine {
                                            mac: state.draft_machine.get_untracked().mac,
                                            tab: "services".into(),
                                        })
                                }
                            >
                                "Open machine dashboard"
                                <Icon name="arrow" />
                            </button>
                        </section>
                    }
                        .into_any()
                }
            }}
            <p class="onboarding-footnote">"Your setup is saved as you continue."</p>
        </main>
    }
}

fn device_label(group: &DiscoveredMachine, machines: &[Machine]) -> (String, Option<String>, bool) {
    let device = &group.primary;
    let saved = machines
        .iter()
        .find(|machine| machine.mac.eq_ignore_ascii_case(&device.mac));
    let name = device.hostname.as_deref().or_else(|| {
        saved
            .filter(|machine| group.ips().any(|ip| ip == &machine.ip))
            .map(|machine| machine.name.as_str())
    });
    let vendor = device.vendor.as_deref();
    let title = name.or(vendor).unwrap_or("Name unavailable").to_owned();
    let detail = vendor.map(|vendor| match name {
        Some(_) => format!("MAC vendor · {vendor}"),
        None => "MAC vendor".to_owned(),
    });
    (title, detail, saved.is_some())
}

#[component]
fn ChooseMachine(
    state: DashboardState,
    busy: Signal<bool>,
    on_cancel: Callback<()>,
) -> impl IntoView {
    let interfaces = RwSignal::new(Vec::<NetworkInterface>::new());
    let interface = RwSignal::new(String::new());
    let devices = RwSignal::new(Vec::<DiscoveredMachine>::new());
    let scanning = RwSignal::new(false);
    let searched = RwSignal::new(false);
    let error = RwSignal::new(None);
    leptos::task::spawn_local_scoped_with_cancellation(async move {
        match api::fetch_interfaces().await {
            Ok(values) => interfaces.set(values),
            Err(message) => error.set(Some(message)),
        }
    });
    view! {
        <section class="onboarding-content choose-machine">
            <p class="eyebrow">"YOUR MACHINE"</p>
            <h1>"Choose a machine to connect."</h1>
            <p class="section-intro">
                "Find it on your local network or enter its details manually."
            </p>
            <div class="glass registration-search">
                <div class="field">
                    <label for="register-interface">"Network interface"</label>
                    <select
                        id="register-interface"
                        disabled=move || scanning.get() || busy.get()
                        prop:value=move || interface.get()
                        on:change=move |e| interface.set(event_target_value(&e))
                    >
                        <option value="">"Automatic selection"</option>
                        {move || {
                            interfaces
                                .get()
                                .into_iter()
                                .map(|i| {
                                    view! {
                                        <option value=i
                                            .name
                                            .clone()>{format!("{} · {}", i.name, i.ip)}</option>
                                    }
                                })
                                .collect_view()
                        }}
                    </select>
                </div>
                <button
                    class="button button-primary"
                    disabled=move || scanning.get() || busy.get()
                    on:click=move |_| {
                        scanning.set(true);
                        error.set(None);
                        devices.set(vec![]);
                        leptos::task::spawn_local_scoped_with_cancellation(async move {
                            match api::fetch_scan_network(interface.get_untracked()).await {
                                Ok(values) => devices.set(group_discovered_machines(values)),
                                Err(message) => error.set(Some(message)),
                            };
                            scanning.set(false);
                            searched.set(true);
                        });
                    }
                >
                    <Icon name="scan" />
                    {move || if scanning.get() { "Searching..." } else { "Find machines" }}
                </button>
            </div>
            <ErrorMessage message=error.into() />
            <Show when=move || scanning.get()>
                <p role="status">"Searching your local network..."</p>
            </Show>
            <Show when=move || {
                searched.get() && !scanning.get() && devices.get().is_empty()
                    && error.get().is_none()
            }>
                <div class="glass registration-empty">
                    <h2>"No machines found"</h2>
                    <p>"Try another interface or add the machine manually."</p>
                </div>
            </Show>
            <div class="registration-devices">
                {move || {
                    devices
                        .get()
                        .into_iter()
                        .map(|group| {
                            let (name, vendor, added) = state
                                .machines
                                .with(|machines| device_label(&group, machines));
                            view! { <DiscoveredMachineCard group name vendor added state busy /> }
                        })
                        .collect_view()
                }}
            </div>
            <div class="modal-actions">
                <button
                    class="button"
                    disabled=move || busy.get()
                    on:click=move |_| on_cancel.run(())
                >
                    "Continue later"
                </button>
                <button
                    class="button"
                    disabled=move || busy.get()
                    on:click=move |_| {
                        state.draft_machine.set(new_machine());
                        state.registration.set(Some(RegistrationStage::Identity));
                    }
                >
                    <Icon name="plus" />
                    "Add manually"
                </button>
            </div>
        </section>
    }
}

#[component]
fn DiscoveredMachineCard(
    group: DiscoveredMachine,
    name: String,
    vendor: Option<String>,
    added: bool,
    state: DashboardState,
    busy: Signal<bool>,
) -> impl IntoView {
    let selected_ip = RwSignal::new(group.primary.ip.clone());
    let addresses = if group.other_ips.is_empty() {
        view! { <code>{group.primary.ip.clone()}</code> }.into_any()
    } else {
        let radio_group = format!("scan-ip-{}", group.primary.mac);
        view! {
            <fieldset class="scan-addresses" disabled=added>
                <legend class="sr-only">"IP address for registration"</legend>
                {group
                    .ips()
                    .enumerate()
                    .map(|(index, ip)| {
                        let first = index == 0;
                        view! {
                            <label>
                                <input
                                    type="radio"
                                    name=radio_group.clone()
                                    value=ip.clone()
                                    checked=first
                                    on:change=move |event| {
                                        selected_ip.set(event_target_value(&event))
                                    }
                                />
                                <span>{format!("IP {}", index + 1)}</span>
                                <code>{ip.clone()}</code>
                            </label>
                        }
                    })
                    .collect_view()}
            </fieldset>
        }
        .into_any()
    };
    view! {
        <div class="glass discover-card">
            <Icon name="server" />
            <div>
                <strong>{name}</strong>
                {vendor.map(|text| view! { <small>{text}</small> })}
                {addresses}
                <small>{group.primary.mac.clone()}</small>
            </div>
            <button
                class="button"
                disabled=move || added || busy.get()
                on:click=move |_| {
                    let mut machine = new_machine();
                    machine.name = group.primary.hostname.clone().unwrap_or_default();
                    machine.ip = selected_ip.get_untracked();
                    machine.mac = group.primary.mac.clone();
                    state.draft_machine.set(machine);
                    state.registration.set(Some(RegistrationStage::Identity));
                }
            >
                {if added { "Already added" } else { "Choose machine" }}
            </button>
        </div>
    }
}

#[component]
fn MachineIdentity(state: DashboardState) -> impl IntoView {
    let draft = state.draft_machine;
    let original_mac = StoredValue::new(state.machines.with_untracked(|ms| {
        ms.iter()
            .find(|m| m.mac == draft.get_untracked().mac)
            .map(|m| m.mac.clone())
    }));
    let busy = RwSignal::new(false);
    let error = RwSignal::new(None);
    let save = move |event: web_sys::SubmitEvent| {
        event.prevent_default();
        if busy.get_untracked() {
            return;
        }
        let mut machine = draft.get_untracked();
        machine.mac = machine.mac.trim().replace('-', ":").to_uppercase();
        machine.name = machine.name.trim().to_owned();
        machine.ip = machine.ip.trim().to_owned();
        if !validate_machine_form(&machine).is_empty() {
            error.set(Some("Check the name, IPv4 address and MAC address.".into()));
            return;
        }
        busy.set(true);
        error.set(None);
        let previous_mac = original_mac.get_value();
        state.registration_save_id.update(|id| *id += 1);
        let save_id = state.registration_save_id.get_untracked();
        let write_lock = state.machine_write_lock(previous_mac.as_deref().unwrap_or(&machine.mac));
        state.spawn(async move {
            let write_guard = write_lock.lock_owned().await;
            let existing = state.machines.with_untracked(|ms| {
                ms.iter()
                    .find(|m| Some(&m.mac) == previous_mac.as_ref())
                    .cloned()
            });
            let result = async {
                if let Some(current) = existing {
                    let payload = UpdateMachinePayload {
                        machine_type: Some(machine.machine_type),
                        mac: machine.mac.clone(),
                        ip: machine.ip.clone(),
                        name: machine.name.clone(),
                        description: machine.description.clone(),
                        turn_off_port: machine.turn_off_port,
                        can_be_turned_off: machine.can_be_turned_off,
                        inactivity_period: Some(current.inactivity_period),
                        port_forwards: None,
                    };
                    api::update_machine(&current.mac, &payload).await?;
                    machine.port_forwards = state
                        .machines
                        .with_untracked(|machines| {
                            machines
                                .iter()
                                .find(|m| m.mac == current.mac)
                                .map(|m| m.port_forwards.clone())
                        })
                        .unwrap_or(current.port_forwards);
                    state.saved(&current.mac, machine.clone(), false);
                    drop(write_guard);
                    if original_mac.try_get_value().is_none()
                        || state.registration_save_id.get_untracked() != save_id
                    {
                        return Ok(None);
                    }
                    original_mac.set_value(Some(machine.mac.clone()));
                    state.draft_machine.set(machine.clone());

                    let epoch = state.onboarding_epoch.get_untracked();
                    let mut progress = api::change_onboarding(&OnboardingAction::Resume {
                        mac: machine.mac.clone(),
                    })
                    .await?;
                    if state.onboarding_epoch.get_untracked() != epoch
                        || state.registration_save_id.get_untracked() != save_id
                    {
                        return Ok(None);
                    }
                    let latest_machine = state.machines.with_untracked(|machines| {
                        machines
                            .iter()
                            .find(|saved| saved.mac == machine.mac)
                            .cloned()
                    });
                    let Some(latest_machine) = latest_machine else {
                        return Ok(None);
                    };
                    // Settings and service writes can finish while Resume is pending.
                    if let Some(pending) = &mut progress.pending_machine
                        && pending.mac == latest_machine.mac
                    {
                        *pending = latest_machine.clone();
                    }
                    state.set_onboarding(progress);
                    Ok(Some(latest_machine))
                } else {
                    let saved = api::register_client(&machine).await?;
                    let exists = state.machines.with_untracked(|machines| {
                        machines
                            .iter()
                            .any(|machine| machine.mac == saved.machine.mac)
                    });
                    state.saved(&saved.machine.mac, saved.machine.clone(), !exists);
                    if state.registration_save_id.get_untracked() != save_id {
                        return Ok(None);
                    }
                    state.set_onboarding(saved.onboarding);
                    Ok(Some(saved.machine))
                }
            }
            .await;
            match result {
                Ok(Some(machine)) if busy.try_get_untracked().is_some() => {
                    state.draft_machine.set(machine);
                    state.registration.set(Some(RegistrationStage::Install));
                }
                Ok(_) => {
                    if busy.try_get_untracked().is_some() {
                        busy.set(false);
                    }
                }
                Err(message) => {
                    if busy.try_get_untracked().is_some() {
                        error.set(Some(message));
                        busy.set(false);
                    } else {
                        state.notify(message, true);
                    }
                }
            }
        });
    };
    view! {
        <section class="onboarding-content identity-content">
            <ol class="registration-progress">
                <li class="current">"1 · Your machine"</li>
                <li>"2 · Client"</li>
                <li>"3 · Connection"</li>
            </ol>
            <h1>"Confirm your machine details."</h1>
            <p class="section-intro">"Save the machine to prepare client installation."</p>
            <form class="glass identity-form" on:submit=save>
                <fieldset disabled=move || busy.get()>
                    <h2>"Machine details"</h2>
                    <div class="field-grid">
                        <div class="field">
                            <label for="register-name">"Machine name"</label>
                            <input
                                id="register-name"
                                required
                                maxlength="80"
                                prop:value=move || draft.get().name
                                on:input=move |e| draft.update(|m| m.name = event_target_value(&e))
                            />
                        </div>
                        <div class="field">
                            <label for="register-type">"Machine type"</label>
                            <select
                                id="register-type"
                                prop:value=move || type_value(draft.get().machine_type)
                                on:change=move |e| {
                                    draft
                                        .update(|m| {
                                            m.machine_type = parse_type(&event_target_value(&e));
                                        })
                                }
                            >
                                {MACHINE_TYPES
                                    .into_iter()
                                    .map(|(_, v, l)| view! { <option value=v>{l}</option> })
                                    .collect_view()}
                            </select>
                        </div>
                        <div class="field">
                            <label for="register-ip">"IP address"</label>
                            <input
                                id="register-ip"
                                required
                                placeholder="192.168.1.50"
                                prop:value=move || draft.get().ip
                                on:input=move |e| draft.update(|m| m.ip = event_target_value(&e))
                            />
                        </div>
                        <div class="field">
                            <label for="register-mac">"MAC address"</label>
                            <input
                                id="register-mac"
                                required
                                pattern="([0-9a-fA-F]{2}[:-]){5}[0-9a-fA-F]{2}"
                                placeholder="AA:BB:CC:DD:EE:FF"
                                prop:value=move || draft.get().mac
                                on:input=move |e| draft.update(|m| m.mac = event_target_value(&e))
                            />
                        </div>
                    </div>
                    <details class="advanced-settings">
                        <summary>"Client connection"</summary>
                        <div class="field">
                            <label for="register-client-port">"Client port"</label>
                            <input
                                id="register-client-port"
                                type="number"
                                min="1"
                                max="65535"
                                required
                                prop:value=move || {
                                    draft.get().turn_off_port.unwrap_or(3001).to_string()
                                }
                                on:input=move |e| {
                                    draft
                                        .update(|m| {
                                            m.turn_off_port = event_target_value(&e).parse().ok();
                                        })
                                }
                            />
                            <small>
                                "Default: 3001. Use the port that the client will listen on."
                            </small>
                        </div>
                    </details>
                    <p class="form-help">
                        "The IP locates the machine. The MAC allows Wake-on-LAN."
                    </p>
                    <p class="form-help">"Change these details and power preferences later."</p>
                    <ErrorMessage message=error.into() />
                    <div class="modal-actions">
                        <button
                            type="button"
                            class="button"
                            on:click=move |_| {
                                state.registration.set(Some(RegistrationStage::Choose))
                            }
                        >
                            "Back"
                        </button>
                        <button class="button button-primary">
                            {move || {
                                if busy.get() { "Saving..." } else { "Save and install client" }
                            }}<Icon name="arrow" />
                        </button>
                    </div>
                </fieldset>
            </form>
        </section>
    }
}
