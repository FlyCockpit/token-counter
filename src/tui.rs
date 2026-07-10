//! ratatui dashboard for configuring aliases and watching token usage.

use std::io::{self, Stdout};
use std::time::Duration;

use anyhow::{Context, Result};
use crossterm::event::{self, Event, KeyCode, KeyEvent, KeyModifiers};
use crossterm::execute;
use crossterm::terminal::{
    EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
};
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Cell, Clear, Paragraph, Row, Table, Wrap};

use crate::config::{AliasConfig, Config, ProxySetup};
use crate::openrouter::{ModelSuggestion, OpenRouterClient, bundled_model_suggestions};
use crate::proxy::{MetricsStore, ProxyServers, start_servers};
use tokio::sync::mpsc;

pub async fn run() -> Result<()> {
    let config = Config::load()?;
    let mut app = App::new(config)?;
    app.start_servers().await;
    app.start_model_fetch();

    let mut terminal = TerminalSession::enter()?;
    let result = run_loop(&mut terminal.terminal, &mut app).await;
    drop(terminal);
    if let Some(servers) = app.servers.take() {
        servers.shutdown().await;
    }
    result
}

async fn run_loop(terminal: &mut Terminal<CrosstermBackend<Stdout>>, app: &mut App) -> Result<()> {
    loop {
        app.drain_background_events();
        terminal.draw(|frame| app.render(frame))?;
        if event::poll(Duration::from_millis(100)).context("polling terminal events")?
            && let Event::Key(key) = event::read().context("reading terminal event")?
        {
            match app.handle_key(key) {
                Action::None => {}
                Action::Quit => break,
                Action::Save => app.save(),
                Action::RestartServers => app.restart_servers().await,
                Action::FetchModels => app.start_model_fetch(),
            }
        }
    }
    Ok(())
}

struct TerminalSession {
    terminal: Terminal<CrosstermBackend<Stdout>>,
}

impl TerminalSession {
    fn enter() -> Result<Self> {
        enable_raw_mode().context("enabling terminal raw mode")?;
        let mut stdout = io::stdout();
        execute!(stdout, EnterAlternateScreen).context("entering alternate screen")?;
        let backend = CrosstermBackend::new(stdout);
        let terminal = Terminal::new(backend).context("creating terminal")?;
        Ok(Self { terminal })
    }
}

impl Drop for TerminalSession {
    fn drop(&mut self) {
        let _ = disable_raw_mode();
        let _ = execute!(self.terminal.backend_mut(), LeaveAlternateScreen);
        let _ = self.terminal.show_cursor();
    }
}

struct App {
    config: Config,
    setup_name: String,
    setup: ProxySetup,
    suggestions: Vec<ModelSuggestion>,
    metrics: MetricsStore,
    servers: Option<ProxyServers>,
    mode: Mode,
    selected_alias: usize,
    toast: Option<String>,
    model_fetch: Option<mpsc::UnboundedReceiver<ModelFetchResult>>,
    fetching_models: bool,
}

struct ModelFetchResult {
    result: std::result::Result<Vec<ModelSuggestion>, String>,
    api_key_env: String,
}

#[derive(Debug, Clone)]
enum Mode {
    Dashboard,
    ModelPicker { query: String, selected: usize },
    AliasInput { name: String },
    Help,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Action {
    None,
    Quit,
    Save,
    RestartServers,
    FetchModels,
}

impl App {
    fn new(config: Config) -> Result<Self> {
        let (setup_name, setup) = config.active_setup()?;
        let mut app = Self {
            config: config.clone(),
            setup_name: setup_name.to_string(),
            setup: setup.clone(),
            suggestions: bundled_model_suggestions(),
            metrics: MetricsStore::new(),
            servers: None,
            mode: Mode::Dashboard,
            selected_alias: 0,
            toast: None,
            model_fetch: None,
            fetching_models: false,
        };
        app.merge_current_model_suggestion();
        Ok(app)
    }

    async fn start_servers(&mut self) {
        match start_servers(&self.setup, &self.config.openrouter, self.metrics.clone()).await {
            Ok(servers) => {
                self.servers = Some(servers);
                self.toast = Some("proxies listening".to_string());
            }
            Err(err) => {
                self.servers = None;
                self.toast = Some(format!("proxy start failed: {err}"));
            }
        }
    }

    async fn restart_servers(&mut self) {
        if let Some(servers) = self.servers.take() {
            servers.shutdown().await;
        }
        self.start_servers().await;
    }

    fn start_model_fetch(&mut self) {
        if self.fetching_models {
            self.toast = Some("model fetch already running".to_string());
            return;
        }
        let client = match OpenRouterClient::new(&self.config.openrouter) {
            Ok(client) => client,
            Err(err) => {
                self.toast = Some(format!("OpenRouter client failed: {err}"));
                return;
            }
        };
        let api_key_env = client.api_key_env().to_string();
        let (tx, rx) = mpsc::unbounded_channel();
        tokio::spawn(async move {
            let result = client.list_models().await.map_err(|err| err.to_string());
            let _ = tx.send(ModelFetchResult {
                result,
                api_key_env,
            });
        });
        self.model_fetch = Some(rx);
        self.fetching_models = true;
        self.toast = Some("fetching OpenRouter models...".to_string());
    }

    fn drain_background_events(&mut self) {
        let Some(rx) = &mut self.model_fetch else {
            return;
        };
        match rx.try_recv() {
            Ok(result) => {
                self.fetching_models = false;
                self.model_fetch = None;
                match result.result {
                    Ok(models) => {
                        self.merge_suggestions(models);
                        self.toast = Some("fetched OpenRouter models".to_string());
                    }
                    Err(err) => {
                        self.merge_current_model_suggestion();
                        self.toast = Some(format!(
                            "using bundled model suggestions; set `{}` to fetch live models ({err})",
                            result.api_key_env
                        ));
                    }
                }
            }
            Err(mpsc::error::TryRecvError::Empty) => {}
            Err(mpsc::error::TryRecvError::Disconnected) => {
                self.fetching_models = false;
                self.model_fetch = None;
                self.toast = Some("model fetch task stopped".to_string());
            }
        }
    }

    fn save(&mut self) {
        self.sync_setup_to_config();
        match self.config.save() {
            Ok(()) => self.toast = Some("saved setup to config".to_string()),
            Err(err) => self.toast = Some(format!("save failed: {err}")),
        }
    }

    fn sync_setup_to_config(&mut self) {
        self.config.default_setup = self.setup_name.clone();
        self.config
            .setups
            .insert(self.setup_name.clone(), self.setup.clone());
    }

    fn apply_aliases_to_running_server(&mut self) {
        self.metrics.reset_aliases(&self.setup.aliases);
        if let Some(servers) = &self.servers {
            servers.set_aliases(&self.setup.aliases);
        }
    }

    fn handle_key(&mut self, key: KeyEvent) -> Action {
        if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
            return Action::Quit;
        }

        match self.mode.clone() {
            Mode::Dashboard => self.handle_dashboard_key(key),
            Mode::ModelPicker { query, selected } => self.handle_model_key(key, query, selected),
            Mode::AliasInput { name } => self.handle_alias_key(key, name),
            Mode::Help => match key.code {
                KeyCode::Esc | KeyCode::Char('q') | KeyCode::Char('?') => {
                    self.mode = Mode::Dashboard;
                    Action::None
                }
                _ => Action::None,
            },
        }
    }

    fn handle_dashboard_key(&mut self, key: KeyEvent) -> Action {
        match key.code {
            KeyCode::Char('q') | KeyCode::Esc => Action::Quit,
            KeyCode::Char('?') => {
                self.mode = Mode::Help;
                Action::None
            }
            KeyCode::Char('s') => Action::Save,
            KeyCode::Char('r') => Action::RestartServers,
            KeyCode::Char('f') => Action::FetchModels,
            KeyCode::Char('m') => {
                self.mode = Mode::ModelPicker {
                    query: String::new(),
                    selected: self.current_model_suggestion_index(),
                };
                Action::None
            }
            KeyCode::Char('a') => {
                self.mode = Mode::AliasInput {
                    name: format!("harness-{}", self.setup.aliases.len() + 1),
                };
                Action::None
            }
            KeyCode::Char('d') => {
                if self.setup.aliases.len() > 1 {
                    self.setup
                        .aliases
                        .remove(self.selected_alias.min(self.setup.aliases.len() - 1));
                    self.selected_alias = self
                        .selected_alias
                        .min(self.setup.aliases.len().saturating_sub(1));
                    self.apply_aliases_to_running_server();
                    self.sync_setup_to_config();
                    Action::None
                } else {
                    self.toast = Some("keep at least one alias".to_string());
                    Action::None
                }
            }
            KeyCode::Up | KeyCode::Char('k') => {
                self.selected_alias = self.selected_alias.saturating_sub(1);
                Action::None
            }
            KeyCode::Down | KeyCode::Char('j') => {
                self.selected_alias =
                    (self.selected_alias + 1).min(self.setup.aliases.len().saturating_sub(1));
                Action::None
            }
            _ => Action::None,
        }
    }

    fn handle_model_key(
        &mut self,
        key: KeyEvent,
        mut query: String,
        mut selected: usize,
    ) -> Action {
        match key.code {
            KeyCode::Esc => {
                self.mode = Mode::Dashboard;
                Action::None
            }
            KeyCode::Enter => {
                let model = self
                    .filtered_suggestions(&query)
                    .get(selected)
                    .map(|s| s.id.clone())
                    .unwrap_or_else(|| query.trim().to_string());
                if model.is_empty() {
                    self.toast = Some("model cannot be empty".to_string());
                    self.mode = Mode::ModelPicker { query, selected };
                    return Action::None;
                }
                self.setup.model = model.clone();
                if let Some(servers) = &self.servers {
                    servers.set_model(model.clone());
                }
                self.merge_current_model_suggestion();
                self.sync_setup_to_config();
                self.toast = Some(format!("upstream model set to `{model}`"));
                self.mode = Mode::Dashboard;
                Action::None
            }
            KeyCode::Tab | KeyCode::Down => {
                let max = self.filtered_suggestions(&query).len().saturating_sub(1);
                selected = (selected + 1).min(max);
                self.mode = Mode::ModelPicker { query, selected };
                Action::None
            }
            KeyCode::BackTab | KeyCode::Up => {
                selected = selected.saturating_sub(1);
                self.mode = Mode::ModelPicker { query, selected };
                Action::None
            }
            KeyCode::Backspace => {
                query.pop();
                self.mode = Mode::ModelPicker { query, selected: 0 };
                Action::None
            }
            KeyCode::Char(c) => {
                query.push(c);
                self.mode = Mode::ModelPicker { query, selected: 0 };
                Action::None
            }
            _ => {
                self.mode = Mode::ModelPicker { query, selected };
                Action::None
            }
        }
    }

    fn handle_alias_key(&mut self, key: KeyEvent, mut name: String) -> Action {
        match key.code {
            KeyCode::Esc => {
                self.mode = Mode::Dashboard;
                Action::None
            }
            KeyCode::Enter => {
                let alias_name = name.trim().to_string();
                if alias_name.is_empty() {
                    self.toast = Some("alias model id cannot be empty".to_string());
                    self.mode = Mode::AliasInput { name };
                    return Action::None;
                }
                let alias = AliasConfig { name: alias_name };
                let mut candidate = self.setup.clone();
                candidate.aliases.push(alias.clone());
                if let Err(err) = Config::validate_setup(&candidate) {
                    self.toast = Some(format!("alias invalid: {err}"));
                    self.mode = Mode::AliasInput { name };
                    return Action::None;
                }
                self.setup.aliases.push(alias);
                self.selected_alias = self.setup.aliases.len().saturating_sub(1);
                self.apply_aliases_to_running_server();
                self.sync_setup_to_config();
                self.toast = Some("alias model is available on the proxy".to_string());
                self.mode = Mode::Dashboard;
                Action::None
            }
            KeyCode::Backspace => {
                name.pop();
                self.mode = Mode::AliasInput { name };
                Action::None
            }
            KeyCode::Char(c) => {
                if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '/' | ':') {
                    name.push(c);
                }
                self.mode = Mode::AliasInput { name };
                Action::None
            }
            _ => {
                self.mode = Mode::AliasInput { name };
                Action::None
            }
        }
    }

    fn current_model_suggestion_index(&self) -> usize {
        self.filtered_suggestions("")
            .iter()
            .position(|model| model.id == self.setup.model)
            .unwrap_or(0)
    }

    fn merge_current_model_suggestion(&mut self) {
        let current = ModelSuggestion {
            id: self.setup.model.clone(),
            name: Some("current config".to_string()),
        };
        self.merge_suggestions(vec![current]);
    }

    fn merge_suggestions(&mut self, suggestions: Vec<ModelSuggestion>) {
        self.suggestions.extend(suggestions);
        self.suggestions.sort_by(|a, b| a.id.cmp(&b.id));
        self.suggestions.dedup_by(|a, b| a.id == b.id);
    }

    fn filtered_suggestions(&self, query: &str) -> Vec<ModelSuggestion> {
        let q = query.to_ascii_lowercase();
        let mut matches = self
            .suggestions
            .iter()
            .filter(|model| {
                q.is_empty()
                    || model.id.to_ascii_lowercase().contains(&q)
                    || model
                        .name
                        .as_ref()
                        .is_some_and(|name| name.to_ascii_lowercase().contains(&q))
            })
            .cloned()
            .collect::<Vec<_>>();
        matches.sort_by_key(|model| model.id.len());
        matches.truncate(10);
        matches
    }

    fn render(&mut self, frame: &mut ratatui::Frame<'_>) {
        match &self.mode {
            Mode::Dashboard => self.render_dashboard(frame),
            Mode::ModelPicker { query, selected } => {
                self.render_dashboard(frame);
                self.render_model_picker(frame, query, *selected);
            }
            Mode::AliasInput { name } => {
                self.render_dashboard(frame);
                self.render_alias_input(frame, name);
            }
            Mode::Help => {
                self.render_dashboard(frame);
                self.render_help(frame);
            }
        }
    }

    fn render_dashboard(&self, frame: &mut ratatui::Frame<'_>) {
        let area = frame.area();
        let chunks = Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Length(3),
                Constraint::Min(8),
                Constraint::Length(3),
            ])
            .split(area);

        let key_state = if std::env::var_os(&self.config.openrouter.api_key_env).is_some() {
            "key: set"
        } else {
            "key: missing"
        };
        let title = Paragraph::new(vec![
            Line::from(vec![
                Span::styled(
                    "token-counter",
                    Style::default().add_modifier(Modifier::BOLD),
                ),
                Span::raw(format!(
                    "  setup: {}  provider: openrouter",
                    self.setup_name
                )),
            ]),
            Line::from(format!(
                "port: {}  base: http://{}/v1  upstream: {}  {}",
                setup_port(&self.setup.listen),
                self.setup.listen,
                self.setup.model,
                key_state
            )),
        ])
        .block(Block::default().borders(Borders::ALL));
        frame.render_widget(title, chunks[0]);

        let rows = self.metrics.rows();
        let table_rows = self.setup.aliases.iter().enumerate().map(|(idx, alias)| {
            let row = rows.iter().find(|row| row.name == alias.name).cloned();
            let style = if idx == self.selected_alias {
                Style::default().fg(Color::Black).bg(Color::Yellow)
            } else {
                Style::default()
            };
            let status = row
                .as_ref()
                .map(|row| row.last_status.clone())
                .unwrap_or_else(|| "idle".to_string());
            Row::new(vec![
                Cell::from(alias.name.clone()),
                Cell::from(alias.name.clone()),
                Cell::from(
                    row.as_ref()
                        .map_or("0".to_string(), |r| r.requests.to_string()),
                ),
                Cell::from(
                    row.as_ref()
                        .map_or("0".to_string(), |r| r.active_requests.to_string()),
                ),
                Cell::from(
                    row.as_ref()
                        .map_or("0".to_string(), |r| fmt_tokens(r.input_tokens)),
                ),
                Cell::from(
                    row.as_ref()
                        .map_or("0".to_string(), |r| fmt_tokens(r.cached_input_tokens)),
                ),
                Cell::from(
                    row.as_ref()
                        .map_or("0".to_string(), |r| fmt_tokens(r.output_tokens)),
                ),
                Cell::from(
                    row.as_ref()
                        .map_or("0".to_string(), |r| fmt_tokens(r.cache_write_tokens)),
                ),
                Cell::from(status),
            ])
            .style(style)
        });

        let table = Table::new(
            table_rows,
            [
                Constraint::Length(16),
                Constraint::Min(24),
                Constraint::Length(8),
                Constraint::Length(6),
                Constraint::Length(10),
                Constraint::Length(10),
                Constraint::Length(10),
                Constraint::Length(10),
                Constraint::Length(10),
            ],
        )
        .header(
            Row::new([
                "alias", "model id", "req", "live", "input", "cached", "output", "write", "status",
            ])
            .style(
                Style::default()
                    .fg(Color::Cyan)
                    .add_modifier(Modifier::BOLD),
            ),
        )
        .block(Block::default().borders(Borders::ALL).title(format!(
            " models on port {} ",
            setup_port(&self.setup.listen)
        )));
        frame.render_widget(table, chunks[1]);

        let hint = if self.fetching_models {
            chip_line(
                &[
                    ("fetching", "models"),
                    ("q", "quit"),
                    ("m", "model"),
                    ("a", "alias"),
                    ("s", "save"),
                    ("?", "help"),
                ],
                "  ",
            )
        } else {
            chip_line(
                &[
                    ("q", "quit"),
                    ("m", "model"),
                    ("a", "alias"),
                    ("d", "delete"),
                    ("s", "save"),
                    ("r", "restart"),
                    ("f", "fetch"),
                    ("?", "help"),
                ],
                "  ",
            )
        };
        let lines = if let Some(toast) = self.toast.as_deref() {
            vec![Line::from(toast.to_string()), hint]
        } else {
            vec![hint]
        };
        frame.render_widget(
            Paragraph::new(lines).block(Block::default().borders(Borders::TOP)),
            chunks[2],
        );
    }

    fn render_model_picker(&self, frame: &mut ratatui::Frame<'_>, query: &str, selected: usize) {
        let area = centered_rect(80, 70, frame.area());
        frame.render_widget(Clear, area);
        let chunks = Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Length(3),
                Constraint::Min(5),
                Constraint::Length(2),
            ])
            .split(area);
        frame.render_widget(
            Paragraph::new(query.to_string()).block(
                Block::default()
                    .borders(Borders::ALL)
                    .title(" upstream OpenRouter model "),
            ),
            chunks[0],
        );

        let suggestions = self.filtered_suggestions(query);
        let lines = if suggestions.is_empty() {
            vec![Line::from(
                "No suggestion matches. Press Enter to use the typed model id.",
            )]
        } else {
            suggestions
                .iter()
                .enumerate()
                .map(|(idx, model)| {
                    let prefix = if idx == selected { "> " } else { "  " };
                    let style = if idx == selected {
                        Style::default().fg(Color::Black).bg(Color::Yellow)
                    } else {
                        Style::default()
                    };
                    let label = model
                        .name
                        .as_ref()
                        .map(|name| format!("{}  ({name})", model.id))
                        .unwrap_or_else(|| model.id.clone());
                    Line::from(Span::styled(format!("{prefix}{label}"), style))
                })
                .collect()
        };
        frame.render_widget(
            Paragraph::new(lines).wrap(Wrap { trim: true }).block(
                Block::default()
                    .borders(Borders::ALL)
                    .title(" suggestions "),
            ),
            chunks[1],
        );
        frame.render_widget(
            Paragraph::new(chip_line(
                &[
                    ("type", "filter"),
                    ("Tab", "next"),
                    ("Up/Down", "select"),
                    ("Enter", "accept"),
                    ("Esc", "cancel"),
                ],
                "  ",
            )),
            chunks[2],
        );
    }

    fn render_alias_input(&self, frame: &mut ratatui::Frame<'_>, name: &str) {
        let area = centered_rect(64, 34, frame.area());
        frame.render_widget(Clear, area);
        let chunks = Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Length(3),
                Constraint::Min(4),
                Constraint::Length(2),
            ])
            .split(area);
        frame.render_widget(
            Paragraph::new(name.to_string()).block(
                Block::default()
                    .borders(Borders::ALL)
                    .title(" alias model id "),
            ),
            chunks[0],
        );
        frame.render_widget(
            Paragraph::new(vec![
                Line::from("This adds a model name on the shared proxy host."),
                Line::from(format!(
                    "Shared proxy port: {}",
                    setup_port(&self.setup.listen)
                )),
                Line::from(format!("Harness base URL: http://{}/v1", self.setup.listen)),
                Line::from("Example model IDs: opencode, cockpit, claude-code"),
            ])
            .wrap(Wrap { trim: true })
            .block(Block::default().borders(Borders::ALL).title(" preview ")),
            chunks[1],
        );
        frame.render_widget(
            Paragraph::new(chip_line(&[("Enter", "add"), ("Esc", "cancel")], "  ")),
            chunks[2],
        );
    }

    fn render_help(&self, frame: &mut ratatui::Frame<'_>) {
        let area = centered_rect(72, 55, frame.area());
        frame.render_widget(Clear, area);
        let text = vec![
            Line::from("Dashboard"),
            Line::from("  j/k or arrows: select alias"),
            Line::from("  m: choose upstream model with autocomplete"),
            Line::from("  f: refresh OpenRouter model suggestions"),
            Line::from("  a: add alias model id on the shared proxy host"),
            Line::from("  d: delete selected alias"),
            Line::from("  s: save setup to config"),
            Line::from("  r: restart alias proxy listeners"),
            Line::from("  q or ctrl-c: quit"),
            Line::from(""),
            Line::from("Harness setup"),
            Line::from(format!(
                "  Configure every harness with http://{}/v1",
                self.setup.listen
            )),
            Line::from("  Use the alias name as that harness model id."),
            Line::from("  Every alias forwards to the same selected OpenRouter model."),
        ];
        frame.render_widget(
            Paragraph::new(text)
                .wrap(Wrap { trim: true })
                .block(Block::default().borders(Borders::ALL).title(" help ")),
            area,
        );
    }
}

fn chip_line<'a>(chips: &[(&'a str, &'a str)], sep: &'a str) -> Line<'a> {
    let mut spans = Vec::new();
    for (idx, (key, label)) in chips.iter().enumerate() {
        if idx > 0 {
            spans.push(Span::raw(sep));
        }
        spans.push(Span::styled(
            format!(" {key} "),
            Style::default().fg(Color::Black).bg(Color::Cyan),
        ));
        spans.push(Span::raw(format!(" {label}")));
    }
    Line::from(spans)
}

fn centered_rect(percent_x: u16, percent_y: u16, area: Rect) -> Rect {
    let vertical = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Percentage((100 - percent_y) / 2),
            Constraint::Percentage(percent_y),
            Constraint::Percentage((100 - percent_y) / 2),
        ])
        .split(area);
    let horizontal = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([
            Constraint::Percentage((100 - percent_x) / 2),
            Constraint::Percentage(percent_x),
            Constraint::Percentage((100 - percent_x) / 2),
        ])
        .split(vertical[1]);
    horizontal[1]
}

fn setup_port(listen: &str) -> &str {
    listen
        .rsplit_once(':')
        .map(|(_, port)| port)
        .unwrap_or(listen)
}

fn fmt_tokens(value: u64) -> String {
    if value >= 1_000_000 {
        format!("{:.1}m", value as f64 / 1_000_000.0)
    } else if value >= 1_000 {
        format!("{:.1}k", value as f64 / 1_000.0)
    } else {
        value.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn app() -> App {
        let config = Config::default();
        let setup = config.active_setup().expect("setup").1.clone();
        App {
            config,
            setup_name: "default".to_string(),
            setup,
            suggestions: bundled_model_suggestions(),
            metrics: MetricsStore::new(),
            servers: None,
            mode: Mode::Dashboard,
            selected_alias: 0,
            toast: None,
            model_fetch: None,
            fetching_models: false,
        }
    }

    #[test]
    fn model_suggestions_filter_by_provider_or_name() {
        let app = app();
        let matches = app.filtered_suggestions("deepseek");
        assert!(matches.iter().any(|m| m.id.contains("deepseek")));
    }
}
