//! `llm tui` and `llm status`: one tab per module plus an overview.
//!
//! The TUI is only a client of the control socket. The daemon draws nothing and
//! pays nothing for it while no TUI is attached.

use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use llm_core::client;
use llm_core::fmt::dur_ms;
use llm_core::panel::buffer_lines;
use llm_core::proto::Snapshot;
use ratatui::buffer::Buffer;
use ratatui::crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers};
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Paragraph, Widget};
use ratatui::Frame;

use crate::registry::panels;

const DIM: Style = Style::new().add_modifier(Modifier::DIM);
const BOLD: Style = Style::new().add_modifier(Modifier::BOLD);

enum Msg {
    Snapshot(Box<Snapshot>),
    Lost(String),
    Key(event::KeyEvent),
}

struct State {
    snapshot: Option<Snapshot>,
    error: Option<String>,
    /// 0 = overview, then one per panel.
    tab: usize,
}

pub fn run(once: bool) -> Result<(), String> {
    if once {
        let snap = client::snapshot()?;
        for line in text_report(&snap) {
            println!("{line}");
        }
        return Ok(());
    }

    let (tx, rx) = mpsc::channel();
    let tx_snap = tx.clone();
    // Subscriber: reconnects forever, so the TUI survives a daemon restart.
    thread::spawn(move || loop {
        let tx2 = tx_snap.clone();
        let why = client::subscribe(1000, move |s| tx2.send(Msg::Snapshot(Box::new(s))).is_ok());
        if tx_snap.send(Msg::Lost(why)).is_err() {
            return;
        }
        thread::sleep(Duration::from_secs(1));
    });
    thread::spawn(move || {
        while let Ok(ev) = event::read() {
            if let Event::Key(k) = ev {
                if tx.send(Msg::Key(k)).is_err() {
                    return;
                }
            }
        }
    });

    let mut terminal = ratatui::init();
    let mut state = State { snapshot: None, error: Some("connecting…".into()), tab: 0 };
    let tabs = panels().len() + 1;
    let result = (|| -> std::io::Result<()> {
        terminal.draw(|f| draw(f, &state))?;
        while let Ok(msg) = rx.recv() {
            match msg {
                Msg::Snapshot(s) => {
                    state.snapshot = Some(*s);
                    state.error = None;
                }
                Msg::Lost(why) => state.error = Some(why),
                Msg::Key(k) if k.kind == KeyEventKind::Press => match k.code {
                    KeyCode::Char('q') | KeyCode::Esc => return Ok(()),
                    KeyCode::Char('c') if k.modifiers.contains(KeyModifiers::CONTROL) => return Ok(()),
                    KeyCode::Tab | KeyCode::Right | KeyCode::Char('l') => state.tab = (state.tab + 1) % tabs,
                    KeyCode::BackTab | KeyCode::Left | KeyCode::Char('h') => state.tab = (state.tab + tabs - 1) % tabs,
                    KeyCode::Char(c @ '1'..='9') if (c as usize - '1' as usize) < tabs => {
                        state.tab = c as usize - '1' as usize;
                    }
                    _ => {}
                },
                Msg::Key(_) => {}
            }
            terminal.draw(|f| draw(f, &state))?;
        }
        Ok(())
    })();
    ratatui::restore();
    result.map_err(|e| e.to_string())
}

fn draw(frame: &mut Frame, state: &State) {
    let [head, body, foot] =
        Layout::vertical([Constraint::Length(1), Constraint::Min(0), Constraint::Length(1)]).areas(frame.area());
    let panels = panels();

    let mut spans = Vec::new();
    let titles = std::iter::once("Overview").chain(panels.iter().map(|p| p.title));
    for (i, title) in titles.enumerate() {
        let style = if i == state.tab {
            Style::new().add_modifier(Modifier::REVERSED | Modifier::BOLD)
        } else {
            Style::new()
        };
        spans.push(Span::styled(format!(" {} {title} ", i + 1), style));
        spans.push(Span::raw(" "));
    }
    frame.render_widget(Paragraph::new(Line::from(spans)), head);

    match &state.snapshot {
        None => frame.render_widget(
            Paragraph::new(state.error.clone().unwrap_or_default()).style(Style::new().fg(Color::Yellow)),
            body,
        ),
        Some(snap) => render_body(snap, state.tab, body, frame.buffer_mut()),
    }

    let hint = match &state.error {
        Some(e) if state.snapshot.is_some() => Span::styled(format!("disconnected: {e}"), Style::new().fg(Color::Red)),
        _ => Span::styled("tab / ←→ / 1-9 switch · q quit", DIM),
    };
    frame.render_widget(Paragraph::new(Line::from(hint)), foot);
}

fn render_body(snap: &Snapshot, tab: usize, area: Rect, buf: &mut Buffer) {
    if tab == 0 {
        Paragraph::new(overview(snap)).render(area, buf);
        return;
    }
    let panels = panels();
    let Some(panel) = panels.get(tab - 1) else { return };
    match snap.modules.get(panel.name) {
        Some(value) => (panel.render)(value, area, buf),
        None => Paragraph::new(format!(
            "The {} module is not running in this daemon (see LLM_MODULES).",
            panel.name
        ))
        .render(area, buf),
    }
}

fn overview(snap: &Snapshot) -> Vec<Line<'static>> {
    let mut out = vec![
        Line::from(vec![
            Span::styled("llm-toolkit", BOLD),
            Span::raw(format!(" {} · up {}", snap.version, dur_ms(snap.uptime_s * 1000))),
        ]),
        Line::raw(""),
    ];
    for panel in panels() {
        let line = match snap.modules.get(panel.name) {
            Some(value) => {
                let s = (panel.summary)(value);
                Line::from(vec![
                    Span::styled(format!("{:<8}", panel.title), BOLD),
                    Span::styled(s.text, if s.warn { Style::new().fg(Color::Yellow) } else { Style::new() }),
                ])
            }
            None => Line::from(vec![
                Span::styled(format!("{:<8}", panel.title), BOLD),
                Span::styled("not running", DIM),
            ]),
        };
        out.push(line);
    }
    out
}

/// What `llm status` prints: the overview, then every panel, as plain text.
fn text_report(snap: &Snapshot) -> Vec<String> {
    let width = 118;
    let render = |height: u16, f: &dyn Fn(Rect, &mut Buffer)| -> Vec<String> {
        let area = Rect::new(0, 0, width, height);
        let mut buf = Buffer::empty(area);
        f(area, &mut buf);
        let mut lines = buffer_lines(&buf);
        while lines.last().is_some_and(String::is_empty) {
            lines.pop();
        }
        lines
    };
    let mut out = render(8, &|a, b| Paragraph::new(overview(snap)).render(a, b));
    for (i, panel) in panels().iter().enumerate() {
        out.push(String::new());
        out.push(format!("── {} {}", panel.title, "─".repeat(60)));
        if snap.modules.contains_key(panel.name) {
            out.extend(render(60, &|a, b| render_body(snap, i + 1, a, b)));
        } else {
            out.push("not running".into());
        }
    }
    out
}
