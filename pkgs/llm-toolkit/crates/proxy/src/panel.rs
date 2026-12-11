//! The proxy tab.

use llm_core::fmt::{dur_ms, pct, sparkline};
use llm_core::{Panel, Summary};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Paragraph, Widget};
use serde_json::Value;

use crate::model::{Counts, Minute, Snapshot};

pub fn panel() -> Panel {
    Panel { name: "proxy", title: "Proxy", summary, render }
}

const DIM: Style = Style::new().add_modifier(Modifier::DIM);
const HOT: Style = Style::new().fg(Color::Yellow);
const BOLD: Style = Style::new().add_modifier(Modifier::BOLD);

fn parse(v: &Value) -> Option<Snapshot> {
    serde_json::from_value(v.clone()).ok()
}

fn sum(rows: &[Minute], f: fn(&Counts) -> u64) -> u64 {
    rows.iter().map(|m| f(&m.counts)).sum()
}

fn max_of(rows: &[Minute], f: fn(&Counts) -> u64) -> u64 {
    rows.iter().map(|m| f(&m.counts)).max().unwrap_or(0)
}

fn totals(st: &Snapshot) -> (usize, usize, u64) {
    let inflight = st.keys.values().map(|k| k.inflight).sum();
    let queued = st.keys.values().map(|k| k.queued).sum();
    let oldest = st.keys.values().map(|k| k.oldest_wait_ms).max().unwrap_or(0);
    (inflight, queued, oldest)
}

fn summary(v: &Value) -> Summary {
    let Some(st) = parse(v) else { return Summary { text: "no data".into(), warn: true } };
    let (inflight, queued, _) = totals(&st);
    let last = &st.minutes[st.minutes.len().saturating_sub(60)..];
    let calls = sum(last, |c| c.requests);
    let waited = sum(last, |c| c.queued);
    Summary {
        text: format!(
            "{inflight}/{} slots busy, {queued} waiting · last hour: {calls} calls, {waited} waited",
            st.slots
        ),
        warn: queued > 0,
    }
}

fn render(v: &Value, area: Rect, buf: &mut Buffer) {
    let Some(st) = parse(v) else {
        Paragraph::new("proxy snapshot unreadable").render(area, buf);
        return;
    };
    Paragraph::new(lines(&st)).render(area, buf);
}

pub fn lines(st: &Snapshot) -> Vec<Line<'static>> {
    let (inflight, queued, oldest) = totals(st);
    let slots = st.slots;
    let fill = slots.min(inflight);
    let hot = |n: u64, s: String| if n > 0 { Span::styled(s, HOT) } else { Span::raw(s) };
    let mut out = vec![
        Line::from(vec![
            Span::styled("llm-proxy", BOLD),
            Span::raw(format!("   up {}   ", dur_ms(st.uptime_s * 1000))),
            Span::styled(format!("{} → {}", st.listen, st.upstream), DIM),
        ]),
        Line::raw(""),
        Line::from(vec![
            Span::raw("slots   "),
            Span::styled("█".repeat(fill), Style::new().fg(Color::Cyan)),
            Span::styled("░".repeat(slots - fill), DIM),
            Span::raw(format!("  {inflight}/{slots} in flight   ")),
            hot(
                queued as u64,
                if queued > 0 {
                    format!("{queued} waiting (oldest {})", dur_ms(oldest))
                } else {
                    "0 waiting".into()
                },
            ),
            Span::styled(format!("   peak {} running / {} waiting", st.peak.inflight, st.peak.queued), DIM),
        ]),
        Line::raw(""),
    ];

    let rows = &st.minutes;
    let tail = |n: usize| &rows[rows.len().saturating_sub(n)..];
    let total_row = [Minute { t: 0, counts: st.total.clone() }];
    let cols: [(&str, &[Minute]); 4] =
        [("5 min", tail(5)), ("15 min", tail(15)), ("60 min", tail(60)), ("since start", &total_row)];

    let width = 12;
    let row = |label: &str, cells: Vec<(String, bool)>| {
        let mut spans = vec![Span::raw(format!("{label:<24}"))];
        for (text, highlight) in cells {
            let padded = format!("{text:>width$}");
            spans.push(if highlight { Span::styled(padded, HOT) } else { Span::raw(padded) });
        }
        Line::from(spans)
    };
    let plain = |f: fn(&Counts) -> u64| -> Vec<(String, bool)> {
        cols.iter().map(|(_, r)| (sum(r, f).to_string(), false)).collect()
    };
    let hot_if_any = |f: fn(&Counts) -> u64| -> Vec<(String, bool)> {
        cols.iter()
            .map(|(_, r)| {
                let n = sum(r, f);
                (n.to_string(), n > 0)
            })
            .collect()
    };

    out.push(Line::styled(
        row("", cols.iter().map(|(l, _)| ((*l).to_string(), false)).collect()).to_string(),
        DIM,
    ));
    out.push(row("calls", plain(|c| c.requests)));
    out.push(row(
        "had to wait for a slot",
        cols.iter()
            .map(|(_, r)| {
                let q = sum(r, |c| c.queued);
                (format!("{q} ({})", pct(q, sum(r, |c| c.requests))), q > 0)
            })
            .collect(),
    ));
    out.push(row(
        "  time spent waiting",
        cols.iter().map(|(_, r)| (dur_ms(sum(r, |c| c.wait_ms)), false)).collect(),
    ));
    out.push(row(
        "  longest single wait",
        cols.iter().map(|(_, r)| (dur_ms(max_of(r, |c| c.max_wait_ms)), false)).collect(),
    ));
    out.push(row("upstream said \"too many\"", hot_if_any(|c| c.rejected)));
    out.push(row("  calls affected", plain(|c| c.hit_limit)));
    out.push(row("failed", plain(|c| c.failed)));
    out.push(row("other upstream errors", plain(|c| c.http_errors)));
    out.push(row("abandoned by client", plain(|c| c.aborted)));
    out.push(Line::raw(""));

    let last60 = tail(60);
    let total60 = sum(last60, |c| c.requests);
    let waited60 = sum(last60, |c| c.queued);
    let rej60 = sum(last60, |c| c.rejected);
    let series = |f: fn(&Counts) -> u64| -> String {
        sparkline(&last60.iter().map(|m| f(&m.counts)).collect::<Vec<_>>())
    };
    out.push(Line::from(vec![
        Span::styled("last 60 minutes", BOLD),
        Span::styled("  (one character per minute, oldest on the left)", DIM),
    ]));
    out.push(Line::raw(format!("calls     {}", series(|c| c.requests))));
    out.push(Line::raw(format!("waited    {}", series(|c| c.queued))));
    out.push(Line::raw(format!("rejected  {}", series(|c| c.rejected))));
    out.push(Line::raw(""));
    if waited60 == 0 && rej60 == 0 {
        out.push(Line::styled("Not rate limited in the last hour.", Style::new().fg(Color::Green)));
    } else {
        out.push(Line::from(vec![
            Span::raw("In the last hour "),
            hot(waited60, format!("{waited60} of {total60} calls ({})", pct(waited60, total60))),
            Span::raw(format!(
                " waited for a slot, {} in total; upstream rejected ",
                dur_ms(sum(last60, |c| c.wait_ms))
            )),
            hot(rej60, rej60.to_string()),
            Span::raw(format!(" times{}.", if rej60 > 0 { " (retried, clients never saw it)" } else { "" })),
        ]));
    }
    if rej60 > 0 && waited60 < total60 {
        out.push(Line::styled(
            "Rejections mean something else (another machine or session) is using the same API key.",
            DIM,
        ));
    }
    out
}
