use std::{
    collections::HashMap,
    io,
    time::{Duration, Instant},
};

use anyhow::{anyhow, Context, Result};
use crossterm::{
    event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers},
    execute,
    terminal::{disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen},
};
use futures_util::{stream, StreamExt};
use ratatui::{
    backend::CrosstermBackend,
    layout::{Constraint, Direction, Layout, Rect},
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, Cell, Paragraph, Row, Table, TableState, Wrap},
    Frame, Terminal,
};
use reqwest::{Client, Response, StatusCode};
use serde::Deserialize;
use wakezilla_common::{
    AccessHistory, DeleteMachinePayload, Machine, RemoteTurnOff, RemoteTurnOffRefusal,
};

use crate::access_log::now_millis;

const BASE: ratatui::style::Color = ratatui::style::Color::Rgb(30, 30, 46);
const TEXT: ratatui::style::Color = ratatui::style::Color::Rgb(205, 214, 244);
const SUBTEXT: ratatui::style::Color = ratatui::style::Color::Rgb(166, 173, 200);
const SURFACE: ratatui::style::Color = ratatui::style::Color::Rgb(88, 91, 112);
const BLUE: ratatui::style::Color = ratatui::style::Color::Rgb(137, 180, 250);
const GREEN: ratatui::style::Color = ratatui::style::Color::Rgb(166, 227, 161);
const RED: ratatui::style::Color = ratatui::style::Color::Rgb(243, 139, 168);
const YELLOW: ratatui::style::Color = ratatui::style::Color::Rgb(249, 226, 175);
const MAUVE: ratatui::style::Color = ratatui::style::Color::Rgb(203, 166, 247);

const FORCE_QUESTION_TIMEOUT: Duration = Duration::from_secs(10);
/// Longer than a double tap and than the repeat delay of a held key.
const FORCE_KEY_PAUSE: Duration = Duration::from_secs(1);

pub struct TuiConfig {
    pub api_base_url: String,
}

#[derive(Clone)]
struct ApiClient {
    base_url: String,
    http: Client,
}

impl ApiClient {
    fn new(base_url: String) -> Result<Self> {
        let trimmed = base_url.trim_end_matches('/').to_string();
        if trimmed.is_empty() {
            return Err(anyhow!("TUI API URL cannot be empty"));
        }

        let http = Client::builder()
            .timeout(Duration::from_secs(3))
            .build()
            .context("failed to create TUI HTTP client")?;

        Ok(Self {
            base_url: trimmed,
            http,
        })
    }

    fn url(&self, path: &str) -> String {
        format!("{}/{}", self.base_url, path.trim_start_matches('/'))
    }

    async fn list_machines(&self) -> Result<Vec<Machine>> {
        let response = self
            .http
            .get(self.url("/api/machines"))
            .send()
            .await
            .context("failed to request /api/machines")?;

        json_response(response)
            .await
            .context("failed to decode /api/machines response")
    }

    async fn access_history(&self, mac: &str) -> Result<AccessHistory> {
        let response = self
            .http
            .get(self.url(&format!("/api/machines/{mac}/access-history")))
            .send()
            .await
            .with_context(|| format!("failed to request access history for {mac}"))?;

        json_response(response)
            .await
            .with_context(|| format!("failed to decode access history for {mac}"))
    }

    async fn is_machine_on(&self, mac: &str) -> Result<bool> {
        #[derive(Deserialize)]
        struct StatusBody {
            is_on: bool,
        }

        let response = self
            .http
            .get(self.url(&format!("/api/machines/{mac}/is-on")))
            .send()
            .await
            .with_context(|| format!("failed to request status for {mac}"))?;

        let status: StatusBody = json_response(response)
            .await
            .with_context(|| format!("failed to decode status for {mac}"))?;
        Ok(status.is_on)
    }

    async fn wake_machine(&self, mac: &str) -> Result<String> {
        let response = self
            .http
            .post(self.url(&format!("/api/machines/{mac}/wake")))
            .send()
            .await
            .with_context(|| format!("failed to request wake for {mac}"))?;
        action_message(response).await
    }

    async fn turn_off_machine(&self, mac: &str, force: bool) -> Result<TurnOffAnswer> {
        let mut request = self
            .http
            .post(self.url(&format!("/api/machines/{mac}/remote-turn-off")))
            // The proxy can wait 5 seconds for each of two requests to the machine.
            .timeout(Duration::from_secs(12));
        if force {
            request = request.json(&RemoteTurnOff { force });
        }
        let response = request
            .send()
            .await
            .with_context(|| format!("failed to request remote-turn-off for {mac}"))?;
        if response.status() == StatusCode::CONFLICT {
            let refusal = response.json().await.context("invalid JSON response")?;
            return Ok(TurnOffAnswer::Refused(refusal));
        }
        action_message(response).await.map(TurnOffAnswer::Sent)
    }

    async fn delete_machine(&self, mac: &str) -> Result<String> {
        #[derive(Deserialize)]
        struct StatusBody {
            status: String,
        }

        let response = self
            .http
            .delete(self.url("/api/machines/delete"))
            .json(&DeleteMachinePayload {
                mac: mac.to_string(),
            })
            .send()
            .await
            .with_context(|| format!("failed to delete {mac}"))?;

        let body: StatusBody = json_response(response)
            .await
            .with_context(|| format!("failed to decode delete response for {mac}"))?;
        Ok(body.status)
    }

    async fn statuses_for(&self, machines: &[Machine]) -> HashMap<String, Option<bool>> {
        stream::iter(machines.iter().map(|machine| machine.mac.clone()))
            .map(|mac| {
                let client = self.clone();
                async move {
                    let status = client.is_machine_on(&mac).await.ok();
                    (mac, status)
                }
            })
            .buffer_unordered(8)
            .collect()
            .await
    }
}

enum TurnOffAnswer {
    Sent(String),
    Refused(RemoteTurnOffRefusal),
}

async fn action_message(response: Response) -> Result<String> {
    #[derive(Deserialize)]
    struct MessageBody {
        message: String,
    }

    let body: MessageBody = json_response(response).await?;
    Ok(body.message)
}

async fn json_response<T>(response: Response) -> Result<T>
where
    T: serde::de::DeserializeOwned,
{
    let status = response.status();
    if !status.is_success() {
        let body = response.text().await.unwrap_or_default();
        return Err(anyhow!("HTTP {status}: {body}"));
    }

    response.json::<T>().await.context("invalid JSON response")
}

#[derive(Clone, Copy)]
enum MessageLevel {
    Info,
    Success,
    Error,
}

struct StatusMessage {
    text: String,
    level: MessageLevel,
    created_at: Instant,
}

/// The machine refused to turn off. The same key again forces it.
struct ForceQuestion {
    mac: String,
    refusal: RemoteTurnOffRefusal,
    asked_at: Instant,
    last_t: Instant,
}

struct App {
    client: ApiClient,
    machines: Vec<Machine>,
    statuses: HashMap<String, Option<bool>>,
    access_history: Option<AccessHistory>,
    selected: usize,
    loading: bool,
    should_quit: bool,
    confirm_delete: bool,
    force_question: Option<ForceQuestion>,
    message: Option<StatusMessage>,
    last_refresh: Instant,
}

impl App {
    fn new(client: ApiClient) -> Self {
        Self {
            client,
            machines: Vec::new(),
            statuses: HashMap::new(),
            access_history: None,
            selected: 0,
            loading: true,
            should_quit: false,
            confirm_delete: false,
            force_question: None,
            message: None,
            last_refresh: Instant::now() - Duration::from_secs(31),
        }
    }

    fn selected_machine(&self) -> Option<&Machine> {
        self.machines.get(self.selected)
    }

    fn open_force_question(&self) -> Option<&ForceQuestion> {
        let machine = self.selected_machine()?;
        self.force_question.as_ref().filter(|question| {
            question.mac == machine.mac && question.asked_at.elapsed() < FORCE_QUESTION_TIMEOUT
        })
    }

    fn next(&mut self) {
        if !self.machines.is_empty() {
            self.selected = (self.selected + 1) % self.machines.len();
        }
    }

    fn previous(&mut self) {
        if !self.machines.is_empty() {
            self.selected = if self.selected == 0 {
                self.machines.len() - 1
            } else {
                self.selected - 1
            };
        }
    }

    fn set_message(&mut self, text: impl Into<String>, level: MessageLevel) {
        self.message = Some(StatusMessage {
            text: text.into(),
            level,
            created_at: Instant::now(),
        });
    }

    fn current_message(&self) -> Option<&StatusMessage> {
        self.message
            .as_ref()
            .filter(|message| message.created_at.elapsed() < Duration::from_secs(5))
    }

    async fn load_selected_history(&mut self) {
        let Some(mac) = self.selected_machine().map(|machine| machine.mac.clone()) else {
            self.access_history = None;
            return;
        };
        self.access_history = self.client.access_history(&mac).await.ok();
    }

    async fn refresh(&mut self) {
        self.loading = true;
        match self.client.list_machines().await {
            Ok(machines) => {
                self.machines = machines;
                if self.selected >= self.machines.len() {
                    self.selected = self.machines.len().saturating_sub(1);
                }
                self.statuses = self.client.statuses_for(&self.machines).await;
                self.load_selected_history().await;
                self.loading = false;
                self.last_refresh = Instant::now();
                self.set_message("Loaded machines", MessageLevel::Success);
            }
            Err(error) => {
                self.loading = false;
                self.set_message(format!("API error: {error}"), MessageLevel::Error);
            }
        }
    }

    async fn refresh_if_due(&mut self) {
        // A slow refresh would hide the question while its time runs.
        if self.open_force_question().is_some() {
            return;
        }
        if self.last_refresh.elapsed() >= Duration::from_secs(30) {
            self.refresh().await;
        }
    }

    async fn wake_selected(&mut self) {
        let Some(mac) = self.selected_machine().map(|machine| machine.mac.clone()) else {
            self.set_message("No machine selected", MessageLevel::Info);
            return;
        };

        match self.client.wake_machine(&mac).await {
            Ok(message) => self.set_message(message, MessageLevel::Success),
            Err(error) => self.set_message(format!("Wake failed: {error}"), MessageLevel::Error),
        }
    }

    async fn turn_off_selected(&mut self, force: bool) {
        let Some(mac) = self.selected_machine().map(|machine| machine.mac.clone()) else {
            self.set_message("No machine selected", MessageLevel::Info);
            return;
        };

        match self.client.turn_off_machine(&mac, force).await {
            Ok(TurnOffAnswer::Sent(message)) => self.set_message(message, MessageLevel::Success),
            Ok(TurnOffAnswer::Refused(refusal)) => {
                let now = Instant::now();
                self.force_question = Some(ForceQuestion {
                    mac,
                    refusal,
                    asked_at: now,
                    last_t: now,
                });
            }
            Err(error) => {
                self.set_message(format!("Turn off failed: {error}"), MessageLevel::Error)
            }
        }
    }

    async fn delete_selected(&mut self) {
        let Some(mac) = self.selected_machine().map(|machine| machine.mac.clone()) else {
            self.set_message("No machine selected", MessageLevel::Info);
            return;
        };

        match self.client.delete_machine(&mac).await {
            Ok(message) => {
                self.set_message(message, MessageLevel::Success);
                self.refresh().await;
            }
            Err(error) => self.set_message(format!("Delete failed: {error}"), MessageLevel::Error),
        }
    }
}

struct TerminalRestore;

impl Drop for TerminalRestore {
    fn drop(&mut self) {
        let _ = disable_raw_mode();
        let _ = execute!(io::stdout(), LeaveAlternateScreen);
    }
}

pub async fn run(config: TuiConfig) -> Result<()> {
    let client = ApiClient::new(config.api_base_url)?;
    let mut app = App::new(client);

    enable_raw_mode().context("failed to enable terminal raw mode")?;
    execute!(io::stdout(), EnterAlternateScreen).context("failed to enter alternate screen")?;
    let _restore = TerminalRestore;

    let backend = CrosstermBackend::new(io::stdout());
    let mut terminal = Terminal::new(backend).context("failed to create terminal backend")?;
    terminal.clear().context("failed to clear terminal")?;

    app.refresh().await;

    while !app.should_quit {
        terminal
            .draw(|frame| render(frame, &app))
            .context("failed to draw TUI frame")?;

        if event::poll(Duration::from_millis(100)).context("failed to poll terminal events")? {
            if let Event::Key(key) = event::read().context("failed to read terminal event")? {
                handle_key(&mut app, key).await;
            }
        }

        app.refresh_if_due().await;
    }

    terminal.show_cursor().context("failed to show cursor")?;
    Ok(())
}

async fn handle_key(app: &mut App, key: KeyEvent) {
    // Windows also reports key releases. One must not count as a second press.
    if key.kind == KeyEventKind::Release {
        return;
    }

    if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
        app.should_quit = true;
        return;
    }

    let question_is_open = app.open_force_question().is_some();
    if let Some(mut question) = app.force_question.take().filter(|_| question_is_open) {
        if key.code != KeyCode::Char('t') {
            app.set_message("Turn off cancelled", MessageLevel::Info);
        } else if question.last_t.elapsed() < FORCE_KEY_PAUSE {
            question.last_t = Instant::now();
            app.force_question = Some(question);
        } else {
            app.turn_off_selected(true).await;
        }
        return;
    }

    if app.confirm_delete {
        match key.code {
            KeyCode::Char('y') | KeyCode::Char('Y') => {
                app.confirm_delete = false;
                app.delete_selected().await;
            }
            _ => {
                app.confirm_delete = false;
                app.set_message("Delete cancelled", MessageLevel::Info);
            }
        }
        return;
    }

    match key.code {
        KeyCode::Char('q') | KeyCode::Esc => app.should_quit = true,
        KeyCode::Char('j') | KeyCode::Down => {
            app.next();
            app.load_selected_history().await;
        }
        KeyCode::Char('k') | KeyCode::Up => {
            app.previous();
            app.load_selected_history().await;
        }
        KeyCode::Char('r') => app.refresh().await,
        KeyCode::Char('w') => app.wake_selected().await,
        KeyCode::Char('t') => app.turn_off_selected(false).await,
        KeyCode::Char('d') if app.selected_machine().is_some() => {
            app.confirm_delete = true;
        }
        _ => {}
    }
}

fn render(frame: &mut Frame, app: &App) {
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(3),
            Constraint::Min(8),
            Constraint::Length(2),
        ])
        .split(frame.area());

    render_header(frame, chunks[0], app);
    render_body(frame, chunks[1], app);
    render_footer(frame, chunks[2], app);

    if app.confirm_delete {
        render_delete_overlay(frame, frame.area());
    }
    if let Some(question) = app.open_force_question() {
        render_force_overlay(frame, frame.area(), &question.refusal);
    }
}

fn render_header(frame: &mut Frame, area: Rect, app: &App) {
    let status = if app.loading { "loading" } else { "ready" };
    let title = Line::from(vec![
        Span::styled(
            " Wakezilla TUI ",
            Style::default().fg(MAUVE).add_modifier(Modifier::BOLD),
        ),
        Span::styled(format!(" {status} "), Style::default().fg(SUBTEXT)),
    ]);

    let header = Paragraph::new(title).block(
        Block::default()
            .borders(Borders::ALL)
            .border_style(Style::default().fg(SURFACE)),
    );
    frame.render_widget(header, area);
}

fn render_body(frame: &mut Frame, area: Rect, app: &App) {
    let chunks = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Percentage(55), Constraint::Percentage(45)])
        .split(area);

    render_machine_table(frame, chunks[0], app);
    render_machine_detail(frame, chunks[1], app);
}

fn render_machine_table(frame: &mut Frame, area: Rect, app: &App) {
    let rows = app.machines.iter().map(|machine| {
        let status = match app.statuses.get(&machine.mac).copied().flatten() {
            Some(true) => Span::styled(
                "ON ",
                Style::default().fg(GREEN).add_modifier(Modifier::BOLD),
            ),
            Some(false) => Span::styled("OFF", Style::default().fg(RED)),
            None => Span::styled(" ? ", Style::default().fg(YELLOW)),
        };

        Row::new(vec![
            Cell::from(status),
            Cell::from(machine.name.clone()),
            Cell::from(machine.ip.clone()),
            Cell::from(machine.mac.clone()),
        ])
    });

    let table = Table::new(
        rows,
        [
            Constraint::Length(5),
            Constraint::Percentage(30),
            Constraint::Percentage(25),
            Constraint::Percentage(40),
        ],
    )
    .header(
        Row::new(vec!["State", "Name", "IP", "MAC"])
            .style(Style::default().fg(BLUE).add_modifier(Modifier::BOLD)),
    )
    .block(
        Block::default()
            .borders(Borders::ALL)
            .border_style(Style::default().fg(SURFACE))
            .title(" Machines ")
            .title_style(Style::default().fg(BLUE)),
    )
    .row_highlight_style(
        Style::default()
            .bg(BASE)
            .fg(TEXT)
            .add_modifier(Modifier::BOLD),
    );

    let mut table_state = TableState::default();
    if !app.machines.is_empty() {
        table_state.select(Some(app.selected));
    }

    frame.render_stateful_widget(table, area, &mut table_state);
}

fn render_machine_detail(frame: &mut Frame, area: Rect, app: &App) {
    let Some(machine) = app.selected_machine() else {
        let empty =
            Paragraph::new("No machines loaded. Start `wakezilla proxy-server`, then press r.")
                .style(Style::default().fg(SUBTEXT))
                .wrap(Wrap { trim: false })
                .block(
                    Block::default()
                        .borders(Borders::ALL)
                        .border_style(Style::default().fg(SURFACE))
                        .title(" Detail "),
                );
        frame.render_widget(empty, area);
        return;
    };

    let forwards = if machine.port_forwards.is_empty() {
        vec![Line::from(Span::styled(
            "No port forwards",
            Style::default().fg(SUBTEXT),
        ))]
    } else {
        machine
            .port_forwards
            .iter()
            .map(|forward| {
                let name = forward.name.as_deref().unwrap_or("unnamed");
                Line::from(vec![
                    Span::styled(name.to_string(), Style::default().fg(TEXT)),
                    Span::raw("  "),
                    Span::styled(
                        format!("{} → {}", forward.local_port, forward.target_port),
                        Style::default().fg(SUBTEXT),
                    ),
                ])
            })
            .collect()
    };

    let mut lines = vec![
        Line::from(vec![
            Span::styled("Name: ", label_style()),
            Span::raw(&machine.name),
        ]),
        Line::from(vec![
            Span::styled("MAC:  ", label_style()),
            Span::raw(&machine.mac),
        ]),
        Line::from(vec![
            Span::styled("IP:   ", label_style()),
            Span::raw(&machine.ip),
        ]),
        Line::from(vec![
            Span::styled("Can turn off: ", label_style()),
            Span::raw(if machine.can_be_turned_off {
                "yes"
            } else {
                "no"
            }),
        ]),
        Line::from(vec![
            Span::styled("Turn off port: ", label_style()),
            Span::raw(
                machine
                    .turn_off_port
                    .map(|port| port.to_string())
                    .unwrap_or_else(|| "not configured".to_string()),
            ),
        ]),
        Line::from(vec![
            Span::styled("Inactivity: ", label_style()),
            Span::raw(format!("{} min", machine.inactivity_period)),
        ]),
        Line::from(""),
        Line::from(Span::styled(
            "Port forwards",
            Style::default().fg(MAUVE).add_modifier(Modifier::BOLD),
        )),
    ];
    lines.extend(forwards);

    lines.push(Line::from(""));
    lines.push(Line::from(Span::styled(
        "Access history (last 14 days)",
        Style::default().fg(MAUVE).add_modifier(Modifier::BOLD),
    )));
    lines.extend(access_history_lines(app.access_history.as_ref()));

    let detail = Paragraph::new(lines).wrap(Wrap { trim: false }).block(
        Block::default()
            .borders(Borders::ALL)
            .border_style(Style::default().fg(SURFACE))
            .title(" Detail ")
            .title_style(Style::default().fg(MAUVE)),
    );

    frame.render_widget(detail, area);
}

fn label_style() -> Style {
    Style::default().fg(BLUE).add_modifier(Modifier::BOLD)
}

fn access_history_lines(history: Option<&AccessHistory>) -> Vec<Line<'static>> {
    let Some(history) = history else {
        return vec![Line::from(Span::styled(
            "No data",
            Style::default().fg(SUBTEXT),
        ))];
    };

    if history.services.is_empty() {
        return vec![Line::from(Span::styled(
            "No access records",
            Style::default().fg(SUBTEXT),
        ))];
    }

    let mut lines = Vec::new();
    for svc in &history.services {
        let name = svc.name.clone().unwrap_or_else(|| "unnamed".to_string());
        let total = svc.timestamps.len();
        let last = svc
            .timestamps
            .iter()
            .max()
            .map(|&ts| relative_time(ts))
            .unwrap_or_else(|| "never".to_string());

        lines.push(Line::from(vec![
            Span::styled(name, Style::default().fg(TEXT).add_modifier(Modifier::BOLD)),
            Span::raw("  "),
            Span::styled(format!("{total}×"), Style::default().fg(GREEN)),
            Span::raw("  "),
            Span::styled(format!("last {last}"), Style::default().fg(SUBTEXT)),
        ]));
        lines.push(Line::from(Span::styled(
            format!("  {}", sparkline(&svc.timestamps, 14)),
            Style::default().fg(BLUE),
        )));
    }
    lines
}

fn relative_time(ts_millis: i64) -> String {
    let diff = (now_millis() - ts_millis).max(0) / 1000;
    if diff < 60 {
        format!("{diff}s ago")
    } else if diff < 3600 {
        format!("{}m ago", diff / 60)
    } else if diff < 86_400 {
        format!("{}h ago", diff / 3600)
    } else {
        format!("{}d ago", diff / 86_400)
    }
}

// Day-bucketed counts as unicode bars; today is the rightmost cell.
fn sparkline(timestamps: &[i64], days: usize) -> String {
    const BARS: [char; 8] = ['▁', '▂', '▃', '▄', '▅', '▆', '▇', '█'];
    const MS_PER_DAY: i64 = 86_400_000;

    let today = now_millis() / MS_PER_DAY;
    let mut counts = vec![0u32; days];
    for &ts in timestamps {
        let offset = today - (ts / MS_PER_DAY);
        if offset >= 0 && (offset as usize) < days {
            counts[days - 1 - offset as usize] += 1;
        }
    }

    let max = counts.iter().copied().max().unwrap_or(0);
    if max == 0 {
        return "·".repeat(days);
    }

    counts
        .iter()
        .map(|&c| {
            if c == 0 {
                ' '
            } else {
                let idx = ((c as usize * (BARS.len() - 1)) / max as usize).min(BARS.len() - 1);
                BARS[idx]
            }
        })
        .collect()
}

fn render_footer(frame: &mut Frame, area: Rect, app: &App) {
    let line = if let Some(message) = app.current_message() {
        let color = match message.level {
            MessageLevel::Info => BLUE,
            MessageLevel::Success => GREEN,
            MessageLevel::Error => RED,
        };
        Line::from(Span::styled(
            message.text.clone(),
            Style::default().fg(color),
        ))
    } else {
        Line::from(Span::styled(
            "j/k move │ r refresh │ w wake │ t turn off │ d delete │ q quit",
            Style::default().fg(SUBTEXT),
        ))
    };

    frame.render_widget(Paragraph::new(line), area);
}

fn render_delete_overlay(frame: &mut Frame, area: Rect) {
    let popup = centered_rect(48, 7, area);
    frame.render_widget(ratatui::widgets::Clear, popup);

    let content = Paragraph::new(vec![
        Line::from(""),
        Line::from(Span::styled(
            "Delete selected machine?",
            Style::default().fg(YELLOW).add_modifier(Modifier::BOLD),
        )),
        Line::from(""),
        Line::from(vec![
            Span::styled(
                " y ",
                Style::default().fg(GREEN).add_modifier(Modifier::BOLD),
            ),
            Span::raw("delete  "),
            Span::styled(
                " any other key ",
                Style::default().fg(RED).add_modifier(Modifier::BOLD),
            ),
            Span::raw("cancel"),
        ]),
    ])
    .alignment(ratatui::layout::Alignment::Center)
    .block(
        Block::default()
            .borders(Borders::ALL)
            .border_style(Style::default().fg(YELLOW))
            .title(" Confirm "),
    );

    frame.render_widget(content, popup);
}

fn render_force_overlay(frame: &mut Frame, area: Rect, refusal: &RemoteTurnOffRefusal) {
    const MAX_REASONS: usize = 6;

    let mut lines = vec![
        Line::from(""),
        Line::from(Span::styled(
            refusal.message.clone(),
            Style::default().fg(YELLOW).add_modifier(Modifier::BOLD),
        )),
    ];
    lines.extend(
        refusal
            .reasons
            .iter()
            .take(MAX_REASONS)
            .map(|reason| Line::from(Span::styled(reason.clone(), Style::default().fg(TEXT)))),
    );
    if refusal.reasons.len() > MAX_REASONS {
        let hidden = refusal.reasons.len() - MAX_REASONS;
        lines.push(Line::from(format!("and {hidden} more")));
    }
    lines.push(Line::from(""));
    lines.push(Line::from(vec![
        Span::styled(" t ", Style::default().fg(RED).add_modifier(Modifier::BOLD)),
        Span::raw("turn off anyway  "),
        Span::styled(
            " any other key ",
            Style::default().fg(GREEN).add_modifier(Modifier::BOLD),
        ),
        Span::raw("cancel"),
    ]));

    let popup = centered_rect(64, lines.len() as u16 + 2, area);
    frame.render_widget(ratatui::widgets::Clear, popup);
    let content = Paragraph::new(lines)
        .alignment(ratatui::layout::Alignment::Center)
        .block(
            Block::default()
                .borders(Borders::ALL)
                .border_style(Style::default().fg(YELLOW))
                .title(" Confirm "),
        );
    frame.render_widget(content, popup);
}

fn centered_rect(width: u16, height: u16, area: Rect) -> Rect {
    let x = area.x + area.width.saturating_sub(width) / 2;
    let y = area.y + area.height.saturating_sub(height) / 2;
    Rect::new(x, y, width.min(area.width), height.min(area.height))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        extract::{Path, State},
        routing::{get, post},
        Router,
    };
    use ratatui::backend::TestBackend;
    use serde_json::{json, Value};
    use std::sync::{Arc, Mutex};

    /// Refuses every shutdown without `force` and records `(mac, body)`.
    #[derive(Clone, Default)]
    struct FakeApi {
        turn_offs: Arc<Mutex<Vec<(String, String)>>>,
    }

    impl FakeApi {
        async fn turn_off(
            State(api): State<Self>,
            Path(mac): Path<String>,
            body: String,
        ) -> (axum::http::StatusCode, axum::Json<Value>) {
            let force = body == r#"{"force":true}"#;
            api.turn_offs.lock().unwrap().push((mac, body));
            if force {
                return (
                    axum::http::StatusCode::OK,
                    axum::Json(json!({"message": "Sent"})),
                );
            }
            let refusal = json!({
                "message": "NAS is still working", "state": "busy",
                "reasons": ["process rsync"]
            });
            (axum::http::StatusCode::CONFLICT, axum::Json(refusal))
        }

        async fn machines() -> axum::Json<Value> {
            let machine = |name, mac| {
                json!({
                    "name": name, "mac": mac, "ip": "192.0.2.1", "description": null,
                    "turn_off_port": 9, "can_be_turned_off": true,
                    "inactivity_period": 0, "port_forwards": []
                })
            };
            axum::Json(json!([
                machine("NAS", "nas"),
                machine("Desktop", "desktop")
            ]))
        }

        /// The TUI with two machines loaded and the first one selected.
        async fn start() -> (Self, App) {
            let api = Self::default();
            let router = Router::new()
                .route("/api/machines", get(Self::machines))
                .route("/api/machines/:mac/remote-turn-off", post(Self::turn_off))
                .with_state(api.clone());
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let url = format!("http://{}", listener.local_addr().unwrap());
            tokio::spawn(async move { axum::serve(listener, router).await });
            let mut app = App::new(ApiClient::new(url).unwrap());
            app.refresh().await;
            assert_eq!(app.machines.len(), 2);
            (api, app)
        }

        fn turn_offs(&self) -> Vec<(String, String)> {
            self.turn_offs.lock().unwrap().clone()
        }
    }

    async fn press(app: &mut App, code: KeyCode) {
        handle_key(app, KeyEvent::new(code, KeyModifiers::NONE)).await;
    }

    /// Moves the open question back in time.
    fn wait(app: &mut App, millis: u64) {
        let question = app.force_question.as_mut().unwrap();
        question.asked_at -= Duration::from_millis(millis);
        question.last_t -= Duration::from_millis(millis);
    }

    fn screen(app: &App) -> String {
        let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
        terminal.draw(|frame| render(frame, app)).unwrap();
        terminal.backend().to_string()
    }

    fn normal(mac: &str) -> (String, String) {
        (mac.into(), String::new())
    }

    fn forced(mac: &str) -> (String, String) {
        (mac.into(), r#"{"force":true}"#.into())
    }

    #[tokio::test]
    async fn a_busy_machine_shows_the_reasons_and_a_second_t_forces() {
        let (api, mut app) = FakeApi::start().await;
        press(&mut app, KeyCode::Char('t')).await;
        let shown = screen(&app);
        assert!(shown.contains("NAS is still working"), "{shown}");
        assert!(shown.contains("process rsync"), "{shown}");

        wait(&mut app, 1_000);
        press(&mut app, KeyCode::Char('t')).await;
        assert_eq!(api.turn_offs(), [normal("nas"), forced("nas")]);
        assert!(!screen(&app).contains("still working"));
    }

    #[tokio::test]
    async fn any_other_key_cancels_and_does_nothing_else() {
        for key in [KeyCode::Char('q'), KeyCode::Esc, KeyCode::Char('d')] {
            let (api, mut app) = FakeApi::start().await;
            press(&mut app, KeyCode::Char('t')).await;
            press(&mut app, key).await;
            assert!(!app.should_quit);
            assert!(!app.confirm_delete);
            assert!(!screen(&app).contains("still working"));

            press(&mut app, KeyCode::Char('t')).await;
            assert_eq!(api.turn_offs(), [normal("nas"), normal("nas")]);
        }
    }

    #[tokio::test]
    async fn a_selection_change_cancels() {
        let (api, mut app) = FakeApi::start().await;
        press(&mut app, KeyCode::Char('t')).await;
        // A refresh can move the selection to another machine.
        app.next();
        assert!(!screen(&app).contains("still working"));
        press(&mut app, KeyCode::Char('t')).await;
        assert_eq!(api.turn_offs(), [normal("nas"), normal("desktop")]);
    }

    #[tokio::test]
    async fn the_question_expires_after_ten_seconds() {
        let (api, mut app) = FakeApi::start().await;
        press(&mut app, KeyCode::Char('t')).await;
        wait(&mut app, 10_000);
        assert!(!screen(&app).contains("still working"));
        press(&mut app, KeyCode::Char('t')).await;
        assert_eq!(api.turn_offs(), [normal("nas"), normal("nas")]);
    }

    #[tokio::test]
    async fn a_double_tap_or_a_held_key_does_not_force() {
        let (api, mut app) = FakeApi::start().await;
        press(&mut app, KeyCode::Char('t')).await;
        for pause in [0, 500, 900, 900] {
            wait(&mut app, pause);
            press(&mut app, KeyCode::Char('t')).await;
            assert_eq!(api.turn_offs(), [normal("nas")]);
            assert!(screen(&app).contains("NAS is still working"));
        }
        wait(&mut app, 1_000);
        press(&mut app, KeyCode::Char('t')).await;
        assert_eq!(api.turn_offs(), [normal("nas"), forced("nas")]);
    }

    #[tokio::test]
    async fn the_automatic_refresh_waits_for_the_question() {
        let (_api, mut app) = FakeApi::start().await;
        press(&mut app, KeyCode::Char('t')).await;
        app.last_refresh -= Duration::from_secs(31);
        app.refresh_if_due().await;
        assert!(app.last_refresh.elapsed() >= Duration::from_secs(31));

        wait(&mut app, 10_000);
        app.refresh_if_due().await;
        assert!(app.last_refresh.elapsed() < Duration::from_secs(31));
    }

    /// Windows also reports the release of each key.
    #[tokio::test]
    async fn releasing_the_key_does_not_confirm() {
        let (api, mut app) = FakeApi::start().await;
        press(&mut app, KeyCode::Char('t')).await;
        let release = KeyEvent::new_with_kind(
            KeyCode::Char('t'),
            KeyModifiers::NONE,
            event::KeyEventKind::Release,
        );
        handle_key(&mut app, release).await;
        assert_eq!(api.turn_offs(), [normal("nas")]);
        assert!(screen(&app).contains("NAS is still working"));
    }
}
