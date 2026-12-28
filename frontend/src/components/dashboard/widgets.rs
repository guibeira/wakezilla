use super::{
    browser,
    state::{DashboardState, MachineStatus},
};
use crate::models::MachineType;
use leptos::prelude::*;
use wasm_bindgen::JsCast;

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
    let on_close = Callback::new(move |()| state.dialog.set(None));
    view! { <DialogHeader title subtitle=subtitle eyebrow on_close /> }
}
#[component]
pub fn DialogHeader(
    title: Signal<String>,
    #[prop(into)] subtitle: Signal<String>,
    eyebrow: &'static str,
    on_close: Callback<()>,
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
                on:click=move |_| on_close.run(())
            >
                <Icon name="close" />
            </button>
        </div>
    }
}
/// A modal window. The element with the id `modal-title` names it.
#[component]
pub fn Modal(
    #[prop(into)] open: Signal<bool>,
    #[prop(into)] view: Signal<&'static str>,
    on_close: Callback<()>,
    children: ChildrenFn,
) -> impl IntoView {
    let dialog = NodeRef::<leptos::html::Dialog>::new();
    let pressed_outside = StoredValue::new(false);
    // The target is the window itself only outside its content.
    let is_outside = |event: &web_sys::MouseEvent| {
        event
            .target()
            .is_some_and(|target| target.has_type::<web_sys::HtmlDialogElement>())
    };
    Effect::new(move |_| {
        let open = open.get();
        if let Some(element) = dialog.get() {
            if open && !element.open() {
                let _ = element.show_modal();
                browser::focus_dialog();
            } else if !open && element.open() {
                element.close();
            }
        }
    });
    view! {
        <dialog
            node_ref=dialog
            aria-labelledby="modal-title"
            data-view=view
            on:cancel=move |e: web_sys::Event| {
                e.prevent_default();
                on_close.run(());
            }
            // This event comes late. The user can open the window again before it.
            on:close=move |_| {
                if dialog.get_untracked().is_some_and(|dialog| !dialog.open()) {
                    on_close.run(());
                }
            }
            on:mousedown=move |event| pressed_outside.set_value(is_outside(&event))
            // A text selection that ends outside also makes a click there.
            on:click=move |event| {
                if pressed_outside.get_value() && is_outside(&event) {
                    on_close.run(());
                }
            }
        >
            <Show when=move || open.get()>
                <div id="modal-content">{children()}</div>
            </Show>
        </dialog>
    }
}
/// Closes a `Menu` and gives the focus back to its button.
pub fn dismiss_menu(menu: NodeRef<leptos::html::Details>) {
    let Some(element) = menu.get_untracked() else {
        return;
    };
    let _ = element.remove_attribute("open");
    if let Ok(Some(summary)) = element.query_selector("summary")
        && let Ok(summary) = summary.dyn_into::<web_sys::HtmlElement>()
    {
        let _ = summary.focus();
    }
}
/// A `<details>` that closes on Escape, on a click outside and when the focus leaves.
#[component]
pub fn Menu(
    class: &'static str,
    menu: NodeRef<leptos::html::Details>,
    children: Children,
) -> impl IntoView {
    let close_unless_inside = move |target: Option<web_sys::EventTarget>| {
        if let Some(element) = menu.get_untracked()
            && let Some(target) = target.and_then(|target| target.dyn_into::<web_sys::Node>().ok())
            && !element.contains(Some(&target))
        {
            let _ = element.remove_attribute("open");
        }
    };
    let outside =
        leptos::leptos_dom::helpers::window_event_listener(leptos::ev::click, move |event| {
            close_unless_inside(event.target());
        });
    on_cleanup(move || outside.remove());
    view! {
        <details
            class=class
            node_ref=menu
            on:keydown=move |event: web_sys::KeyboardEvent| {
                if event.key() == "Escape"
                    && menu.get_untracked().is_some_and(|e| e.has_attribute("open"))
                {
                    event.prevent_default();
                    event.stop_propagation();
                    dismiss_menu(menu);
                }
            }
            on:focusout=move |event: web_sys::FocusEvent| {
                close_unless_inside(event.related_target());
            }
        >
            {children()}
        </details>
    }
}
/// The brand, the page's own buttons and the theme switch.
#[component]
pub fn Topbar(
    /// Where the brand goes. The machine's own page has no dashboard.
    #[prop(default = "/")]
    home: &'static str,
    #[prop(optional)] children: Option<Children>,
) -> impl IntoView {
    let light = RwSignal::new(browser::initial_theme());
    view! {
        <header class="topbar">
            <a class="brand" href=home aria-label="Wakezilla home">
                <img src="/images/wakezilla.png" alt="" width="47" height="40" />
                <span>"wakezilla"<span class="brand-period">"."</span></span>
            </a>
            <div class="topbar-actions">
                {children.map(|children| children())}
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
