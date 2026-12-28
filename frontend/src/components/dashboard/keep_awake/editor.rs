use super::{
    super::widgets::{DialogHeader, ErrorMessage, Icon},
    KeepAwake, next_refresh,
};
use crate::api;
use leptos::prelude::*;
use wakezilla_common::{KeepAwakeErrorCode, ProcessRule, RunningProgram};

const SHOWN_PROGRAMS: usize = 5;
const DEFAULT_LIMIT: &str = "50";
/// More than any disk can do, and small enough for the rules file.
const MAX_LIMIT: u64 = 1_000_000_000;

fn matching(programs: &[RunningProgram], query: &str) -> Vec<String> {
    let query = query.trim().to_lowercase();
    programs
        .iter()
        .filter(|program| program.name.to_lowercase().contains(&query))
        .take(SHOWN_PROGRAMS)
        .map(|program| program.name.clone())
        .collect()
}

fn caption(shown: usize, total: usize) -> String {
    match shown {
        0 => "No running program has this name. You can add it.".into(),
        _ if shown < total => {
            format!("Showing {shown} of {total} programs. Search to find the others.")
        }
        _ => format!("Showing all {total} programs."),
    }
}

/// True for a part of a program name and for different letter case. The rule needs the full name.
/// Longer than the pause before a held key repeats, so holding Enter cannot confirm a name.
const CONFIRM_DELAY_MS: f64 = 1000.0;

fn looks_incomplete(programs: &[RunningProgram], name: &str) -> bool {
    !name.is_empty()
        && !programs.iter().any(|program| program.name == name)
        && !matching(programs, name).is_empty()
}

/// New numbers in the order on the screen, so a row does not move under the pointer.
fn keep_order(shown: &[RunningProgram], mut fresh: Vec<RunningProgram>) -> Vec<RunningProgram> {
    fresh.sort_by_cached_key(|program| {
        shown
            .iter()
            .position(|old| old.name == program.name)
            .unwrap_or(usize::MAX)
    });
    fresh
}

#[component]
pub fn ProcessEditor(
    state: KeepAwake,
    machine: Signal<String>,
    /// `None` adds a process.
    original: Option<ProcessRule>,
    on_close: Callback<()>,
    on_saved: Callback<()>,
) -> impl IntoView {
    let adding = original.is_none();
    let (title, submit) = if adding {
        ("Add process", "Add process")
    } else {
        ("Edit process", "Save process")
    };
    let initial = original.clone().unwrap_or_default();
    let original = StoredValue::new(original);
    // Rules that change on another screen after this point make the save fail.
    let base = StoredValue::new(state.rules());
    let name = RwSignal::new(initial.name);
    let query = RwSignal::new(String::new());
    let by_disk = RwSignal::new(adding || initial.min_io_kbps.is_some());
    let limit = RwSignal::new(
        initial
            .min_io_kbps
            .map_or(DEFAULT_LIMIT.to_owned(), |limit| limit.to_string()),
    );
    let args = RwSignal::new(initial.args_contains.unwrap_or_default());
    let programs = RwSignal::new(None::<Vec<RunningProgram>>);
    let list_error = RwSignal::new(None::<String>);
    let list = NodeRef::<leptos::html::Div>::new();
    let name_input = NodeRef::<leptos::html::Input>::new();
    let name_warning = RwSignal::new(None::<String>);
    let last_try = StoredValue::new(0.0);
    let saving = RwSignal::new(false);
    let error = RwSignal::new(None::<String>);
    leptos::task::spawn_local_scoped_with_cancellation(async move {
        loop {
            match api::get_programs(&state.source.get_value()).await {
                Ok(fresh) => {
                    let in_use = list.get_untracked().is_some_and(|list| {
                        list.matches(":hover, :focus-within").unwrap_or_default()
                    });
                    programs.update(|programs| {
                        *programs = Some(match programs.take() {
                            Some(shown) if in_use => keep_order(&shown, fresh),
                            _ => fresh,
                        });
                    });
                    list_error.set(None);
                }
                Err(failed) => list_error.set(Some(failed.message)),
            }
            next_refresh().await;
        }
    });
    let total = Memo::new(move |_| programs.with(|programs| programs.as_ref().map(Vec::len)));
    let visible = Memo::new(move |_| {
        programs.with(|programs| matching(programs.as_deref().unwrap_or_default(), &query.get()))
    });
    let disk_use = move |name: &str| {
        programs.with(|programs| {
            programs
                .iter()
                .flatten()
                .find(|program| program.name == name)
                .map(|program| program.io_kbps)
        })
    };
    let chosen_use = move || {
        let name = name.get();
        let name = name.trim();
        match disk_use(name) {
            None => "KB/s".to_owned(),
            Some(io) if args.with(|args| args.trim().is_empty()) => {
                format!("KB/s. It is at {io} KB/s now.")
            }
            // The list has one total for each name, and the rule counts only some of them.
            Some(io) => format!("KB/s. All {name} processes together are at {io} KB/s now."),
        }
    };
    let save = move |event: web_sys::SubmitEvent| {
        event.prevent_default();
        if saving.get_untracked() {
            return;
        }
        let min_io_kbps = if by_disk.get_untracked() {
            let limit = limit.get_untracked().trim().parse().ok();
            if !limit.is_some_and(|limit| (1..=MAX_LIMIT).contains(&limit)) {
                error.set(Some(format!(
                    "Enter the disk limit as a whole number from 1 to {MAX_LIMIT}, without dots."
                )));
                return;
            }
            limit
        } else {
            None
        };
        let typed = name.get_untracked().trim().to_owned();
        let kept = original.with_value(|rule| rule.as_ref().is_some_and(|rule| rule.name == typed));
        let doubt = programs.with_untracked(|programs| match programs {
            None => Some(
                "The program list is not here, so this name was not checked. Wait for the list,",
            ),
            Some(programs) if looks_incomplete(programs, &typed) => {
                Some("This name is not in the list. Choose a program from the list,")
            }
            Some(_) => None,
        });
        if let Some(doubt) = doubt.filter(|_| !kept) {
            let now = js_sys::Date::now();
            let waited = now - last_try.get_value() >= CONFIRM_DELAY_MS;
            last_try.set_value(now);
            // Each change of the name clears the warning, so this is a new try with the same name.
            let warned = name_warning.with_untracked(Option::is_some);
            if !warned {
                error.set(None);
                name_warning.set(Some(format!(
                    "{doubt} or press \"{submit}\" again to use this name."
                )));
                if let Some(input) = name_input.get_untracked() {
                    let _ = input.focus();
                }
            }
            if !warned || !waited {
                return;
            }
        }
        let rule = ProcessRule {
            name: typed,
            args_contains: Some(args.get_untracked()).filter(|args| !args.trim().is_empty()),
            min_io_kbps,
        };
        let mut update = base.get_value();
        let process = &mut update.rules.process;
        match original.get_value() {
            // The machine can have it already, from another screen or a save with a lost answer.
            None if process.contains(&rule) => {}
            None => process.push(rule),
            Some(original) => match process.iter_mut().find(|rule| **rule == original) {
                Some(saved) => *saved = rule,
                None => {
                    error.set(Some(
                        "This process is no longer on the list. Close this window to see the current rules."
                            .into(),
                    ));
                    return;
                }
            },
        }
        saving.set(true);
        error.set(None);
        state.spawn(async move {
            let result = state.save(update).await;
            // The user can close the window before the answer.
            if saving.try_get_untracked().is_none() {
                return state.notice.set(result.err().map(|failed| failed.message));
            }
            match result {
                Ok(()) => return on_saved.run(()),
                Err(failed) => {
                    if failed.code == Some(KeepAwakeErrorCode::StaleRevision) {
                        base.set_value(state.rules());
                    }
                    error.set(Some(failed.message));
                }
            }
            saving.set(false);
        });
    };
    view! {
        <DialogHeader
            title=Signal::stored(title.to_owned())
            subtitle=Signal::derive(move || {
                format!("{} stays on while this program is working.", machine.get())
            })
            eyebrow="KEEP AWAKE"
            on_close
        />
        <form on:submit=save>
            <fieldset class="process-editor" disabled=move || saving.get()>
                <div class="field">
                    <label for="process-name">"Program"</label>
                    <div class="search-field">
                        <Icon name="search" />
                        <input
                            node_ref=name_input
                            id="process-name"
                            required
                            autocomplete="off"
                            autocapitalize="off"
                            spellcheck="false"
                            aria-describedby="process-name-help"
                            prop:value=name
                            on:input=move |event| {
                                let value = event_target_value(&event);
                                name.set(value.clone());
                                query.set(value);
                                name_warning.set(None);
                            }
                        />
                    </div>
                    <small id="process-name-help">"Choose one below, or type a name."</small>
                    <ErrorMessage message=name_warning.into() />
                </div>
                <div class="program-list">
                    <div class="program-list-heading">
                        <span id="program-list-label">
                            {move || format!("Running on {} now", machine.get())}
                        </span>
                        <span>"Most disk use first"</span>
                    </div>
                    <div
                        class="program-options"
                        role="group"
                        aria-labelledby="program-list-label"
                        node_ref=list
                    >
                        <For
                            each=move || visible.get()
                            key=String::clone
                            children=move |program| {
                                let program = StoredValue::new(program);
                                let chosen = move || {
                                    program.with_value(|program| name.with(|name| name == program))
                                };
                                let disk = move || match program
                                    .with_value(|program| disk_use(program))
                                {
                                    Some(0) | None => "Disk idle".to_owned(),
                                    Some(io) => format!("Disk {io} KB/s"),
                                };
                                view! {
                                    <button
                                        type="button"
                                        class="program-option"
                                        title=program.get_value()
                                        aria-pressed=move || chosen().to_string()
                                        on:click=move |_| {
                                            name.set(program.get_value());
                                            name_warning.set(None);
                                        }
                                    >
                                        <code>{program.get_value()}</code>
                                        <span>{disk}</span>
                                        <Show when=chosen>
                                            <Icon name="check" />
                                        </Show>
                                    </button>
                                }
                            }
                        />
                    </div>
                    <p role="status">
                        {move || match (total.get(), list_error.get()) {
                            (Some(total), _) => caption(visible.with(Vec::len), total),
                            (None, Some(message)) => {
                                format!(
                                    "Could not list the programs. You can type a name. {message}",
                                )
                            }
                            (None, None) => "Loading programs...".into(),
                        }}
                    </p>
                </div>
                <fieldset class="process-choices">
                    <legend>"Working means"</legend>
                    <div class="process-choice" class:selected=move || by_disk.get()>
                        <label>
                            <input
                                type="radio"
                                name="process-working"
                                prop:checked=by_disk
                                on:change=move |_| by_disk.set(true)
                            />
                            <span>
                                <strong>"It uses the disk"</strong>
                                <small>"For programs that are always open."</small>
                            </span>
                        </label>
                        <Show when=move || by_disk.get()>
                            <div class="process-limit">
                                <span>"Above"</span>
                                <input
                                    type="number"
                                    min="1"
                                    max=MAX_LIMIT
                                    step="1"
                                    required
                                    aria-label="Disk limit in KB/s"
                                    // Only the start value, because a write changes the text that the user types.
                                    prop:value=limit.get_untracked()
                                    on:input=move |event| limit.set(event_target_value(&event))
                                />
                                <span>{chosen_use}</span>
                            </div>
                        </Show>
                    </div>
                    <div class="process-choice" class:selected=move || !by_disk.get()>
                        <label>
                            <input
                                type="radio"
                                name="process-working"
                                prop:checked=move || !by_disk.get()
                                on:change=move |_| by_disk.set(false)
                            />
                            <span>
                                <strong>"It is running"</strong>
                                <small>"For programs that close when they finish."</small>
                            </span>
                        </label>
                    </div>
                </fieldset>
                <div class="field">
                    <label for="process-args">"Only when the command contains (optional)"</label>
                    <input
                        id="process-args"
                        autocomplete="off"
                        autocapitalize="off"
                        spellcheck="false"
                        placeholder="For example, backup.py"
                        prop:value=args
                        on:input=move |event| args.set(event_target_value(&event))
                    />
                </div>
            </fieldset>
            <ErrorMessage message=error.into() />
            <div class="modal-actions">
                <button type="button" class="button" on:click=move |_| on_close.run(())>
                    "Cancel"
                </button>
                <button type="submit" class="button button-primary" disabled=move || saving.get()>
                    <Icon name="check" />
                    {move || { if saving.get() { "Saving..." } else { submit } }}
                </button>
            </div>
        </form>
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn programs(items: &[(&str, u64)]) -> Vec<RunningProgram> {
        items
            .iter()
            .map(|(name, io_kbps)| RunningProgram {
                name: (*name).into(),
                io_kbps: *io_kbps,
            })
            .collect()
    }

    #[test]
    fn a_refresh_keeps_the_rows_in_place() {
        let shown = programs(&[("a", 9), ("b", 5), ("gone", 1)]);
        let fresh = programs(&[("new", 99), ("b", 50), ("a", 0)]);
        assert_eq!(
            keep_order(&shown, fresh),
            programs(&[("a", 0), ("b", 50), ("new", 99)])
        );
    }

    #[test]
    fn the_search_ignores_case_and_spaces_and_stays_short() {
        let many: Vec<_> = (0..9).map(|index| (format!("Worker-{index}"), 0)).collect();
        let many: Vec<_> = many.iter().map(|(name, io)| (name.as_str(), *io)).collect();
        assert_eq!(matching(&programs(&many), " worker-7 "), ["Worker-7"]);
        assert_eq!(matching(&programs(&many), "").len(), SHOWN_PROGRAMS);
    }

    #[test]
    fn only_a_part_of_a_name_or_other_letter_case_needs_a_second_try() {
        let running = programs(&[("qbittorrent", 0), ("QBittorrent-nox", 0)]);
        assert!(looks_incomplete(&running, "qbit"));
        assert!(looks_incomplete(&running, "Qbittorrent"));
        assert!(!looks_incomplete(&running, "qbittorrent"));
        assert!(!looks_incomplete(&running, "rsync"));
        assert!(!looks_incomplete(&running, ""));
        assert!(!looks_incomplete(&[], "qbit"));
    }

    #[test]
    fn the_caption_tells_how_to_find_the_others() {
        assert_eq!(
            caption(5, 84),
            "Showing 5 of 84 programs. Search to find the others."
        );
        assert_eq!(caption(2, 2), "Showing all 2 programs.");
        assert_eq!(
            caption(0, 84),
            "No running program has this name. You can add it."
        );
    }
}
