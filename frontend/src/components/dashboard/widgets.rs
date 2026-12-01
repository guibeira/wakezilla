use super::state::{DashboardState, MachineStatus};
use crate::models::MachineType;
use leptos::prelude::*;

pub const MACHINE_TYPES: [(MachineType, &str, &str); 6] = [
    (MachineType::Server, "server", "Server"),
    (MachineType::Nas, "nas", "NAS"),
    (MachineType::Computer, "computer", "Computer"),
    (MachineType::MiniPc, "mini_pc", "Mini PC"),
    (MachineType::RaspberryPi, "raspberry_pi", "Raspberry Pi"),
    (MachineType::Notebook, "notebook", "Notebook"),
];
pub fn type_value(kind: MachineType) -> &'static str {
    MACHINE_TYPES
        .iter()
        .find(|(value, _, _)| *value == kind)
        .map(|(_, value, _)| *value)
        .unwrap_or("server")
}
pub fn parse_type(value: &str) -> MachineType {
    MACHINE_TYPES
        .iter()
        .find(|(_, key, _)| *key == value)
        .map(|(value, _, _)| *value)
        .unwrap_or_default()
}

#[component]
pub fn Icon(name: &'static str) -> impl IntoView {
    view! {
        <svg class="icon" aria-hidden="true">
            <use href=format!("#i-{name}") />
        </svg>
    }
}

#[component]
pub fn ServiceFavicon(
    src: Option<String>,
    fallback: &'static str,
    known: Option<&'static str>,
    #[prop(optional_no_strip)] custom: Option<String>,
) -> impl IntoView {
    let mut sources = custom
        .into_iter()
        .chain(src)
        .chain(known.map(str::to_owned))
        .collect::<Vec<_>>();
    sources.dedup();
    let sources = StoredValue::new(sources);
    let index = RwSignal::new(0usize);
    let current = move || sources.with_value(|sources| sources.get(index.get()).cloned());
    view! {
        <Show when=move || current().is_some() fallback=move || view! { <Icon name=fallback /> }>
            <img
                class="service-favicon"
                class:built-in=move || {
                    current().is_some_and(|url| url.starts_with("/images/services/"))
                }
                src=move || current().unwrap_or_default()
                alt=""
                loading="lazy"
                width="28"
                height="28"
                on:error=move |_| index.update(|index| *index += 1)
            />
        </Show>
    }
}

#[component]
pub fn ServiceDescription(text: Option<String>) -> impl IntoView {
    let text = text
        .filter(|text| !text.trim().is_empty())
        .unwrap_or_else(|| "No description".into());
    view! {
        <span class="service-description" title=text.clone()>
            {text.clone()}
        </span>
    }
}
#[component]
pub fn Hardware(kind: MachineType) -> impl IntoView {
    let asset = match kind {
        MachineType::Server => "server",
        MachineType::Nas => "nas",
        MachineType::Computer => "gaming",
        MachineType::MiniPc => "studio",
        MachineType::RaspberryPi => "pi",
        MachineType::Notebook => "laptop",
    };
    view! {
        <img
            class="hardware-art"
            src=format!("/images/hardware/{asset}.svg")
            alt=""
            width="80"
            height="80"
        />
    }
}
#[component]
pub fn Status(state: DashboardState, mac: String) -> impl IntoView {
    let mac = StoredValue::new(mac);
    let pending = move || {
        state
            .pending
            .with(|pending| mac.with_value(|mac| pending.get(mac).copied()))
    };
    let current = move || mac.with_value(|mac| state.status(mac));
    view! {
        <span class=move || {
            if pending().is_some() {
                "machine-status waking"
            } else if current() == MachineStatus::Online {
                "machine-status"
            } else {
                "machine-status offline"
            }
        }>
            <span class=move || {
                if current() == MachineStatus::Online {
                    "status-dot green"
                } else {
                    "status-dot muted"
                }
            }></span>
            {move || {
                pending()
                    .map(|wake| if wake { "Waking..." } else { "Shutting down..." })
                    .unwrap_or_else(|| current().label())
            }}
        </span>
    }
}
#[component]
pub fn ModalHeader(
    title: Signal<String>,
    subtitle: &'static str,
    eyebrow: &'static str,
    state: DashboardState,
) -> impl IntoView {
    view! {
        <div class="modal-header">
            <div>
                <p class="eyebrow">{eyebrow}</p>
                <h2 id="modal-title" tabindex="-1">
                    {title}
                </h2>
                <p>{subtitle}</p>
            </div>
            <button
                type="button"
                class="icon-button"
                aria-label="Close window"
                on:click=move |_| state.dialog.set(None)
            >
                <Icon name="close" />
            </button>
        </div>
    }
}
#[component]
pub fn ErrorMessage(message: Signal<Option<String>>) -> impl IntoView {
    view! {
        <Show when=move || message.get().is_some()>
            <p class="form-error" role="alert">
                {move || message.get()}
            </p>
        </Show>
    }
}
