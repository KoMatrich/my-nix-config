//! The OCR tab.

use llm_core::fmt::{bytes_human, dur_ms};
use llm_core::{Panel, Summary};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Paragraph, Widget};
use serde_json::Value;

use crate::engine::{Device, Phase};
use crate::snap::Snapshot;

pub fn panel() -> Panel {
    Panel { name: "ocr", title: "OCR", summary, render }
}

const DIM: Style = Style::new().add_modifier(Modifier::DIM);
const HOT: Style = Style::new().fg(Color::Yellow);
const BAD: Style = Style::new().fg(Color::Red);
const GOOD: Style = Style::new().fg(Color::Green);
const BOLD: Style = Style::new().add_modifier(Modifier::BOLD);

fn parse(v: &Value) -> Option<Snapshot> {
    serde_json::from_value(v.clone()).ok()
}

fn engine_text(s: &Snapshot) -> String {
    let e = &s.engine;
    match e.phase {
        Phase::Stopped => "off (model unloaded, nothing held in memory)".into(),
        Phase::Starting => format!("starting on {}…", e.device.map_or("?", Device::label)),
        Phase::Ready => {
            let mut t = format!("{}", e.device.map_or("?", Device::label));
            if let Some(rss) = e.rss_kib {
                t += &format!(", {}", bytes_human(rss * 1024));
            }
            if let Some(pid) = e.pid {
                t += &format!(", pid {pid}");
            }
            if let Some(left) = e.unload_in_s {
                t += &format!(" · unloads in {}", dur_ms(left * 1000));
            }
            t
        }
    }
}

fn summary(v: &Value) -> Summary {
    let Some(s) = parse(v) else { return Summary { text: "no data".into(), warn: true } };
    let backlog = if s.running + s.queued > 0 {
        format!("{} running, {} waiting", s.running, s.queued)
    } else {
        "no jobs".into()
    };
    Summary {
        text: format!("{backlog} · engine {}", engine_text(&s).split(" · ").next().unwrap_or("")),
        warn: s.queued > 0 || s.engine.last_error.is_some() && s.engine.phase == Phase::Stopped,
    }
}

fn render(v: &Value, area: Rect, buf: &mut Buffer) {
    let Some(s) = parse(v) else {
        Paragraph::new("ocr snapshot unreadable").render(area, buf);
        return;
    };
    Paragraph::new(lines(&s)).render(area, buf);
}

pub fn lines(s: &Snapshot) -> Vec<Line<'static>> {
    let mut out = vec![
        Line::from(vec![
            Span::styled("llm-ocr", BOLD),
            Span::styled(
                format!(
                    "   PaddleOCR-VL-1.6 · {} slot(s) · device {} · {} CPU threads · unload after {} idle",
                    s.concurrency,
                    s.device_pref,
                    s.threads,
                    dur_ms(s.idle_secs * 1000)
                ),
                DIM,
            ),
        ]),
        Line::raw(""),
        Line::from(vec![Span::raw("engine   "), Span::raw(engine_text(s))]),
    ];
    if let Some(left) = s.engine.gpu_blocked_for_s {
        out.push(Line::styled(
            format!("         GPU failed last time; using the CPU for another {}", dur_ms(left * 1000)),
            HOT,
        ));
    }
    if let Some(err) = &s.engine.last_error {
        out.push(Line::styled(format!("         last error: {err}"), BAD));
    }
    if let Some(file) = &s.model.file {
        let pct = if s.model.total > 0 { 100 * s.model.done / s.model.total } else { 0 };
        out.push(Line::styled(
            format!(
                "model    {} {file}: {} of {} ({pct}%)",
                s.model.what.as_deref().unwrap_or("working on"),
                bytes_human(s.model.done),
                bytes_human(s.model.total)
            ),
            HOT,
        ));
    } else if !s.model.ready {
        out.push(Line::styled("model    not downloaded yet (the first job fetches ~1.8 GiB)", DIM));
    }

    let used = s.running.min(s.concurrency);
    out.push(Line::from(vec![
        Span::raw("slots    "),
        Span::styled("█".repeat(used), Style::new().fg(Color::Cyan)),
        Span::styled("░".repeat(s.concurrency - used), DIM),
        Span::raw(format!("  {}/{} running   ", s.running, s.concurrency)),
        if s.queued > 0 {
            Span::styled(format!("{} waiting", s.queued), HOT)
        } else {
            Span::raw("0 waiting")
        },
        Span::styled(format!("   (queue holds {})", s.max_queue), DIM),
    ]));
    out.push(Line::raw(""));

    if s.jobs.is_empty() {
        out.push(Line::styled("No jobs in the queue.", GOOD));
    } else {
        out.push(Line::styled("jobs", BOLD));
        for j in &s.jobs {
            let progress = if j.kind == "pdf" { format!("page {}/{}", j.pages_done, j.pages_total) } else { String::new() };
            let (state, style) = if j.state == "running" {
                (format!("running {}", dur_ms(j.run_ms)), Style::new().fg(Color::Cyan))
            } else {
                (format!("queued {}", dur_ms(j.age_ms)), HOT)
            };
            out.push(Line::from(vec![
                Span::raw(format!("  #{:<4}{:<6}{:<36}{:<12}", j.id, j.kind, truncate(&j.name, 34), progress)),
                Span::styled(state, style),
            ]));
        }
    }
    out.push(Line::raw(""));

    let t = &s.totals;
    out.push(Line::from(vec![
        Span::styled("since start  ", BOLD),
        Span::raw(format!("{} done · ", t.done)),
        if t.failed > 0 { Span::styled(format!("{} failed", t.failed), BAD) } else { Span::raw("0 failed") },
        Span::raw(format!(" · {} cancelled · {} pictures read ({} GPU, {} CPU)", t.cancelled, t.runs, t.gpu_runs, t.cpu_runs)),
        Span::styled(
            if t.runs > 0 { format!(" · avg {}", dur_ms(t.busy_ms / t.runs)) } else { String::new() },
            DIM,
        ),
    ]));
    if !s.recent.is_empty() {
        out.push(Line::raw(""));
        out.push(Line::styled("recent", BOLD));
        for r in &s.recent {
            let (mark, style) = match r.outcome.as_str() {
                "ok" => ("ok    ", GOOD),
                "failed" => ("failed", BAD),
                _ => ("cancel", DIM),
            };
            let detail = match (&r.error, r.device) {
                (Some(e), _) => truncate(e, 50),
                (None, Some(d)) => format!("{} · {} chars", d.label(), r.chars),
                (None, None) => String::new(),
            };
            out.push(Line::from(vec![
                Span::styled(format!("  {mark} "), style),
                Span::raw(format!("{:<36}{:>9}  ", truncate(&r.name, 34), dur_ms(r.ms))),
                Span::styled(detail, DIM),
            ]));
        }
    }
    out
}

fn truncate(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        format!("{}…", s.chars().take(max - 1).collect::<String>())
    }
}
