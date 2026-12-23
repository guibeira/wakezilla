mod logs;

use gpui_kit::component::{
    button::{Button, ButtonVariants},
    calendar::Date,
    date_picker::{DatePicker, DatePickerEvent, DatePickerState, DateRangePreset},
    h_flex,
    input::{Input, InputEvent, InputState},
    v_flex, Disableable, Theme, ThemeMode, TitleBar,
};
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;
use jiff::civil::Date as CivilDate;
use std::io::BufRead;
use std::net::IpAddr;
use std::sync::{
    atomic::{AtomicU64, Ordering},
    Arc,
};
use std::time::Duration;
use wakezilla::{
    config,
    local_client::settings_url,
    service::{self, Mode},
    tray::{control_client, keep_awake, ClientSettings, ServiceControl},
};

const BG: u32 = 0x1c292b;
const CARD: u32 = 0x233332;
const BORDER: u32 = 0x41534e;
const INK: u32 = 0xf4f5f3;
const MUTED: u32 = 0xb5c2be;
const ACCENT: u32 = 0xf6ac8c;

pub fn run(show_logs: bool, from_tray: bool) -> anyhow::Result<()> {
    let failure = std::rc::Rc::new(std::cell::RefCell::new(None));
    let outcome = failure.clone();
    gpui_kit::application()
        .with_assets(gpui_kit::assets::Assets)
        .run(move |cx| {
            gpui_kit::init(cx);
            Theme::change(ThemeMode::Dark, None, cx);
            Theme::update(cx, |theme| {
                theme.button_primary = rgb(ACCENT).into();
                theme.button_primary_foreground = rgb(0x352b26).into();
                theme.button_primary_hover = rgb(0xffbc9c).into();
                theme.button_primary_active = rgb(0xde9677).into();
            });
            let options = WindowOptions {
                titlebar: Some(TitlebarOptions {
                    title: Some("Wakezilla".into()),
                    ..Default::default()
                }),
                window_bounds: Some(WindowBounds::centered(None, size(px(864.), px(690.)), cx)),
                window_min_size: Some(size(px(640.), px(570.))),
                ..Default::default()
            };
            let (window, view) = match gpui_kit::open_window(options, cx, |window, cx| {
                cx.new(|cx| ClientWindow::new(show_logs, window, cx))
            }) {
                Ok(opened) => opened,
                Err(error) => {
                    *outcome.borrow_mut() = Some(error);
                    cx.quit();
                    return;
                }
            };
            if from_tray {
                let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
                std::thread::spawn(move || {
                    for line in std::io::stdin().lock().lines().map_while(Result::ok) {
                        if tx.send(line).is_err() {
                            break;
                        }
                    }
                });
                cx.spawn(async move |cx| {
                    while let Some(page) = rx.recv().await {
                        if window
                            .update(cx, |_, window, app| {
                                app.activate(true);
                                window.activate_window();
                                view.update(app, |view, cx| view.navigate(page == "logs", cx));
                            })
                            .is_err()
                        {
                            return;
                        }
                    }
                    cx.update(|app| app.quit());
                })
                .detach();
            }
            cx.on_window_closed(|app, _| {
                if app.windows().is_empty() {
                    app.quit();
                }
            })
            .detach();
            cx.activate(true);
        });
    let error = failure.borrow_mut().take();
    error.map_or(Ok(()), Err)
}

struct Snapshot {
    installed: bool,
    running: bool,
    ip: Option<String>,
    settings: Option<ClientSettings>,
    startup: Option<bool>,
    /// State line of the menu, when the client service answers.
    keep_awake: Option<String>,
}

impl Snapshot {
    fn read() -> Self {
        let installed = service::is_installed(Mode::Client);
        let ip = wakezilla::system::route_ip()
            .or_else(|| {
                if_addrs::get_if_addrs()
                    .ok()?
                    .into_iter()
                    .filter(|iface| iface.is_oper_up() && !iface.is_loopback())
                    .map(|iface| iface.ip())
                    .find(IpAddr::is_ipv4)
            })
            .map(|ip| ip.to_string());
        Self {
            installed,
            running: installed && service::is_running(Mode::Client),
            ip,
            settings: wakezilla::tray::client_settings(),
            startup: installed
                .then(|| service::automatic_startup(Mode::Client).ok())
                .flatten(),
            keep_awake: keep_awake::call(|client| async move { client.view().await })
                .ok()
                .map(|view| keep_awake::menu(Some(&view)).state),
        }
    }
}

#[derive(Clone, Copy)]
enum LogRow {
    Day(CivilDate),
    Event(usize),
}

struct ClientWindow {
    rows: Vec<LogRow>,
    hostname: String,
    state: Option<Snapshot>,
    show_logs: bool,
    search: Entity<InputState>,
    dates: Entity<DatePickerState>,
    matches: logs::Matches,
    log_error: Option<String>,
    loading: bool,
    generation: Arc<AtomicU64>,
    action_pending: bool,
    message: Option<String>,
    copied: bool,
}

impl ClientWindow {
    fn new(show_logs: bool, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("Search log messages"));
        let dates = cx.new(|cx| DatePickerState::range(window, cx));
        cx.subscribe(&search, |this: &mut Self, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                this.read_logs(cx);
            }
        })
        .detach();
        cx.subscribe(&dates, |this: &mut Self, _, _: &DatePickerEvent, cx| {
            this.read_logs(cx)
        })
        .detach();
        cx.spawn(async move |this, cx| loop {
            let state = cx.background_spawn(async { Snapshot::read() }).await;
            if this
                .update(cx, |this, cx| {
                    if this.state.is_some() && !this.show_logs && !this.loading {
                        this.read_logs(cx);
                    }
                    this.state = Some(state);
                    cx.notify();
                })
                .is_err()
            {
                break;
            }
            cx.background_executor().timer(Duration::from_secs(5)).await;
        })
        .detach();
        let mut view = Self {
            rows: Vec::new(),
            hostname: dns_lookup::get_hostname().unwrap_or_default(),
            state: None,
            show_logs,
            search,
            dates,
            matches: Default::default(),
            log_error: None,
            loading: true,
            generation: Default::default(),
            action_pending: false,
            message: None,
            copied: false,
        };
        view.read_logs(cx);
        view
    }

    fn navigate(&mut self, logs: bool, cx: &mut Context<Self>) {
        self.show_logs = logs;
        self.matches = Default::default();
        self.read_logs(cx);
    }

    fn read_logs(&mut self, cx: &mut Context<Self>) {
        let mut filter = logs::Filter::default();
        let limit = if self.show_logs {
            filter.text = self.search.read(cx).value().to_string();
            if let Date::Range(start, end) = self.dates.read(cx).date() {
                filter.start = start;
                filter.end = end;
            }
            logs::DISPLAY_LIMIT
        } else {
            logs::RECENT
        };
        self.loading = self.show_logs || self.matches.newest.is_empty();
        self.log_error = None;
        let counter = Arc::clone(&self.generation);
        let generation = counter.fetch_add(1, Ordering::Relaxed) + 1;
        cx.notify();
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(160))
                .await;
            if counter.load(Ordering::Relaxed) != generation {
                return;
            }
            let result = cx
                .background_spawn(async move {
                    logs::read(filter, limit, || {
                        counter.load(Ordering::Relaxed) != generation
                    })
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.generation.load(Ordering::Relaxed) != generation {
                    return;
                }
                this.loading = false;
                match result {
                    Ok(entries) => {
                        this.rows.clear();
                        let mut last_day = None;
                        for (index, entry) in entries.newest.iter().enumerate() {
                            if this.show_logs && entry.date != last_day {
                                if let Some(day) = entry.date {
                                    this.rows.push(LogRow::Day(day));
                                }
                                last_day = entry.date;
                            }
                            this.rows.push(LogRow::Event(index));
                        }
                        this.matches = entries;
                    }
                    Err(error) => {
                        this.matches = Default::default();
                        this.log_error = Some(format!("{error:#}"));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn act(&mut self, action: ServiceControl, cx: &mut Context<Self>) {
        if self.action_pending {
            return;
        }
        self.action_pending = true;
        self.message = None;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move { (control_client(action), Snapshot::read()) })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.action_pending = false;
                this.message = Some(result.0.unwrap_or_else(|error| format!("{error:#}")));
                this.state = Some(result.1);
                this.read_logs(cx);
            });
        })
        .detach();
    }

    fn action(
        &self,
        id: &'static str,
        label: &'static str,
        action: ServiceControl,
        cx: &mut Context<Self>,
    ) -> Button {
        Button::new(id)
            .label(label)
            .map(|button| {
                if matches!(action, ServiceControl::Start | ServiceControl::Restart) {
                    button.primary()
                } else {
                    button.outline()
                }
            })
            .disabled(self.action_pending)
            .on_click(cx.listener(move |this, _, _, cx| this.act(action, cx)))
    }

    fn status(&self) -> &'static str {
        match &self.state {
            None => "Checking…",
            Some(s) if !s.installed => "Not installed",
            Some(s) if s.running => "Running",
            Some(_) => "Stopped",
        }
    }

    fn overview(&self, cx: &mut Context<Self>) -> Div {
        let s = self.state.as_ref();
        let ip = s.and_then(|s| s.ip.as_deref());
        let settings = s.and_then(|s| s.settings.as_ref());
        let details = settings.map(ClientSettings::details);
        let auto = s.and_then(|s| s.startup);
        let mut buttons = h_flex().gap_2();
        if s.is_some_and(|s| s.installed) {
            if s.is_some_and(|s| s.running) {
                buttons = buttons
                    .child(self.action("restart", "Restart", ServiceControl::Restart, cx))
                    .child(self.action("stop", "Stop client", ServiceControl::Stop, cx));
            } else {
                buttons =
                    buttons.child(self.action("start", "Start client", ServiceControl::Start, cx));
            }
        }
        let keep_awake = s.and_then(|s| s.keep_awake.clone());
        let keep_awake_settings = Button::new("keep-awake-settings")
            .label("Keep awake settings...")
            .outline()
            .disabled(keep_awake.is_none())
            .on_click(cx.listener(|this, _, _, cx| {
                if let Err(error) = open::that(settings_url(config::local_client_port())) {
                    this.message = Some(format!("Could not open the settings: {error}"));
                    cx.notify();
                }
            }));
        let copy = Button::new("copy-ip")
            .label(if self.copied { "Copied" } else { "Copy IP" })
            .outline()
            .disabled(ip.is_none())
            .on_click(cx.listener(|this, _, _, cx| {
                if let Some(ip) = this.state.as_ref().and_then(|s| s.ip.as_ref()) {
                    cx.write_to_clipboard(ClipboardItem::new_string(ip.clone()));
                    this.copied = true;
                    cx.notify();
                    cx.spawn(async move |this, cx| {
                        cx.background_executor().timer(Duration::from_secs(2)).await;
                        let _ = this.update(cx, |this, cx| {
                            this.copied = false;
                            cx.notify();
                        });
                    })
                    .detach();
                }
            }));
        let os = if cfg!(windows) {
            "Windows"
        } else if cfg!(target_os = "macos") {
            "macOS"
        } else {
            "Linux"
        };
        let startup_label = if cfg!(windows) {
            "Start service with Windows"
        } else if cfg!(target_os = "macos") {
            "Start service with macOS"
        } else {
            "Start service at boot"
        };
        let mut startup = h_flex().w_full().justify_between().gap_3().child(field(
            startup_label,
            match auto {
                Some(true) => "Automatic",
                Some(false) => "Manual",
                None => "Unavailable",
            },
        ));
        if let Some(enabled) = auto {
            use gpui_kit::component::switch::Switch;
            startup = startup.child(
                Switch::new("startup")
                    .checked(enabled)
                    .accessibility_label(startup_label)
                    .color(rgb(0xa0dfc3))
                    .disabled(self.action_pending)
                    .on_click(cx.listener(|this, enabled: &bool, _, cx| {
                        this.act(
                            if *enabled {
                                ServiceControl::EnableStartup
                            } else {
                                ServiceControl::DisableStartup
                            },
                            cx,
                        );
                    })),
            );
        }
        v_flex()
            .gap_4()
            .child(heading("Manage client"))
            .child(muted(format!(
                "{}  ·  {os}  ·  v{}",
                self.hostname,
                env!("CARGO_PKG_VERSION")
            )))
            .child(
                v_flex()
                    .gap_3()
                    .p_5()
                    .bg(rgb(CARD))
                    .rounded_lg()
                    .border_1()
                    .border_color(rgb(BORDER))
                    .child(muted("Local service"))
                    .child(
                        h_flex()
                            .justify_between()
                            .child(
                                h_flex()
                                    .gap_2()
                                    .child(div().size(px(10.)).rounded_full().bg(rgb(
                                        if s.is_some_and(|s| s.running) {
                                            0xa0dfc3
                                        } else {
                                            MUTED
                                        },
                                    )))
                                    .child(div().text_2xl().child(self.status())),
                            )
                            .child(buttons),
                    )
                    .child(rule())
                    .child(
                        h_flex()
                            .gap_4()
                            .child(
                                h_flex()
                                    .flex_1()
                                    .gap_3()
                                    .child(field("Local IP address", ip.unwrap_or("Unavailable")))
                                    .child(copy),
                            )
                            .child(div().flex_1().child(startup)),
                    )
                    .child(rule())
                    .child(
                        h_flex()
                            .gap_4()
                            .child(
                                div().flex_1().child(field(
                                    "Configured port",
                                    details
                                        .map(|s| s.port.to_string())
                                        .unwrap_or_else(|| "Unavailable".into()),
                                )),
                            )
                            .child(div().flex_1().child(field(
                                "Authentication key",
                                details.map_or("Unavailable", |s| {
                                    if s.key_configured {
                                        "Configured"
                                    } else {
                                        "Not configured"
                                    }
                                }),
                            ))),
                    )
                    .child(rule())
                    .child(
                        h_flex()
                            .justify_between()
                            .gap_4()
                            .child(div().min_w_0().child(field(
                                "Keep awake",
                                keep_awake.unwrap_or_else(|| "Not available".into()),
                            )))
                            .child(keep_awake_settings),
                    ),
            )
            .when(
                matches!(settings, Some(ClientSettings::LastKnown(_))),
                |view| {
                    view.child(muted(
                        "Last known settings. The configured port and key status may have changed.",
                    ))
                },
            )
            .when(
                !matches!(settings, Some(ClientSettings::Current(_)))
                    && s.is_some_and(|s| s.installed),
                |view| {
                    view.child(self.action(
                        "read-settings",
                        "Read protected settings…",
                        ServiceControl::RefreshDetails,
                        cx,
                    ))
                },
            )
            .when_some(self.message.clone(), |view, msg| view.child(muted(msg)))
            .child(
                h_flex()
                    .justify_between()
                    .child(div().text_xl().child("Recent logs"))
                    .child(
                        Button::new("all-logs")
                            .ghost()
                            .text_color(rgb(ACCENT))
                            .label("View all logs  →")
                            .on_click(cx.listener(|this, _, _, cx| this.navigate(true, cx))),
                    ),
            )
    }

    fn log_header(&self, cx: &mut Context<Self>) -> Div {
        let today = jiff::ZonedDateTime::now().date();
        v_flex()
            .gap_3()
            .child(
                h_flex()
                    .justify_between()
                    .child(
                        Button::new("overview")
                            .ghost()
                            .label("←  Client overview")
                            .on_click(cx.listener(|this, _, _, cx| this.navigate(false, cx))),
                    )
                    .child(
                        Button::new("refresh")
                            .outline()
                            .label("Refresh")
                            .on_click(cx.listener(|this, _, _, cx| this.read_logs(cx))),
                    ),
            )
            .child(heading("Client logs"))
            .child(muted(format!(
                "{}  ·  Local time  ·  {}",
                self.hostname,
                self.status()
            )))
            .child(
                h_flex()
                    .gap_4()
                    .child(
                        v_flex()
                            .flex_1()
                            .gap_1()
                            .child(muted("Search logs"))
                            .child(Input::new(&self.search).cleanable(true)),
                    )
                    .child(
                        v_flex()
                            .w(px(250.))
                            .gap_1()
                            .child(muted("Date range"))
                            .child(
                                DatePicker::new(&self.dates)
                                    .cleanable(true)
                                    .placeholder("All dates")
                                    .presets(vec![DateRangePreset::range("Today", today, today)]),
                            ),
                    ),
            )
    }
}

fn heading(text: &'static str) -> Div {
    div()
        .text_3xl()
        .font_weight(FontWeight::SEMIBOLD)
        .child(text)
}
fn muted(text: impl Into<SharedString>) -> Div {
    div().text_sm().text_color(rgb(MUTED)).child(text.into())
}
fn field(label: &'static str, value: impl Into<SharedString>) -> Div {
    v_flex()
        .gap_1()
        .child(muted(label))
        .child(div().child(value.into()))
}
fn rule() -> Div {
    div().h(px(1.)).bg(rgb(BORDER))
}

impl Render for ClientWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let content = self.content(cx);
        if cfg!(target_os = "linux")
            && matches!(window.window_decorations(), Decorations::Client { .. })
        {
            v_flex()
                .size_full()
                .child(TitleBar::new().child("Wakezilla"))
                .child(content.flex_1().min_h_0())
        } else {
            content
        }
    }
}

impl ClientWindow {
    fn content(&self, cx: &mut Context<Self>) -> Div {
        let mut view = v_flex()
            .size_full()
            .px_6()
            .py_4()
            .gap_3()
            .bg(rgb(BG))
            .text_color(rgb(INK));
        view = if self.show_logs {
            view.child(self.log_header(cx))
        } else {
            view.child(self.overview(cx))
        };
        if self.loading {
            return view.child(muted("Loading logs…"));
        }
        if let Some(error) = &self.log_error {
            return view.child(muted(error.clone()));
        }
        if self.show_logs {
            let total = self.matches.total;
            view = view.child(muted(if total > logs::DISPLAY_LIMIT {
                format!(
                    "Showing the latest {} of {total} matching events",
                    logs::DISPLAY_LIMIT
                )
            } else {
                format!("{total} {}", if total == 1 { "event" } else { "events" })
            }));
        }
        if self.matches.newest.is_empty() {
            return view.child(muted(if self.show_logs {
                "No events match these filters."
            } else {
                "No client logs yet."
            }));
        }
        if self.show_logs {
            view = view.child(
                h_flex()
                    .gap_3()
                    .px_3()
                    .child(div().w(px(77.)).child(muted("Time")))
                    .child(div().w(px(52.)).child(muted("Level")))
                    .child(muted("Event")),
            );
        }
        view.child(
            uniform_list(
                "log-entries",
                self.rows.len(),
                cx.processor(|this, range: std::ops::Range<usize>, _, _| {
                    range
                        .map(|i| match this.rows[i] {
                            LogRow::Day(day) => div()
                                .w_full()
                                .h(px(42.))
                                .px_3()
                                .flex()
                                .items_center()
                                .bg(rgb(CARD))
                                .child(muted(day.strftime("%A, %b %d, %Y").to_string()))
                                .into_any_element(),
                            LogRow::Event(index) => {
                                let entry = &this.matches.newest[index];
                                let message: SharedString = entry.message.clone().into();
                                h_flex()
                                    .id(("event", index))
                                    .w_full()
                                    .h(px(42.))
                                    .gap_3()
                                    .px_3()
                                    .bg(rgb(0x1a2728))
                                    .border_b_1()
                                    .border_color(rgb(BORDER))
                                    .child(div().w(px(77.)).child(muted(entry.time.clone())))
                                    .child(div().w(px(52.)).child(muted(entry.level.clone())))
                                    .child(
                                        div().flex_1().min_w_0().truncate().child(message.clone()),
                                    )
                                    .tooltip(move |window, cx| {
                                        gpui_kit::component::tooltip::Tooltip::new(message.clone())
                                            .build(window, cx)
                                    })
                                    .into_any_element()
                            }
                        })
                        .collect::<Vec<_>>()
                }),
            )
            .w_full()
            .flex_1()
            .min_h_0(),
        )
    }
}
