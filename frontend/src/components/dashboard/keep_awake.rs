//! The keep-awake settings of one machine, for the dashboard and for the machine's own page.

mod editor;

use super::{
    state::{DashboardRoute, DashboardState},
    widgets::{ErrorMessage, Icon, Menu, Modal, dismiss_menu},
};
use crate::api::{self, KeepAwakeSource};
use editor::ProcessEditor;
use leptos::prelude::*;
use std::future::Future;
use wakezilla_common::{
    AwakeState, Hold, HoldSource, KeepAwakeError, KeepAwakeErrorCode, KeepAwakeView,
    MAX_GRACE_MINUTES, NewHold, ProcessRule, RuleStatus, UpdateKeepAwake,
};

const REFRESH_MS: u32 = 5000;

/// Unsaved text in "Before shutdown".
#[derive(Clone)]
struct Draft {
    /// The rules on the screen when the user started to edit.
    base: UpdateKeepAwake,
    minutes: Option<String>,
    locks: Option<bool>,
}

#[derive(Clone, Copy)]
struct KeepAwake {
    source: StoredValue<KeepAwakeSource>,
    owner: StoredValue<Option<Owner>>,
    view: RwSignal<Option<KeepAwakeView>>,
    failure: RwSignal<Option<KeepAwakeError>>,
    misses: StoredValue<u32>,
    epoch: StoredValue<u64>,
    draft: RwSignal<Option<Draft>>,
    notice: RwSignal<Option<String>>,
}

impl KeepAwake {
    fn new(source: KeepAwakeSource, view: RwSignal<Option<KeepAwakeView>>) -> Self {
        Self {
            source: StoredValue::new(source),
            owner: StoredValue::new(Owner::current()),
            view,
            failure: RwSignal::new(None),
            misses: StoredValue::new(0),
            epoch: StoredValue::new(0),
            draft: RwSignal::new(None),
            notice: RwSignal::new(None),
        }
    }

    /// Runs until the panel leaves the page, also when a dialog or a row started it.
    fn spawn(self, future: impl Future<Output = ()> + 'static) {
        if let Some(owner) = self.owner.get_value() {
            owner.with(|| leptos::task::spawn_local_scoped_with_cancellation(future));
        }
    }

    fn show(self, view: KeepAwakeView) {
        self.misses.set_value(0);
        self.failure.set(None);
        self.view.set(Some(view));
    }

    async fn refresh(self) {
        let epoch = self.epoch.get_value();
        let result = api::get_keep_awake(&self.source.get_value()).await;
        // A change that ended in the meantime has newer data.
        if self.epoch.get_value() != epoch {
            return;
        }
        match result {
            Ok(view) => self.show(view),
            Err(error) => {
                self.misses.update_value(|misses| *misses += 1);
                // One lost answer is not enough to hide the settings.
                if self.view.with_untracked(Option::is_none) || self.misses.get_value() > 1 {
                    self.failure.set(Some(error));
                }
            }
        }
    }

    /// The rules on the screen, ready to change and save.
    fn rules(self) -> UpdateKeepAwake {
        let view = self.view.get_untracked().unwrap_or_default();
        UpdateKeepAwake {
            revision: view.revision,
            rules: view.rules,
        }
    }

    /// Saves changed `rules()`. After `StaleRevision`, `rules()` has the new ones.
    async fn save(self, update: UpdateKeepAwake) -> Result<(), KeepAwakeError> {
        update.rules.validate().map_err(|message| KeepAwakeError {
            message,
            code: None,
        })?;
        let result = api::save_keep_awake(&self.source.get_value(), &update).await;
        self.epoch.update_value(|epoch| *epoch += 1);
        match result {
            Ok(view) => self.show(view),
            Err(mut error) => {
                if error.code != Some(KeepAwakeErrorCode::StaleRevision) {
                    return Err(error);
                }
                self.refresh().await;
                if !already_saved(&self.rules(), &update) {
                    error.message =
                        "The rules changed on another screen. Check them and try again.".into();
                    return Err(error);
                }
            }
        }
        // A save from this screen must not make its own unsaved text look outdated.
        self.draft.update(|draft| {
            if let Some(draft) = draft
                && draft.base.revision == update.revision
            {
                draft.base = self.rules();
            }
        });
        Ok(())
    }

    fn change_holds(self, change: impl Future<Output = Result<(), KeepAwakeError>> + 'static) {
        self.notice.set(None);
        self.spawn(async move {
            let result = change.await;
            self.epoch.update_value(|epoch| *epoch += 1);
            self.refresh().await;
            self.notice.set(result.err().map(|error| error.message));
        });
    }

    fn edit_draft(self, change: impl FnOnce(&mut Draft)) {
        self.draft.update(|draft| {
            change(draft.get_or_insert_with(|| Draft {
                base: self.rules(),
                minutes: None,
                locks: None,
            }))
        });
    }
}

/// The machine has the rules of this update from a try whose answer was lost.
fn already_saved(current: &UpdateKeepAwake, update: &UpdateKeepAwake) -> bool {
    current.revision != update.revision && current.rules == update.rules
}

/// A hidden page waits until the user comes back.
async fn next_refresh() {
    loop {
        gloo_timers::future::TimeoutFuture::new(REFRESH_MS).await;
        if !document().hidden() {
            return;
        }
    }
}

/// Rounds up, so a time that still runs never reads as zero.
fn duration(secs: u64) -> String {
    let minutes = secs.div_ceil(60).max(1);
    match (minutes / 60, minutes % 60) {
        (0, minutes) => format!("{minutes} min"),
        (hours, 0) => format!("{hours} h"),
        (hours, minutes) => format!("{hours} h {minutes} min"),
    }
}

/// What keeps the machine on, by the names that the lists below use.
fn active_work(view: &KeepAwakeView) -> Vec<&str> {
    let rules = view
        .rules
        .process
        .iter()
        .zip(&view.rule_status)
        .filter(|(_, status)| status.active)
        .map(|(rule, _)| rule.name.as_str());
    let holds = view.holds.iter().map(|hold| match hold.source {
        HoldSource::Cli => hold.reason.as_str(),
        HoldSource::KeepOn => "a set time",
    });
    let locks = view
        .system_locks
        .iter()
        .filter(|_| view.rules.respect_system_locks)
        .map(String::as_str);
    rules.chain(holds).chain(locks).collect()
}

fn headline(view: &KeepAwakeView, machine: &str) -> (String, String) {
    let wait = view.rules.grace_minutes;
    match view.state {
        _ if view.file_error.is_some() => (
            format!("{machine} stays on until the file is correct"),
            "It cannot know which work to wait for.".into(),
        ),
        AwakeState::Busy => {
            let work = active_work(view);
            let title = match work.as_slice() {
                [] => return ("Staying awake".into(), view.reasons.join(", ")),
                [only] => format!("Staying awake for {only}"),
                [first, others @ ..] => {
                    format!("Staying awake for {first} and {} more", others.len())
                }
            };
            let end = if work.len() > 1 {
                "all of them end"
            } else {
                "the work ends"
            };
            let detail = if wait == 0 {
                format!("Shutdown is possible when {end}.")
            } else {
                format!("The {wait}-minute wait starts when {end}.")
            };
            (title, detail)
        }
        AwakeState::Grace => (
            "The work ended".into(),
            format!(
                "Shutdown is possible in {}.",
                duration(view.grace_remaining_secs.unwrap_or_default())
            ),
        ),
        AwakeState::Idle => (
            format!("Nothing keeps {machine} on"),
            "It can shut down when nobody uses it.".into(),
        ),
    }
}

fn rule_detail(rule: &ProcessRule) -> String {
    let mut detail = match rule.min_io_kbps {
        Some(limit) => format!("Disk above {limit} KB/s"),
        None => "While it is running".into(),
    };
    if let Some(args) = &rule.args_contains {
        detail += &format!(", with {args}");
    }
    detail
}

fn rule_badge(rule: &ProcessRule, status: &RuleStatus) -> String {
    match (rule.min_io_kbps, status.io_kbps) {
        _ if !status.running => "Not running".into(),
        (None, _) => "Running".into(),
        (Some(_), Some(io)) => format!("{io} KB/s"),
        (Some(_), None) => "Measuring...".into(),
    }
}

fn hold_detail(hold: &Hold) -> String {
    let left = hold
        .remaining_secs
        .map(|secs| format!("{} left", duration(secs)));
    match (hold.pid, left) {
        (Some(pid), None) => format!("PID {pid}, until it ends"),
        (Some(pid), Some(left)) => format!("PID {pid}, {left}"),
        (None, left) => left.unwrap_or_default(),
    }
}

/// Focuses a heading after the element that had the focus left the page.
fn focus_heading(heading: NodeRef<leptos::html::H2>) {
    request_animation_frame(move || {
        if let Some(element) = heading.get_untracked() {
            let _ = element.focus();
        }
    });
}

#[component]
pub fn KeepAwakePanel(
    source: KeepAwakeSource,
    /// The caller owns the data, because the machine's own page shows its host name.
    view: RwSignal<Option<KeepAwakeView>>,
    machine: Signal<String>,
    #[prop(optional)] dashboard: Option<DashboardState>,
) -> impl IntoView {
    let wake_target = match &source {
        KeepAwakeSource::Proxy { mac } => dashboard.map(|dashboard| (dashboard, mac.clone())),
        KeepAwakeSource::Local => None,
    };
    let wake_target = StoredValue::new(wake_target);
    let state = KeepAwake::new(source, view);
    let editing = RwSignal::new(None::<Option<ProcessRule>>);
    let processes = NodeRef::<leptos::html::H2>::new();
    let failure = Memo::new(move |_| state.failure.get());
    let loaded = Memo::new(move |_| state.view.with(Option::is_some));
    state.spawn(async move {
        loop {
            state.refresh().await;
            next_refresh().await;
        }
    });
    view! {
        <div class="keep-awake">
            {move || {
                if let Some(error) = failure.get() {
                    view! { <Failure state error machine dashboard=wake_target.get_value() /> }
                        .into_any()
                } else if loaded.get() {
                    view! { <Settings state machine editing processes /> }.into_any()
                } else {
                    view! {
                        <p class="loading-state" role="status">
                            "Loading keep awake..."
                        </p>
                    }
                        .into_any()
                }
            }}
            <Modal
                open=Signal::derive(move || editing.with(Option::is_some))
                view="service"
                on_close=Callback::new(move |()| editing.set(None))
            >
                {move || {
                    editing
                        .get()
                        .map(|original| {
                            view! {
                                <ProcessEditor
                                    state
                                    machine
                                    original
                                    on_close=Callback::new(move |()| editing.set(None))
                                    on_saved=Callback::new(move |()| {
                                        editing.set(None);
                                        focus_heading(processes);
                                    })
                                />
                            }
                        })
                }}
            </Modal>
        </div>
    }
}

#[component]
fn Settings(
    state: KeepAwake,
    machine: Signal<String>,
    editing: RwSignal<Option<Option<ProcessRule>>>,
    processes: NodeRef<leptos::html::H2>,
) -> impl IntoView {
    let current = move || state.view.get().unwrap_or_default();
    let headline = Memo::new(move |_| headline(&current(), &machine.get()));
    let idle = Memo::new(move |_| current().state == AwakeState::Idle);
    let file_error = Memo::new(move |_| current().file_error);
    let locked = Signal::derive(move || file_error.with(Option::is_some));
    let rules = Memo::new(move |_| current().rules.process);
    let holds = Memo::new(move |_| current().holds);
    let temporary = NodeRef::<leptos::html::H2>::new();
    let removing = RwSignal::new(false);
    let remove = Callback::new(move |rule: ProcessRule| {
        if removing.get_untracked() {
            return;
        }
        let mut update = state.rules();
        let Some(position) = update.rules.process.iter().position(|r| *r == rule) else {
            return;
        };
        update.rules.process.remove(position);
        removing.set(true);
        state.notice.set(None);
        state.spawn(async move {
            match state.save(update).await {
                Ok(()) => focus_heading(processes),
                Err(error) => state.notice.set(Some(error.message)),
            }
            removing.try_set(false);
        });
    });
    let release = Callback::new(move |id: u64| {
        state.change_holds(async move {
            api::release_hold(&state.source.get_value(), id).await?;
            focus_heading(temporary);
            Ok(())
        });
    });
    view! {
        <Show when=move || locked.get()>
            <div class="form-error keep-awake-wide" role="alert">
                <strong>"Wakezilla cannot use keep-awake.toml"</strong>
                <p>{file_error}</p>
                <p>
                    {move || {
                        format!(
                            "Correct the file on {}, then restart the Wakezilla client there.",
                            machine.get(),
                        )
                    }}
                </p>
            </div>
        </Show>
        <section class="glass keep-awake-state" class:awake=move || !idle.get()>
            <Icon name="coffee" />
            <div role="status">
                <h2>{move || headline.get().0}</h2>
                <p>{move || headline.get().1}</p>
            </div>
            <KeepOnMenu state />
        </section>
        <Show when=move || state.notice.with(Option::is_some)>
            <div class="keep-awake-wide">
                <ErrorMessage message=state.notice.into() />
            </div>
        </Show>
        <section class="glass keep-awake-card">
            <div class="keep-awake-heading">
                <div>
                    <h2 node_ref=processes tabindex="-1">
                        "Processes"
                    </h2>
                    <p>"One working process is enough to keep it on."</p>
                </div>
                <button
                    class="button button-primary"
                    disabled=move || locked.get()
                    on:click=move |_| editing.set(Some(None))
                >
                    <Icon name="plus" />
                    "Add process"
                </button>
            </div>
            <ul class="keep-awake-rows">
                <For
                    each=move || rules.get().into_iter().enumerate()
                    key=|(index, rule)| {
                        (*index, rule.name.clone(), rule.args_contains.clone(), rule.min_io_kbps)
                    }
                    children=move |(index, rule)| {
                        view! {
                            <RuleRow
                                state
                                index
                                rule
                                on_edit=Callback::new(move |rule| editing.set(Some(Some(rule))))
                                on_remove=remove
                            />
                        }
                    }
                />
            </ul>
            <Show when=move || rules.with(Vec::is_empty)>
                <p class="keep-awake-empty">
                    {move || {
                        if locked.get() {
                            "The processes show here when the file is correct."
                        } else {
                            "No processes yet. Add a program that must finish its work."
                        }
                    }}
                </p>
            </Show>
        </section>
        <BeforeShutdown state locked />
        <section class="glass keep-awake-card keep-awake-wide">
            <div class="keep-awake-heading">
                <div>
                    <h2 node_ref=temporary tabindex="-1">
                        "Temporary"
                    </h2>
                    <p>"Each one ends with its process or its time."</p>
                </div>
            </div>
            <ul class="keep-awake-rows">
                <For
                    each=move || holds.get()
                    key=|hold| hold.id
                    children=move |hold| view! { <HoldRow holds hold on_release=release /> }
                />
            </ul>
            <Show when=move || holds.with(Vec::is_empty)>
                <p class="keep-awake-empty">
                    "Nothing now. Use \"Keep on for...\", or run wakezilla hold on the machine."
                </p>
            </Show>
        </section>
    }
}

#[component]
fn KeepOnMenu(state: KeepAwake) -> impl IntoView {
    let menu = NodeRef::<leptos::html::Details>::new();
    let keep_on = move |hours: u64| {
        dismiss_menu(menu);
        state.change_holds(async move {
            let hold = NewHold {
                reason: "Keep on".into(),
                source: HoldSource::KeepOn,
                pid: None,
                ttl_secs: Some(hours * 60 * 60),
            };
            api::create_hold(&state.source.get_value(), &hold).await
        });
    };
    view! {
        <Menu class="keep-on-menu" menu>
            <summary class="button">
                <Icon name="clock" />
                "Keep on for..."
            </summary>
            <div class="keep-on-options">
                {[(1, "1 hour"), (2, "2 hours"), (4, "4 hours")]
                    .map(|(hours, label)| {
                        view! {
                            <button type="button" on:click=move |_| keep_on(hours)>
                                {label}
                            </button>
                        }
                    })
                    .collect_view()}
            </div>
        </Menu>
    }
}

#[component]
fn Badge(#[prop(into)] active: Signal<bool>, #[prop(into)] text: Signal<String>) -> impl IntoView {
    view! {
        <span class="discovery-badge keep-awake-badge" class:positive=active>
            <span class=move || {
                if active.get() { "status-dot green" } else { "status-dot muted" }
            }></span>
            {text}
        </span>
    }
}

#[component]
fn RuleRow(
    state: KeepAwake,
    index: usize,
    rule: ProcessRule,
    on_edit: Callback<ProcessRule>,
    on_remove: Callback<ProcessRule>,
) -> impl IntoView {
    let status = Memo::new(move |_| {
        state.view.with(|view| {
            view.as_ref()
                .and_then(|view| view.rule_status.get(index).cloned())
                .unwrap_or_default()
        })
    });
    let label = match &rule.args_contains {
        Some(args) => format!("{} with {args}", rule.name),
        None => rule.name.clone(),
    };
    let rule = StoredValue::new(rule);
    view! {
        <li class="keep-awake-row" class:active=move || status.get().active>
            <Icon name="window" />
            <div>
                <code>{rule.get_value().name}</code>
                <p>{rule_detail(&rule.get_value())}</p>
            </div>
            <Badge
                active=Signal::derive(move || status.get().active)
                text=Signal::derive(move || rule.with_value(|rule| rule_badge(rule, &status.get())))
            />
            <span class="keep-awake-actions">
                <button
                    class="icon-button"
                    aria-label=format!("Edit {label}")
                    on:click=move |_| on_edit.run(rule.get_value())
                >
                    <Icon name="pencil" />
                </button>
                <button
                    class="icon-button"
                    aria-label=format!("Remove {label}")
                    on:click=move |_| on_remove.run(rule.get_value())
                >
                    <Icon name="close" />
                </button>
            </span>
        </li>
    }
}

#[component]
fn HoldRow(holds: Memo<Vec<Hold>>, hold: Hold, on_release: Callback<u64>) -> impl IntoView {
    let id = hold.id;
    let has_process = hold.pid.is_some();
    let detail = move || {
        holds.with(|holds| {
            holds
                .iter()
                .find(|hold| hold.id == id)
                .map(hold_detail)
                .unwrap_or_default()
        })
    };
    view! {
        <li class="keep-awake-row active">
            <Icon name=if has_process { "terminal" } else { "clock" } />
            <div>
                <code>{hold.reason.clone()}</code>
                <p>{detail}</p>
            </div>
            {has_process.then(|| view! { <Badge active=Signal::stored(true) text="Running" /> })}
            <button
                class="button"
                aria-label=format!("Release {}", hold.reason)
                on:click=move |_| on_release.run(id)
            >
                "Release"
            </button>
        </li>
    }
}

#[component]
fn BeforeShutdown(state: KeepAwake, locked: Signal<bool>) -> impl IntoView {
    let view = move || state.view.get().unwrap_or_default();
    // Keeps its value while the user types, because a write changes the text in a number field.
    let minutes = Memo::new(move |shown: Option<&String>| {
        let typed = state
            .draft
            .with(|draft| draft.as_ref().and_then(|draft| draft.minutes.clone()));
        match typed {
            Some(typed) => shown.cloned().unwrap_or(typed),
            None => view().rules.grace_minutes.to_string(),
        }
    });
    let respect_locks = Memo::new(move |_| {
        state
            .draft
            .with(|draft| draft.as_ref().and_then(|draft| draft.locks))
            .unwrap_or_else(|| view().rules.respect_system_locks)
    });
    let locks_supported = Memo::new(move |_| view().system_locks_supported);
    let locks = Memo::new(move |_| view().system_locks);
    let saving = RwSignal::new(false);
    let error = RwSignal::new(None::<String>);
    let feedback = RwSignal::new("");
    let edit = move |change: Box<dyn FnOnce(&mut Draft)>| {
        feedback.set("");
        state.edit_draft(change);
    };
    let save = move |event: web_sys::SubmitEvent| {
        event.prevent_default();
        if saving.get_untracked() {
            return;
        }
        let mut update = state.rules();
        if let Some(draft) = state.draft.get_untracked() {
            update = draft.base;
            if let Some(minutes) = draft.minutes {
                let Ok(wait) = minutes.trim().parse() else {
                    error.set(Some(format!(
                        "Enter the wait in minutes, from 0 to {MAX_GRACE_MINUTES}."
                    )));
                    return;
                };
                update.rules.grace_minutes = wait;
            }
            if let Some(locks) = draft.locks {
                update.rules.respect_system_locks = locks;
            }
        }
        saving.set(true);
        error.set(None);
        feedback.set("");
        state.spawn(async move {
            let result = state.save(update).await;
            match result {
                Ok(()) => {
                    state.draft.set(None);
                    feedback.try_set("Changes saved.");
                }
                Err(failed) => {
                    if failed.code == Some(KeepAwakeErrorCode::StaleRevision) {
                        state.edit_draft(|draft| draft.base = state.rules());
                    }
                    error.try_set(Some(failed.message));
                }
            }
            saving.try_set(false);
        });
    };
    view! {
        <form class="glass keep-awake-card" on:submit=save>
            <h2>"Before shutdown"</h2>
            <fieldset disabled=move || saving.get() || locked.get()>
                <div class="field">
                    <label for="keep-awake-wait">"Wait after work ends (minutes)"</label>
                    <input
                        id="keep-awake-wait"
                        type="number"
                        min="0"
                        max=MAX_GRACE_MINUTES
                        step="1"
                        required
                        prop:value=minutes
                        on:input=move |event| {
                            let value = event_target_value(&event);
                            edit(Box::new(|draft| draft.minutes = Some(value)));
                        }
                    />
                </div>
                <Show when=move || locks_supported.get()>
                    <label class="checkbox-field">
                        <input
                            type="checkbox"
                            prop:checked=respect_locks
                            on:change=move |event| {
                                let value = event_target_checked(&event);
                                edit(Box::new(move |draft| draft.locks = Some(value)));
                            }
                        />
                        "Respect system locks"
                    </label>
                    <p class="keep-awake-help">
                        "Also wait for programs that ask the system to stay on."
                    </p>
                    <Show when=move || !locks.with(Vec::is_empty)>
                        <p class="keep-awake-help">
                            {move || format!("Now: {}", locks.get().join(", "))}
                        </p>
                    </Show>
                </Show>
                <button type="submit" class="button button-primary">
                    <Icon name="check" />
                    {move || if saving.get() { "Saving..." } else { "Save changes" }}
                </button>
            </fieldset>
            <ErrorMessage message=error.into() />
            <p class="edit-feedback" role="status">
                {feedback}
            </p>
        </form>
    }
}

/// Shown in place of the settings when the machine gives none.
#[component]
fn Failure(
    state: KeepAwake,
    error: KeepAwakeError,
    machine: Signal<String>,
    /// The dashboard and the MAC address, for the actions that only the dashboard has.
    dashboard: Option<(DashboardState, String)>,
) -> impl IntoView {
    let name = machine.get_untracked();
    let (icon, title, text) = match error.code {
        Some(KeepAwakeErrorCode::Unreachable) => (
            "moon",
            format!("{name} is off"),
            format!(
                "Its keep-awake settings are stored on {name}. Wake it to see or change them."
            ),
        ),
        Some(KeepAwakeErrorCode::OutdatedClient) => (
            "refresh",
            format!("Update Wakezilla on {name}"),
            format!(
                "Its client is older than keep awake. Install the current version on {name}, and the settings show here."
            ),
        ),
        Some(KeepAwakeErrorCode::KeyMissing) => (
            "lock",
            "Set up the client first".into(),
            format!("{name} shares its settings only with a dashboard that has its key."),
        ),
        Some(KeepAwakeErrorCode::KeyRejected) => (
            "lock",
            format!("{name} refused the key"),
            "The key or the clock is different on the two computers. Check the date and time, or set up the client again.".into(),
        ),
        _ => ("info", "Could not load keep awake".into(), error.message),
    };
    let action = match (error.code, dashboard) {
        (Some(KeepAwakeErrorCode::Unreachable), Some((dashboard, mac))) => {
            let mac = StoredValue::new(mac);
            let pending = move || {
                dashboard
                    .pending
                    .with(|pending| mac.with_value(|mac| pending.contains_key(mac)))
            };
            let wake = move |_| {
                let machine = dashboard.machines.with_untracked(|machines| {
                    machines
                        .iter()
                        .find(|machine| mac.with_value(|mac| machine.mac == *mac))
                        .cloned()
                });
                if let Some(machine) = machine {
                    dashboard.wake(machine);
                }
            };
            view! {
                <button class="button button-primary" disabled=pending on:click=wake>
                    <Icon name="power" />
                    {move || if pending() { "Please wait..." } else { "Wake machine" }}
                </button>
            }
            .into_any()
        }
        (
            Some(KeepAwakeErrorCode::KeyMissing | KeepAwakeErrorCode::KeyRejected),
            Some((dashboard, mac)),
        ) => view! {
            <button
                class="button button-primary"
                on:click=move |_| {
                    dashboard
                        .go(DashboardRoute::Machine {
                            mac: mac.clone(),
                            tab: "settings".into(),
                        })
                }
            >
                "Set up client"
            </button>
        }
        .into_any(),
        _ => view! {
            <button class="button" on:click=move |_| state.spawn(state.refresh())>
                "Try again"
            </button>
        }
        .into_any(),
    };
    view! {
        <div class="glass empty-state keep-awake-wide">
            <Icon name=icon />
            <h2>{title}</h2>
            <p>{text}</p>
            {action}
        </div>
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use wakezilla_common::KeepAwakeRules;

    fn rule(name: &str) -> ProcessRule {
        ProcessRule {
            name: name.into(),
            ..Default::default()
        }
    }

    fn hold(source: HoldSource, pid: Option<u32>, remaining_secs: Option<u64>) -> Hold {
        Hold {
            id: 1,
            reason: "ffmpeg".into(),
            source,
            pid,
            remaining_secs,
        }
    }

    fn busy() -> KeepAwakeView {
        KeepAwakeView {
            state: AwakeState::Busy,
            rules: KeepAwakeRules {
                process: vec![rule("rsync"), rule("qbittorrent")],
                ..Default::default()
            },
            rule_status: vec![
                RuleStatus::default(),
                RuleStatus {
                    running: true,
                    active: true,
                    io_kbps: Some(504),
                },
            ],
            ..Default::default()
        }
    }

    #[test]
    fn the_headline_names_only_active_work() {
        let mut view = busy();
        assert_eq!(headline(&view, "NAS").0, "Staying awake for qbittorrent");
        view.system_locks = vec!["apt".into()];
        view.holds = vec![hold(HoldSource::KeepOn, None, Some(60))];
        assert_eq!(
            headline(&view, "NAS").0,
            "Staying awake for qbittorrent and 2 more"
        );
        view.rules.respect_system_locks = false;
        view.rule_status.clear();
        assert_eq!(headline(&view, "NAS").0, "Staying awake for a set time");
    }

    #[test]
    fn the_headline_shows_reasons_that_no_list_has() {
        let view = KeepAwakeView {
            state: AwakeState::Busy,
            reasons: vec!["something new".into()],
            ..Default::default()
        };
        assert_eq!(headline(&view, "NAS").1, "something new");
    }

    #[test]
    fn a_wait_of_zero_minutes_is_not_announced() {
        let mut view = busy();
        view.rules.grace_minutes = 0;
        assert_eq!(
            headline(&view, "NAS").1,
            "Shutdown is possible when the work ends."
        );
    }

    #[test]
    fn a_save_with_a_lost_answer_is_not_a_change_on_another_screen() {
        let update = |revision: &str, process| UpdateKeepAwake {
            revision: revision.into(),
            rules: KeepAwakeRules {
                process,
                ..Default::default()
            },
        };
        let sent = update("a", vec![rule("rsync")]);
        assert!(already_saved(&update("b", vec![rule("rsync")]), &sent));
        assert!(!already_saved(&update("b", vec![rule("dockerd")]), &sent));
        // The refresh failed, so these rules are not from the machine.
        assert!(!already_saved(&sent, &sent));
    }

    #[test]
    fn times_round_up() {
        assert_eq!(duration(0), "1 min");
        assert_eq!(duration(61), "2 min");
        assert_eq!(duration(7199), "2 h");
        assert_eq!(duration(4800), "1 h 20 min");
    }

    #[test]
    fn a_disk_rule_shows_its_current_use() {
        let disk = ProcessRule {
            min_io_kbps: Some(50),
            args_contains: Some("backup.py".into()),
            ..rule("python3")
        };
        assert_eq!(rule_detail(&disk), "Disk above 50 KB/s, with backup.py");
        let mut status = RuleStatus {
            running: true,
            ..Default::default()
        };
        assert_eq!(rule_badge(&disk, &status), "Measuring...");
        status.io_kbps = Some(3);
        assert_eq!(rule_badge(&disk, &status), "3 KB/s");
        assert_eq!(rule_badge(&rule("rsync"), &status), "Running");
        assert_eq!(rule_badge(&disk, &RuleStatus::default()), "Not running");
    }

    #[test]
    fn a_hold_says_when_it_ends() {
        let detail = |pid, secs| hold_detail(&hold(HoldSource::Cli, pid, secs));
        assert_eq!(detail(Some(1234), None), "PID 1234, until it ends");
        assert_eq!(detail(None, Some(4800)), "1 h 20 min left");
        assert_eq!(detail(Some(7), Some(60)), "PID 7, 1 min left");
    }
}
