use super::{
    state::DashboardRoute,
    widgets::{ErrorMessage, Icon},
};
use crate::{
    api,
    models::{AccessHistory, ServiceVisit},
};
use chrono::TimeZone;
use leptos::prelude::*;
use leptos_router::{
    NavigateOptions,
    hooks::{use_location, use_navigate},
};
use std::collections::{BTreeMap, BTreeSet};
use wasm_bindgen::JsCast;

const DEFAULT_DATE_RANGE: &str = "today";
const SERVICE_PORT_QUERY: &str = "service";

pub(super) fn service_activity_href(mac: &str, local_port: u16) -> String {
    let path = DashboardRoute::Machine {
        mac: mac.into(),
        tab: "activity".into(),
    }
    .path();
    format!("{path}?{SERVICE_PORT_QUERY}={local_port}")
}

fn history_selection(
    history: &Option<AccessHistory>,
    query_ports: impl IntoIterator<Item = String>,
) -> BTreeSet<u16> {
    query_ports
        .into_iter()
        .filter_map(|port| port.parse::<u16>().ok())
        .filter(|port| {
            *port != 0
                && history.as_ref().is_none_or(|history| {
                    history
                        .services
                        .iter()
                        .any(|service| service.local_port == *port)
                })
        })
        .collect()
}

fn bucket_history(history: &AccessHistory, period: &str) -> Vec<(i64, Vec<usize>)> {
    let hour = 3_600_000i64;
    let (width, offset) = match period {
        "hour" => (hour, 0),
        "week" => (7 * 24 * hour, 3 * 24 * hour),
        _ => (24 * hour, 0),
    };
    let mut buckets = BTreeMap::new();
    for (index, service) in history.services.iter().enumerate() {
        for &timestamp in &service.timestamps {
            let start = (timestamp + offset).div_euclid(width) * width - offset;
            buckets
                .entry(start)
                .or_insert_with(|| vec![0; history.services.len()])[index] += 1;
        }
    }
    buckets.into_iter().collect()
}
fn format_time(timestamp: i64) -> String {
    chrono::DateTime::from_timestamp_millis(timestamp)
        .map(|time| {
            time.with_timezone(&chrono::Local)
                .format("%d/%m/%Y %H:%M")
                .to_string()
        })
        .unwrap_or_else(|| "—".into())
}

fn custom_window(from: &str, to: &str) -> Result<(i64, i64), String> {
    let parse = |value: &str| {
        let naive = chrono::NaiveDateTime::parse_from_str(value, "%Y-%m-%dT%H:%M")
            .map_err(|_| "Enter a start and end date and time.".to_owned())?;
        let local = chrono::Local
            .from_local_datetime(&naive)
            .single()
            .filter(|date| date.naive_local() == naive)
            .ok_or_else(|| "Choose a valid local date and time.".to_owned())?;
        Ok::<_, String>(local.timestamp_millis())
    };
    let from = parse(from)?;
    let to = parse(to)?;
    if from > to {
        return Err("The start date and time must not be after the end.".into());
    }
    // datetime-local has minute precision. Include the complete final minute.
    Ok((from, to + 60_000))
}

fn filter_history(
    history: &AccessHistory,
    selected: &BTreeSet<u16>,
    window: Option<(i64, i64)>,
) -> AccessHistory {
    AccessHistory {
        services: history
            .services
            .iter()
            .filter(|item| selected.is_empty() || selected.contains(&item.local_port))
            .cloned()
            .map(|mut item| {
                if let Some((from, to)) = window {
                    item.timestamps.retain(|time| *time >= from && *time < to);
                    item.visits
                        .retain(|visit| visit.timestamp_ms >= from && visit.timestamp_ms < to);
                }
                item
            })
            .collect(),
    }
}

fn today_window(now: chrono::DateTime<chrono::Local>) -> Result<(i64, i64), String> {
    let day = now.date_naive();
    // Some time zones move their clock at midnight. Find the first valid local minute.
    let start = (0..1440)
        .find_map(|minute| {
            let naive = day.and_hms_opt(minute / 60, minute % 60, 0)?;
            chrono::Local
                .from_local_datetime(&naive)
                .earliest()
                .filter(|date| date.naive_local() == naive)
                .map(|date| date.timestamp_millis())
        })
        .ok_or_else(|| "Could not determine the start of today.".to_owned())?;
    Ok((start, now.timestamp_millis() + 1))
}

#[component]
fn HistoryServiceFilter(
    history: RwSignal<Option<AccessHistory>>,
    selected: Memo<BTreeSet<u16>>,
    on_select: Callback<BTreeSet<u16>>,
) -> impl IntoView {
    let query = RwSignal::new(String::new());
    let picker = NodeRef::<leptos::html::Details>::new();
    let trigger = NodeRef::<leptos::html::Summary>::new();
    let search = NodeRef::<leptos::html::Input>::new();
    let close = move || {
        if let Some(element) = picker.get_untracked() {
            let _ = element.remove_attribute("open");
        }
    };
    let dismiss = move || {
        close();
        if let Some(element) = trigger.get_untracked() {
            let _ = element.focus();
        }
    };
    let outside =
        leptos::leptos_dom::helpers::window_event_listener(leptos::ev::click, move |event| {
            if let Some(element) = picker.get_untracked()
                && let Some(target) = event
                    .target()
                    .and_then(|target| target.dyn_into::<web_sys::Node>().ok())
                && !element.contains(Some(&target))
            {
                close();
            }
        });
    on_cleanup(move || outside.remove());
    let label = move || {
        selected.with(|ports| match ports.len() {
            0 => "All services".to_owned(),
            1 => history.with(|history| {
                history
                    .as_ref()
                    .and_then(|history| {
                        history
                            .services
                            .iter()
                            .find(|s| ports.contains(&s.local_port))
                    })
                    .map(|s| {
                        format!(
                            "{} · {}",
                            s.name.as_deref().unwrap_or("Service"),
                            s.local_port
                        )
                    })
                    .unwrap_or_else(|| "1 service selected".to_owned())
            }),
            count => format!("{count} services selected"),
        })
    };
    let visible = Memo::new(move |_| {
        let query = query.get().trim().to_lowercase();
        history.with(|history| {
            history
                .as_ref()
                .into_iter()
                .flat_map(|h| &h.services)
                .filter(|s| {
                    format!(
                        "{} {} {}",
                        s.name.as_deref().unwrap_or("Service"),
                        s.local_port,
                        s.target_port
                    )
                    .to_lowercase()
                    .contains(&query)
                })
                .map(|s| {
                    (
                        s.local_port,
                        s.name.clone().unwrap_or_else(|| "Service".to_owned()),
                    )
                })
                .collect::<Vec<_>>()
        })
    });
    view! {
        <div class="activity-service-field">
            <span id="activity-service-label">"Services"</span>
            <details
                class="activity-service-picker"
                node_ref=picker
                on:toggle=move |_| {
                    if picker.get_untracked().is_some_and(|e| e.has_attribute("open")) {
                        query.set(String::new());
                        if let Some(element) = search.get_untracked() {
                            let _ = element.focus();
                        }
                    }
                }
                on:keydown=move |event: web_sys::KeyboardEvent| {
                    if event.key() == "Escape"
                        && picker.get_untracked().is_some_and(|e| e.has_attribute("open"))
                    {
                        event.prevent_default();
                        event.stop_propagation();
                        dismiss();
                    }
                }
                on:focusout=move |event: web_sys::FocusEvent| {
                    if let Some(element) = picker.get_untracked()
                        && let Some(target) = event
                            .related_target()
                            .and_then(|target| target.dyn_into::<web_sys::Node>().ok())
                        && !element.contains(Some(&target))
                    {
                        close();
                    }
                }
            >
                <summary
                    id="activity-service"
                    node_ref=trigger
                    aria-label=move || format!("Filter services: {}", label())
                    title=label
                >
                    <span>{label}</span>
                    <Icon name="chevron" />
                </summary>
                <div
                    class="activity-service-menu"
                    role="group"
                    aria-labelledby="activity-service-label"
                >
                    <label class="activity-service-search">
                        <Icon name="search" />
                        <input
                            node_ref=search
                            type="search"
                            aria-label="Search services"
                            placeholder="Search by name or port"
                            prop:value=move || query.get()
                            on:input=move |event| query.set(event_target_value(&event))
                        />
                    </label>
                    <div class="activity-service-options">
                        <For
                            each=move || visible.get()
                            key=|(port, _)| *port
                            children=move |(port, name)| {
                                view! {
                                    <label class="activity-service-option">
                                        <input
                                            type="checkbox"
                                            aria-label=format!("{name} · {port}")
                                            prop:checked=move || {
                                                selected.with(|ports| ports.contains(&port))
                                            }
                                            on:change=move |event| {
                                                let checked = event_target_checked(&event);
                                                let mut ports = selected.get_untracked();
                                                if checked {
                                                    ports.insert(port);
                                                } else {
                                                    ports.remove(&port);
                                                }
                                                on_select.run(ports);
                                            }
                                        />
                                        <span>{name}<small>{format!("Port {port}")}</small></span>
                                    </label>
                                }
                            }
                        />
                    </div>
                    <Show when=move || visible.with(Vec::is_empty)>
                        <p class="activity-service-empty" role="status">
                            "No matching services."
                        </p>
                    </Show>
                    <p class="activity-service-hint">"No selection includes all services."</p>
                    <div class="activity-service-actions">
                        <button
                            type="button"
                            on:click=move |_| {
                                on_select.run(BTreeSet::new());
                                query.set(String::new());
                            }
                        >
                            "All services"
                        </button>
                        <button type="button" on:click=move |_| dismiss()>
                            "Done"
                        </button>
                    </div>
                </div>
            </details>
        </div>
    }
}

#[component]
pub fn HistoryPanel(
    mac: String,
    on_back: Callback<()>,
    #[prop(default = true)] show_back: bool,
    #[prop(default = false)] sync_service_query: bool,
) -> impl IntoView {
    let mac = StoredValue::new(mac);
    let history = RwSignal::<Option<AccessHistory>>::new(None);
    let error = RwSignal::new(None);
    let loading = RwSignal::new(true);
    let period = RwSignal::new("day");
    let stacked = RwSignal::new(true);
    let range = RwSignal::new(DEFAULT_DATE_RANGE);
    let local_selection = RwSignal::new(BTreeSet::new());
    let location = use_location();
    let query = location.query;
    let navigate = use_navigate();
    let selected_services = Memo::new(move |_| {
        if sync_service_query {
            history.with(|history| {
                history_selection(
                    history,
                    query.with(|query| query.get_all(SERVICE_PORT_QUERY).unwrap_or_default()),
                )
            })
        } else {
            local_selection.get()
        }
    });
    let set_services = Callback::new(move |ports: BTreeSet<u16>| {
        if !sync_service_query {
            local_selection.set(ports);
            return;
        }
        let mut params = query.get_untracked();
        params.remove(SERVICE_PORT_QUERY);
        for port in ports {
            params.insert(SERVICE_PORT_QUERY, port.to_string());
        }
        let url = format!(
            "{}{}{}",
            location.pathname.get_untracked(),
            params.to_query_string(),
            location.hash.get_untracked()
        );
        navigate(
            &url,
            NavigateOptions {
                replace: true,
                scroll: false,
                ..Default::default()
            },
        );
    });
    let now = chrono::Local::now();
    let from = RwSignal::new(
        (now - chrono::Duration::days(7))
            .format("%Y-%m-%dT%H:%M")
            .to_string(),
    );
    let to = RwSignal::new(now.format("%Y-%m-%dT%H:%M").to_string());
    let load = Callback::new(move |()| {
        loading.set(true);
        error.set(None);
        leptos::task::spawn_local_scoped_with_cancellation(async move {
            match api::get_access_history(&mac.get_value()).await {
                Ok(value) => history.set(Some(value)),
                Err(message) => error.set(Some(message)),
            }
            loading.set(false);
        });
    });
    load.run(());
    let window = Memo::new(move |_| {
        history.track();
        match range.get() {
            "custom" => custom_window(&from.get(), &to.get()).map(Some),
            "today" => today_window(chrono::Local::now()).map(Some),
            "0" => Ok(None),
            days => Ok(Some((
                chrono::Utc::now().timestamp_millis()
                    - if days == "30" { 30 } else { 7 } * 86_400_000,
                i64::MAX,
            ))),
        }
    });
    let filtered = Memo::new(move |_| {
        let window = window.get();
        history.with(|history| {
            history.as_ref().map(|history| {
                let mut result = filter_history(
                    history,
                    &selected_services.get(),
                    window.as_ref().ok().copied().flatten(),
                );
                if window.is_err() {
                    for service in &mut result.services {
                        service.timestamps.clear();
                        service.visits.clear();
                    }
                }
                result
            })
        })
    });
    let service_info = Memo::new(move |_| {
        filtered.with(|filtered| {
            filtered
                .as_ref()
                .map(|filtered| {
                    filtered
                        .services
                        .iter()
                        .map(|service| {
                            let color = history.with(|history| {
                                history
                                    .as_ref()
                                    .and_then(|history| {
                                        history.services.iter().position(|original| {
                                            original.local_port == service.local_port
                                        })
                                    })
                                    .unwrap_or(0)
                            });
                            (
                                service
                                    .name
                                    .clone()
                                    .unwrap_or_else(|| format!("Port {}", service.local_port)),
                                color,
                            )
                        })
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default()
        })
    });
    let recent = Memo::new(move |_| {
        let mut rows = filtered
            .get()
            .into_iter()
            .flat_map(|h| h.services)
            .flat_map(|s| {
                let name = s.name.unwrap_or_else(|| format!("Port {}", s.local_port));
                let visits = if s.visits.is_empty() {
                    s.timestamps
                        .into_iter()
                        .map(|timestamp_ms| ServiceVisit {
                            timestamp_ms,
                            client_ip: None,
                        })
                        .collect()
                } else {
                    s.visits
                };
                visits.into_iter().map(move |visit| {
                    (
                        name.clone(),
                        s.local_port,
                        visit.timestamp_ms,
                        visit.client_ip,
                    )
                })
            })
            .collect::<Vec<_>>();
        rows.sort_by_key(|(_, _, t, _)| std::cmp::Reverse(*t));
        rows.truncate(50);
        rows
    });
    let buckets = Memo::new(move |_| {
        filtered
            .get()
            .map(|history| bucket_history(&history, period.get()))
            .unwrap_or_default()
    });
    let maximum = move || {
        buckets
            .get()
            .iter()
            .map(|(_, values)| {
                if stacked.get() {
                    values.iter().sum()
                } else {
                    values.iter().copied().max().unwrap_or(0)
                }
            })
            .max()
            .unwrap_or(1)
            .max(1)
    };
    view! {
        <div class="detail-navigation">
            <Show when=move || show_back>
                <button class="button" on:click=move |_| on_back.run(())>
                    "Back to machine"
                </button>
            </Show>
            <button class="button" disabled=move || loading.get() on:click=move |_| load.run(())>
                <Icon name="activity" />
                "Refresh history"
            </button>
        </div>
        <ErrorMessage message=error.into() />
        <Show when=move || loading.get()>
            <p class="loading-state" role="status">
                "Loading access history..."
            </p>
        </Show>
        <Show when=move || history.get().is_some()>
            <div class="activity-summary glass">
                <div>
                    <p class="small-label">"SERVICE VISITS"</p>
                    <strong>
                        {move || {
                            filtered
                                .get()
                                .map(|h| {
                                    h.services.iter().map(|s| s.timestamps.len()).sum::<usize>()
                                })
                                .unwrap_or(0)
                        }}
                    </strong>
                </div>
                <div class="activity-filters">
                    <HistoryServiceFilter history selected=selected_services on_select=set_services />
                    <label for="activity-period">
                        "Date range"
                        <select
                            id="activity-period"
                            aria-label="Activity period"
                            prop:value=move || range.get()
                            on:change=move |e| {
                                range
                                    .set(
                                        match event_target_value(&e).as_str() {
                                            "7" => "7",
                                            "30" => "30",
                                            "0" => "0",
                                            "custom" => "custom",
                                            _ => DEFAULT_DATE_RANGE,
                                        },
                                    )
                            }
                        >
                            <option value="today">"Today"</option>
                            <option value="7">"Last 7 days"</option>
                            <option value="30">"Last 30 days"</option>
                            <option value="0">"All time"</option>
                            <option value="custom">"Custom range"</option>
                        </select>
                    </label>
                    <button
                        type="button"
                        class="button"
                        on:click=move |_| {
                            set_services.run(BTreeSet::new());
                            range.set(DEFAULT_DATE_RANGE);
                        }
                    >
                        "Reset filters"
                    </button>
                </div>
                <Show when=move || range.get() == "custom">
                    <div class="activity-custom-range">
                        <label for="activity-from">
                            "From"
                            <input
                                id="activity-from"
                                type="datetime-local"
                                step="60"
                                prop:value=move || from.get()
                                on:input=move |e| from.set(event_target_value(&e))
                            />
                        </label>
                        <label for="activity-to">
                            "To"
                            <input
                                id="activity-to"
                                type="datetime-local"
                                step="60"
                                prop:value=move || to.get()
                                on:input=move |e| to.set(event_target_value(&e))
                            />
                        </label>
                        <p>"Dates and times use your browser's time zone."</p>
                    </div>
                </Show>
                <ErrorMessage message=Signal::derive(move || window.get().err()) />
            </div>
            <div class="history-controls">
                <div class="filters" role="group" aria-label="Group access records">
                    {[("hour", "Hour"), ("day", "Day"), ("week", "Week")]
                        .into_iter()
                        .map(|(value, label)| {
                            view! {
                                <button
                                    class=move || {
                                        if period.get() == value {
                                            "filter active"
                                        } else {
                                            "filter"
                                        }
                                    }
                                    aria-pressed=move || (period.get() == value).to_string()
                                    on:click=move |_| period.set(value)
                                >
                                    {label}
                                </button>
                            }
                        })
                        .collect_view()}
                </div>
                <label class="checkbox-field">
                    <input
                        type="checkbox"
                        prop:checked=move || stacked.get()
                        on:change=move |event| stacked.set(event_target_checked(&event))
                    />
                    "Stack services"
                </label>
            </div>
            <Show
                when=move || !buckets.get().is_empty()
                fallback=|| view! { <p class="services-empty">"No access records yet."</p> }
            >
                <div
                    class="history-chart-scroll"
                    tabindex="0"
                    aria-label="Access chart; scroll to view all intervals"
                >
                    <div
                        class="history-chart"
                        role="img"
                        aria-label="Access records per service, grouped by interval"
                    >
                        {move || {
                            let max = maximum() as f64;
                            let services = service_info.get();
                            buckets
                                .get()
                                .into_iter()
                                .map(|(timestamp, values)| {
                                    let label = chrono::DateTime::from_timestamp_millis(timestamp)
                                        .map(|time| {
                                            time
                                                .format(
                                                    if period.get() == "hour" { "%d/%m %Hh" } else { "%d/%m" },
                                                )
                                                .to_string()
                                        })
                                        .unwrap_or_default();
                                    let total: usize = values.iter().sum();
                                    let title = format!("{} UTC: {} access records", label, total);
                                    let services = services.clone();
                                    view! {
                                        <div class="history-column" title=title>
                                            <div class=move || {
                                                if stacked.get() {
                                                    "history-bars stacked"
                                                } else {
                                                    "history-bars"
                                                }
                                            }>
                                                {values
                                                    .into_iter()
                                                    .enumerate()
                                                    .map(|(index, count)| {
                                                        let (name, color) = services
                                                            .get(index)
                                                            .cloned()
                                                            .unwrap_or_else(|| ("Service".into(), index));
                                                        let tab_index = if count > 0 { 0 } else { -1 };
                                                        view! {
                                                            <span
                                                                class="history-bar"
                                                                style:height=format!("{}px", count as f64 / max * 140.0)
                                                                style:background=format!(
                                                                    "var(--history-series-{})",
                                                                    color % 6,
                                                                )
                                                                tabindex=tab_index
                                                                aria-label=format!("{name}: {count} accesses")
                                                                title=""
                                                                data-tooltip=format!("{name}: {count} accesses")
                                                            ></span>
                                                        }
                                                    })
                                                    .collect_view()}
                                            </div>
                                            <small>{label}</small>
                                        </div>
                                    }
                                })
                                .collect_view()
                        }}
                    </div>
                </div>
                <div class="history-service-legend" aria-label="Service colors">
                    {move || {
                        service_info
                            .get()
                            .into_iter()
                            .map(|(name, color)| {
                                view! {
                                    <span>
                                        <i
                                            style:background=format!(
                                                "var(--history-series-{})",
                                                color % 6,
                                            )
                                            aria-hidden="true"
                                        ></i>
                                        {name}
                                    </span>
                                }
                            })
                            .collect_view()
                    }}
                </div>
                <p class="history-caption">
                    "Intervals use UTC. Hover over a bar to view its value."
                </p>
            </Show>
            <section class="recent-visits glass">
                <h2>"Recent visits"</h2>
                <div class="table-scroll">
                    <table class="history-table">
                        <thead>
                            <tr>
                                <th>"Service"</th>
                                <th>"Local port"</th>
                                <th>"Source IP"</th>
                                <th>"When"</th>
                            </tr>
                        </thead>
                        <tbody>
                            {move || {
                                recent
                                    .get()
                                    .into_iter()
                                    .map(|(name, port, time, ip)| {
                                        view! {
                                            <tr>
                                                <td>{name}</td>
                                                <td>{port}</td>
                                                <td class="visit-source-ip">
                                                    {ip.unwrap_or_else(|| "Not recorded".into())}
                                                </td>
                                                <td>{format_time(time)}</td>
                                            </tr>
                                        }
                                    })
                                    .collect_view()
                            }}
                        </tbody>
                    </table>
                </div>
                <Show when=move || recent.get().is_empty()>
                    <p class="services-empty">"No access records in this period."</p>
                </Show>
            </section>
        </Show>
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::ServiceAccessHistory;
    use chrono::TimeZone;

    #[test]
    fn custom_service_filters_include_the_final_minute_without_changing_source_records() {
        let (from, to) = custom_window("2026-11-28T10:00", "2026-11-28T10:00").unwrap();
        assert_eq!(to - from, 60_000);
        let history = AccessHistory {
            services: vec![
                ServiceAccessHistory {
                    name: Some("First".into()),
                    local_port: 3000,
                    target_port: 80,
                    visits: vec![
                        ServiceVisit {
                            timestamp_ms: from - 1,
                            client_ip: None,
                        },
                        ServiceVisit {
                            timestamp_ms: from,
                            client_ip: Some("192.0.2.10".into()),
                        },
                        ServiceVisit {
                            timestamp_ms: to - 1,
                            client_ip: Some("2001:db8::1".into()),
                        },
                        ServiceVisit {
                            timestamp_ms: to,
                            client_ip: None,
                        },
                    ],
                    timestamps: vec![from - 1, from, to - 1, to],
                },
                ServiceAccessHistory {
                    name: Some("Second".into()),
                    local_port: 3001,
                    target_port: 80,
                    visits: vec![],
                    timestamps: vec![from],
                },
            ],
        };
        let result = filter_history(&history, &BTreeSet::from([3000]), Some((from, to)));
        assert_eq!(result.services.len(), 1);
        assert_eq!(result.services[0].timestamps, vec![from, to - 1]);
        assert_eq!(result.services[0].visits.len(), 2);
        assert_eq!(
            result.services[0].visits[1].client_ip.as_deref(),
            Some("2001:db8::1")
        );
        assert_eq!(history.services[0].timestamps.len(), 4);
        assert_eq!(
            filter_history(&history, &BTreeSet::new(), None).services,
            history.services
        );
        let multiple = filter_history(&history, &BTreeSet::from([3000, 3001]), Some((from, to)));
        assert_eq!(multiple.services.len(), 2);
        assert_eq!(
            multiple
                .services
                .iter()
                .map(|s| s.timestamps.len())
                .sum::<usize>(),
            3
        );
        assert!(
            filter_history(&history, &BTreeSet::from([65535]), None)
                .services
                .is_empty()
        );
    }

    #[test]
    fn custom_ranges_reject_missing_invalid_and_reversed_dates() {
        for (from, to) in [
            ("", "2026-11-28T10:00"),
            ("2026-02-30T10:00", "2026-11-28T10:00"),
            ("2026-11-29T10:00", "2026-11-28T10:00"),
        ] {
            assert!(custom_window(from, to).is_err());
        }
    }

    #[test]
    fn today_uses_the_local_day_and_stops_at_the_current_instant() {
        let now = chrono::Local
            .with_ymd_and_hms(2026, 11, 28, 13, 14, 15)
            .single()
            .unwrap();
        let (start, end) = today_window(now).unwrap();
        let start = chrono::Local.timestamp_millis_opt(start).single().unwrap();
        assert_eq!(
            start.format("%Y-%m-%d %H:%M").to_string(),
            "2026-11-28 00:00"
        );
        assert_eq!(end, now.timestamp_millis() + 1);
    }
    #[test]
    fn weekly_history_preserves_per_service_counts_and_starts_on_monday() {
        let monday = chrono::Utc
            .with_ymd_and_hms(2026, 8, 31, 0, 0, 0)
            .unwrap()
            .timestamp_millis();
        let history = AccessHistory {
            services: vec![
                ServiceAccessHistory {
                    name: None,
                    local_port: 1234,
                    target_port: 80,
                    visits: vec![],
                    timestamps: vec![monday, monday + 86_400_000],
                },
                ServiceAccessHistory {
                    name: None,
                    local_port: 1235,
                    target_port: 81,
                    visits: vec![],
                    timestamps: vec![monday + 2 * 86_400_000],
                },
            ],
        };
        assert_eq!(bucket_history(&history, "week"), vec![(monday, vec![2, 1])]);
    }
}
