//! Lock-free 60fps-capable Terminal UI (`ratatui`) for `tinyxyz-run tui`.
//!
//! Reads wait-free `ArcSwap<EngineStatus>` snapshots via [`EngineHandle`] and dispatches
//! `Pause`, `Resume`, `CancelAll`, and `Shutdown` commands over a bounded `mpsc` channel.
//! Zero `Mutex`, zero `unsafe`, RAII terminal restoration on exit or panic.

use crossterm::event::{Event, EventStream, KeyCode, KeyEventKind, KeyModifiers};
use crossterm::execute;
use crossterm::terminal::{
    EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
};
use futures_util::StreamExt;
use ratatui::backend::CrosstermBackend;
use ratatui::layout::{Constraint, Direction, Layout};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Cell, Paragraph, Row, Sparkline, Table};
use ratatui::{Frame, Terminal};
use std::io::{self, IsTerminal, Stdout};
use std::time::Duration;
use tinyxyz::units::{complement_price, micro_to_shares, ppm_to_cents};
use tinyxyz_engine::engine::EngineHandle;
use tinyxyz_engine::types::{EngineStatus, WindowTelemetry};
use tokio::sync::watch;

struct TerminalGuard {
    terminal: Terminal<CrosstermBackend<Stdout>>,
}

/// Verifies both `stdin` and `stdout` are attached to an interactive TTY before starting feeds/venues.
pub fn ensure_interactive_tty() -> Result<(), String> {
    if !io::stdin().is_terminal() || !io::stdout().is_terminal() {
        return Err(
            "tinyxyz-run tui requires an interactive terminal (avoid piping stdin/stdout)"
                .to_string(),
        );
    }
    Ok(())
}

impl TerminalGuard {
    fn enter() -> Result<Self, String> {
        ensure_interactive_tty()?;
        enable_raw_mode().map_err(|e| format!("enable_raw_mode failed: {e}"))?;
        let mut stdout = io::stdout();
        if let Err(e) = execute!(stdout, EnterAlternateScreen) {
            let _ = disable_raw_mode();
            return Err(format!("EnterAlternateScreen failed: {e}"));
        }
        let backend = CrosstermBackend::new(stdout);
        let mut terminal = Terminal::new(backend).map_err(|e| {
            let _ = disable_raw_mode();
            let _ = execute!(io::stdout(), LeaveAlternateScreen);
            format!("Terminal::new failed: {e}")
        })?;
        let _ = terminal.clear();

        // Install a panic hook that always restores the user's terminal cleanly.
        let prev_hook = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            let _ = disable_raw_mode();
            let _ = execute!(io::stdout(), LeaveAlternateScreen);
            prev_hook(info);
        }));

        Ok(Self { terminal })
    }
}

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        let _ = disable_raw_mode();
        let _ = execute!(self.terminal.backend_mut(), LeaveAlternateScreen);
        let _ = self.terminal.show_cursor();
    }
}

/// Session-level config metadata shown in the TUI header so active risk limits are never silent.
#[derive(Debug, Clone)]
pub struct TuiSessionMeta {
    pub config_source: String,
    pub stake_usd: String,
    pub max_daily_loss_usd: f64,
}

impl Default for TuiSessionMeta {
    fn default() -> Self {
        Self {
            config_source: "defaults".to_string(),
            stake_usd: "2.00".to_string(),
            max_daily_loss_usd: 4.0,
        }
    }
}

/// Runs the non-blocking async TUI loop until `q` / `Ctrl+C` or the engine task finishes.
pub async fn run_tui(
    handle: EngineHandle,
    mut engine_done_rx: watch::Receiver<bool>,
    meta: TuiSessionMeta,
) -> Result<(), String> {
    let mut guard = TerminalGuard::enter()?;
    let mut selected_idx: usize = 0;
    let mut events = EventStream::new();
    let mut render_iv = tokio::time::interval(Duration::from_millis(100));

    loop {
        let snap = handle.status();
        if !snap.active_windows.is_empty() && selected_idx >= snap.active_windows.len() {
            selected_idx = snap.active_windows.len() - 1;
        }

        guard
            .terminal
            .draw(|f| render_frame(f, &snap, selected_idx, &meta))
            .map_err(|e| format!("tui draw failed: {e}"))?;

        if *engine_done_rx.borrow() {
            break;
        }

        tokio::select! {
            _ = render_iv.tick() => {}
            res = engine_done_rx.changed() => {
                if res.is_err() || *engine_done_rx.borrow() {
                    break;
                }
            }
            maybe_ev = events.next() => {
                let Some(ev_res) = maybe_ev else {
                    let _ = handle.shutdown().await;
                    break;
                };
                let ev = ev_res.map_err(|e| format!("event stream error: {e}"))?;
                if let Event::Key(key) = ev
                    && key.kind == KeyEventKind::Press
                {
                    match (key.code, key.modifiers) {
                        (KeyCode::Char('q'), _)
                        | (KeyCode::Char('c'), KeyModifiers::CONTROL)
                        | (KeyCode::Esc, _) => {
                            let _ = handle.shutdown().await;
                            break;
                        }
                        (KeyCode::Char('p'), _) => {
                            let _ = handle.toggle_pause().await;
                        }
                        (KeyCode::Char('x'), _) => {
                            let _ = handle.cancel_all().await;
                        }
                        (KeyCode::Up | KeyCode::Char('k'), _) => {
                            selected_idx = selected_idx.saturating_sub(1);
                        }
                        (KeyCode::Down | KeyCode::Char('j') | KeyCode::Tab, _)
                            if !snap.active_windows.is_empty() =>
                        {
                            selected_idx = (selected_idx + 1) % snap.active_windows.len();
                        }
                        _ => {}
                    }
                }
            }
        }
    }

    Ok(())
}

/// Pure, backend-agnostic frame renderer (unit-tested via `ratatui::backend::TestBackend`).
pub fn render_frame(
    f: &mut Frame<'_>,
    status: &EngineStatus,
    selected_idx: usize,
    meta: &TuiSessionMeta,
) {
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(3), // Header
            Constraint::Min(12),   // Active windows + L2 book
            Constraint::Length(5), // PnL Sparkline
            Constraint::Length(8), // Recent events
            Constraint::Length(1), // Footer keybindings
        ])
        .split(f.area());

    render_header(f, chunks[0], status, meta);

    let mid = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Percentage(56), Constraint::Percentage(44)])
        .split(chunks[1]);

    let left = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Percentage(62), Constraint::Percentage(38)])
        .split(mid[0]);

    render_windows(f, left[0], status, selected_idx);
    render_positions(f, left[1], status);

    let selected_win = status.active_windows.get(selected_idx);
    render_orderbook(f, mid[1], selected_win);

    render_sparkline(f, chunks[2], status);
    render_events(f, chunks[3], status);
    render_footer(f, chunks[4]);
}

fn render_header(
    f: &mut Frame<'_>,
    area: ratatui::layout::Rect,
    st: &EngineStatus,
    meta: &TuiSessionMeta,
) {
    let mode_upper = st.mode.to_ascii_uppercase();
    let mode_style = if st.mode == "live" {
        Style::default().fg(Color::Red).add_modifier(Modifier::BOLD)
    } else {
        Style::default()
            .fg(Color::Cyan)
            .add_modifier(Modifier::BOLD)
    };
    let (state_txt, state_style) = if st.halted_reason.is_some() {
        (
            "HALTED",
            Style::default().fg(Color::Red).add_modifier(Modifier::BOLD),
        )
    } else if st.paused {
        (
            "PAUSED",
            Style::default()
                .fg(Color::Yellow)
                .add_modifier(Modifier::BOLD),
        )
    } else if st.running {
        (
            "RUNNING",
            Style::default()
                .fg(Color::Green)
                .add_modifier(Modifier::BOLD),
        )
    } else {
        ("STARTING", Style::default().fg(Color::DarkGray))
    };

    let eq_s = st
        .equity_usd
        .map(|e| format!("${e:.2}"))
        .unwrap_or_else(|| "-".into());
    let pnl_color = if st.realized_pnl_usd >= 0.0 {
        Color::Green
    } else {
        Color::Red
    };
    let decided = st.wins + st.losses;
    let wr = if decided > 0 {
        (f64::from(st.wins) / f64::from(decided)) * 100.0
    } else {
        0.0
    };

    let line = Line::from(vec![
        Span::styled(
            " tinyxyz-run ",
            Style::default()
                .fg(Color::White)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(format!("[{mode_upper}] "), mode_style),
        Span::raw(format!("{} ", st.strategy)),
        Span::styled(format!("[{state_txt}] "), state_style),
        Span::raw(format!("| Eq: {eq_s} | PnL: ")),
        Span::styled(
            format!("${:+.2}", st.realized_pnl_usd),
            Style::default().fg(pnl_color).add_modifier(Modifier::BOLD),
        ),
        Span::raw(format!(
            " | {}W-{}L (stops:{}) WR:{wr:.1}% | Mkts:{}",
            st.wins, st.losses, st.stops, st.tracked_markets
        )),
    ]);

    let title = format!(
        " Session | cfg: {} | stake: ${} | stop: -${:.2} ",
        meta.config_source, meta.stake_usd, meta.max_daily_loss_usd
    );
    let p = Paragraph::new(line).block(Block::default().borders(Borders::ALL).title(title));
    f.render_widget(p, area);
}

fn render_windows(
    f: &mut Frame<'_>,
    area: ratatui::layout::Rect,
    st: &EngineStatus,
    selected_idx: usize,
) {
    let header = Row::new(vec!["Slug", "Tau", "Pyth", "Drift", "d2", "FairY", "Y / N"]).style(
        Style::default()
            .fg(Color::Yellow)
            .add_modifier(Modifier::BOLD),
    );

    let rows: Vec<Row<'_>> = st
        .active_windows
        .iter()
        .enumerate()
        .map(|(i, w)| {
            let pyth = w
                .pyth_price
                .map(|p| format!("${p:.2}"))
                .unwrap_or_else(|| "off".into());
            let drift = w
                .binance_drift_bps
                .map(|d| format!("{d:+.1}b"))
                .unwrap_or_else(|| "-".into());
            let d2 =
                w.d2.map(|v| format!("{v:+.2}"))
                    .unwrap_or_else(|| "-".into());
            let fair = w
                .fair_yes_pct
                .map(|v| format!("{v:.1}c"))
                .unwrap_or_else(|| "-".into());
            let ya = w
                .best_yes_ask
                .map(ppm_to_cents)
                .unwrap_or_else(|| "-".into());
            let na = w
                .best_yes_bid
                .map(|b| ppm_to_cents(complement_price(b)))
                .unwrap_or_else(|| "-".into());
            let prefix = if i == selected_idx { ">" } else { " " };
            let style = if i == selected_idx {
                Style::default()
                    .fg(Color::Cyan)
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default()
            };
            Row::new(vec![
                Cell::from(format!("{prefix}{}", w.slug)),
                Cell::from(format!("{:.0}s", w.tau_secs)),
                Cell::from(pyth),
                Cell::from(drift),
                Cell::from(d2),
                Cell::from(fair),
                Cell::from(format!("{ya}/{na}")),
            ])
            .style(style)
        })
        .collect();

    let widths = [
        Constraint::Min(20),
        Constraint::Length(6),
        Constraint::Length(10),
        Constraint::Length(7),
        Constraint::Length(6),
        Constraint::Length(7),
        Constraint::Length(11),
    ];
    let table = Table::new(rows, widths).header(header).block(
        Block::default()
            .borders(Borders::ALL)
            .title(format!(" Active Windows ({}) ", st.active_windows.len())),
    );
    f.render_widget(table, area);
}

fn render_positions(f: &mut Frame<'_>, area: ratatui::layout::Rect, st: &EngineStatus) {
    let header = Row::new(vec!["Slug", "Side", "Shares", "Cost", "Strike", "Stop"]).style(
        Style::default()
            .fg(Color::Yellow)
            .add_modifier(Modifier::BOLD),
    );

    let rows: Vec<Row<'_>> = st
        .positions
        .iter()
        .map(|p| {
            Row::new(vec![
                Cell::from(p.slug.clone()),
                Cell::from(format!("{:?}", p.outcome)),
                Cell::from(micro_to_shares(p.shares_micro)),
                Cell::from(format!("${:.2}", p.cost_usd)),
                Cell::from(format!("${:.2}", p.strike)),
                Cell::from(if p.stop_sent { "SENT" } else { "ARMED" }),
            ])
        })
        .collect();

    let widths = [
        Constraint::Min(20),
        Constraint::Length(5),
        Constraint::Length(8),
        Constraint::Length(7),
        Constraint::Length(10),
        Constraint::Length(6),
    ];
    let table = Table::new(rows, widths).header(header).block(
        Block::default()
            .borders(Borders::ALL)
            .title(format!(" Open Positions ({}) ", st.positions.len())),
    );
    f.render_widget(table, area);
}

fn render_orderbook(f: &mut Frame<'_>, area: ratatui::layout::Rect, win: Option<&WindowTelemetry>) {
    let title = match win {
        Some(w) => format!(" L2 YES Book: {} ", w.slug),
        None => " L2 YES Book (waiting for active window) ".to_string(),
    };
    let mut lines: Vec<Line<'_>> = Vec::new();
    if let Some(w) = win {
        let max_sz = w
            .top_asks
            .iter()
            .chain(w.top_bids.iter())
            .map(|l| l.size_micro)
            .max()
            .unwrap_or(1)
            .max(1);

        lines.push(Line::styled(
            "  ASKS (Sell YES)",
            Style::default().fg(Color::Red).add_modifier(Modifier::BOLD),
        ));
        for lvl in w.top_asks.iter().rev() {
            let bar_len = ((u128::from(lvl.size_micro) * 16) / u128::from(max_sz)) as usize;
            let bar = "█".repeat(bar_len.max(1));
            lines.push(Line::from(vec![
                Span::styled(
                    format!("  {:>6}c  ", ppm_to_cents(lvl.price_ppm)),
                    Style::default().fg(Color::Red),
                ),
                Span::styled(format!("{bar:<16} "), Style::default().fg(Color::Red)),
                Span::raw(micro_to_shares(lvl.size_micro)),
            ]));
        }

        let spread_s = match (w.best_yes_bid, w.best_yes_ask) {
            (Some(b), Some(a)) if a >= b => format!("{}c", ppm_to_cents(a - b)),
            _ => "-".into(),
        };
        let fair_s = w
            .fair_yes_pct
            .map(|v| format!("{v:.1}c"))
            .unwrap_or_else(|| "-".into());
        lines.push(Line::styled(
            format!(
                "  ── Spread: {spread_s} | Fair YES: {fair_s} | σ: {:.6} ──",
                w.sigma
            ),
            Style::default().fg(Color::Yellow),
        ));

        lines.push(Line::styled(
            "  BIDS (Buy YES)",
            Style::default()
                .fg(Color::Green)
                .add_modifier(Modifier::BOLD),
        ));
        for lvl in &w.top_bids {
            let bar_len = ((u128::from(lvl.size_micro) * 16) / u128::from(max_sz)) as usize;
            let bar = "█".repeat(bar_len.max(1));
            lines.push(Line::from(vec![
                Span::styled(
                    format!("  {:>6}c  ", ppm_to_cents(lvl.price_ppm)),
                    Style::default().fg(Color::Green),
                ),
                Span::styled(format!("{bar:<16} "), Style::default().fg(Color::Green)),
                Span::raw(micro_to_shares(lvl.size_micro)),
            ]));
        }
    } else {
        lines.push(Line::raw("  Waiting for catalog & WebSocket books..."));
    }

    let p = Paragraph::new(lines).block(Block::default().borders(Borders::ALL).title(title));
    f.render_widget(p, area);
}

fn render_sparkline(f: &mut Frame<'_>, area: ratatui::layout::Rect, st: &EngineStatus) {
    let width = area.width.saturating_sub(2) as usize;
    let start = st.pnl_history.len().saturating_sub(width.max(1));
    let slice = &st.pnl_history[start..];
    let min_v = slice.iter().copied().fold(0.0_f64, f64::min);
    let data: Vec<u64> = slice
        .iter()
        .map(|v| ((v - min_v) * 100.0).round().max(0.0) as u64 + 1)
        .collect();
    let color = if st.realized_pnl_usd >= 0.0 {
        Color::Green
    } else {
        Color::Red
    };
    let spark = Sparkline::default()
        .block(Block::default().borders(Borders::ALL).title(format!(
            " Realized PnL Curve (${:+.2}) ",
            st.realized_pnl_usd
        )))
        .data(&data)
        .style(Style::default().fg(color));
    f.render_widget(spark, area);
}

fn render_events(f: &mut Frame<'_>, area: ratatui::layout::Rect, st: &EngineStatus) {
    let max_lines = area.height.saturating_sub(2) as usize;
    let start = st.recent_events.len().saturating_sub(max_lines);
    let lines: Vec<Line<'_>> = st.recent_events[start..]
        .iter()
        .map(|e| Line::raw(format!(" {e}")))
        .collect();
    let p = Paragraph::new(lines).block(
        Block::default()
            .borders(Borders::ALL)
            .title(" Live Events "),
    );
    f.render_widget(p, area);
}

fn render_footer(f: &mut Frame<'_>, area: ratatui::layout::Rect) {
    let line = Line::from(vec![
        Span::styled(" [p] ", Style::default().fg(Color::Yellow)),
        Span::raw("Pause/Resume   "),
        Span::styled("[x] ", Style::default().fg(Color::Red)),
        Span::raw("Cancel All   "),
        Span::styled("[↑/↓/Tab] ", Style::default().fg(Color::Cyan)),
        Span::raw("Select Window   "),
        Span::styled("[q / Ctrl+C] ", Style::default().fg(Color::Magenta)),
        Span::raw("Quit"),
    ]);
    f.render_widget(Paragraph::new(line), area);
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::backend::TestBackend;
    use tinyxyz_engine::types::{AssetId, BookLevelView};

    #[test]
    fn tui_renders_complete_dashboard_without_panicking() {
        let backend = TestBackend::new(110, 32);
        let mut terminal = Terminal::new(backend).expect("test terminal");
        let status = EngineStatus {
            running: true,
            paused: false,
            mode: "paper".into(),
            strategy: "favorite-15m".into(),
            equity_usd: Some(21.45),
            realized_pnl_usd: 1.45,
            wins: 3,
            losses: 1,
            stops: 1,
            open_positions: 0,
            tracked_markets: 2,
            last_tick_ms: 1_798_383_600_000,
            halted_reason: None,
            active_windows: vec![WindowTelemetry {
                market_id: "0x1".into(),
                slug: "btc-15m-2026-12-28-15-30".into(),
                asset: AssetId::Btc,
                tau_secs: 245.0,
                strike: Some(90_000.0),
                spot: Some(90_120.0),
                pyth_price: Some(90_120.0),
                binance_drift_bps: Some(1.4),
                sigma: 0.00010,
                d2: Some(0.85),
                fair_yes_pct: Some(80.2),
                best_yes_bid: Some(640_000),
                best_yes_ask: Some(660_000),
                top_bids: vec![BookLevelView {
                    price_ppm: 640_000,
                    size_micro: 50_000_000,
                }],
                top_asks: vec![BookLevelView {
                    price_ppm: 660_000,
                    size_micro: 40_000_000,
                }],
            }],
            positions: Vec::new(),
            recent_events: vec!["SIGNAL btc-15m BUY Yes @ 66.0c".into()],
            pnl_history: vec![0.0, 0.70, 0.25, 1.45],
        };

        let meta = TuiSessionMeta {
            config_source: "tiny.toml (auto)".into(),
            stake_usd: "1.20".into(),
            max_daily_loss_usd: 100.0,
        };
        terminal
            .draw(|f| render_frame(f, &status, 0, &meta))
            .expect("draw ok");
        let buf = terminal.backend().buffer();
        let rendered: String = buf.content().iter().map(|c| c.symbol()).collect();
        assert!(rendered.contains("tinyxyz-run"));
        assert!(rendered.contains("tiny.toml (auto)"));
        assert!(rendered.contains("-$100.00"));
        assert!(rendered.contains("btc-15m-2026-12-28-15-30"));
        assert!(rendered.contains("L2 YES Book"));
    }
}
