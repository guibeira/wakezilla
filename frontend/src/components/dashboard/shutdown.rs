use super::{
    browser,
    state::DashboardState,
    widgets::{DialogHeader, ErrorMessage, Icon},
};
use crate::{api::TurnOffError, models::Machine};
use leptos::prelude::*;

/// Longer than a double click, so its second click cannot confirm "Shut down anyway".
const CONFIRM_DELAY_MS: u32 = 1000;

#[component]
pub fn ShutdownDialog(state: DashboardState, machine: Machine) -> impl IntoView {
    let machine = StoredValue::new(machine);
    // The work that a shutdown stops, after the machine refused.
    let refusal = RwSignal::new(None::<Vec<String>>);
    let sending = RwSignal::new(false);
    let paused = RwSignal::new(false);
    let error = RwSignal::new(None::<String>);
    let busy = move || refusal.with(Option::is_some);
    let close = Callback::new(move |()| state.dialog.set(None));
    let send = move |_| {
        if sending.get_untracked() || paused.get_untracked() {
            return;
        }
        sending.set(true);
        error.set(None);
        let force = refusal.with_untracked(Option::is_some);
        state.spawn(async move {
            let machine = machine.get_value();
            let name = machine.name.clone();
            let result = state.shut_down(machine, force).await;
            if sending.try_get_untracked().is_none() {
                match result {
                    Ok(()) => {}
                    Err(TurnOffError::Busy(_)) => state.notify(
                        format!("{name} is still working, so it was not shut down."),
                        true,
                    ),
                    Err(TurnOffError::Failed(message)) => state.notify(message, true),
                }
                return;
            }
            sending.set(false);
            match result {
                Ok(()) => state.dialog.set(None),
                Err(TurnOffError::Busy(answer)) => {
                    paused.set(true);
                    refusal.set(Some(answer.reasons));
                    browser::focus_dialog();
                    gloo_timers::future::TimeoutFuture::new(CONFIRM_DELAY_MS).await;
                    paused.try_set(false);
                }
                Err(TurnOffError::Failed(message)) => error.set(Some(message)),
            }
        });
    };
    view! {
        <DialogHeader
            title=Signal::derive(move || {
                let name = machine.get_value().name;
                if busy() {
                    format!("{name} is still working")
                } else {
                    format!("Shut down {name}?")
                }
            })
            subtitle=Signal::derive(move || {
                if busy() {
                    "Shutting down now stops this work."
                } else {
                    "This machine's services will be unavailable after shutdown."
                }
                    .to_owned()
            })
            eyebrow="POWER"
            on_close=close
        />
        {move || {
            refusal
                .get()
                .map(|reasons| {
                    if reasons.is_empty() {
                        return view! {
                            <p class="about-text">"The machine did not say which work it is."</p>
                        }
                            .into_any();
                    }
                    view! {
                        <ul class="keep-awake-rows">
                            {reasons
                                .into_iter()
                                .map(|reason| {
                                    view! {
                                        <li class="keep-awake-row active">
                                            <Icon name="window" />
                                            <code>{reason}</code>
                                        </li>
                                    }
                                })
                                .collect_view()}
                        </ul>
                    }
                        .into_any()
                })
        }}
        <ErrorMessage message=error.into() />
        <div class="modal-actions">
            <button class="button" on:click=move |_| close.run(())>
                {move || {
                    if sending.get() { "Close" } else if busy() { "Keep it on" } else { "Cancel" }
                }}
            </button>
            <button
                class="button button-danger"
                disabled=move || sending.get() || paused.get()
                on:click=send
            >
                <Icon name="power" />
                {move || {
                    if sending.get() {
                        "Please wait..."
                    } else if busy() {
                        "Shut down anyway"
                    } else {
                        "Shut down"
                    }
                }}
            </button>
        </div>
    }
}
