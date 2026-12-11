//! The proxy tab.

use llm_core::fmt::{dur_ms, pct, sparkline};
use llm_core::{Panel, Summary};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Paragraph, Widget};
use serde_json::Value;

use crate::model::{ActiveCall, Counts, Minute, Snapshot};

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

/// `12.3`, `140`: tokens per second.
fn rate(n: f64) -> String {
    if n >= 100.0 { format!("{}", n.round() as u64) } else { format!("{n:.1}") }
}

/// `850`, `12.3k`, `1.2M`.
fn count(n: u64) -> String {
    if n >= 1_000_000 {
        format!("{:.1}M", n as f64 / 1e6)
    } else if n >= 10_000 {
        format!("{:.1}k", n as f64 / 1e3)
    } else {
        n.to_string()
    }
}

/// A call that has been silent this long is flagged.
const SILENT_MS: u64 = 60_000;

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
    let speed = if st.rate.now > 0.0 { format!(" · ~{} tok/s", rate(st.rate.now)) } else { String::new() };
    Summary {
        text: format!(
            "{inflight}/{} slots busy, {queued} waiting · last hour: {calls} calls, {waited} waited{speed}",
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

fn active_line(a: &ActiveCall) -> Line<'static> {
    let what = match a.state.as_str() {
        "queued" => "waiting for a local slot".to_string(),
        _ if a.tokens > 0 => format!("last output {} ago", dur_ms(a.silent_ms)),
        _ => format!("no output yet ({})", dur_ms(a.silent_ms)),
    };
    let text = format!(
        "  {}  {:<9} {:>7} open  {:>6} tok   {what}{}",
        a.model.as_deref().unwrap_or("?"),
        a.state,
        dur_ms(a.age_ms),
        a.tokens,
        if a.retries > 0 { format!("   retried {}x", a.retries) } else { String::new() },
    );
    if a.state != "queued" && a.silent_ms > SILENT_MS { Line::styled(text, HOT) } else { Line::raw(text) }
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

    // Is the model producing anything right now? Tokens are streamed chunks
    // (about one each) unless the upstream reported usage.
    let speed_now = st.rate.now;
    out.push(Line::from(vec![
        Span::raw("output  "),
        if speed_now > 0.0 {
            Span::styled(format!("~{} tok/s", rate(speed_now)), Style::new().fg(Color::Green))
        } else {
            Span::styled("0 tok/s", HOT)
        },
        Span::styled(
            format!(" last 10 s   ~{} tok/s over the last minute", rate(st.rate.last60s)),
            DIM,
        ),
    ]));
    for a in st.active.iter().take(8) {
        out.push(active_line(a));
    }
    if st.active.len() > 8 {
        out.push(Line::styled(format!("  ... and {} more", st.active.len() - 8), DIM));
    }
    let silent = st.active.iter().filter(|a| a.state != "queued" && a.silent_ms > SILENT_MS).count();
    if st.active.is_empty() {
        out.push(Line::styled("  no calls in progress", DIM));
    } else if silent > 0 {
        out.push(Line::styled(
            format!(
                "  {silent} call{} silent for over a minute: the model is thinking very long, or the connection is dead (cut off after 5 min).",
                if silent > 1 { "s" } else { "" }
            ),
            HOT,
        ));
    } else if speed_now == 0.0 && st.active.iter().all(|a| a.state != "streaming") {
        out.push(Line::styled("  calls are open but nothing has been generated yet", DIM));
    }
    out.push(Line::raw(""));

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

    // Output speed. `~` = counted from chunks, the upstream sent no usage figures.
    let secs = [
        st.uptime_s.min(300),
        st.uptime_s.min(900),
        st.uptime_s.min(3600),
        st.uptime_s,
    ];
    let est = if cols.iter().any(|(_, r)| sum(r, |c| c.est_reqs) > 0) { "~" } else { "" };
    out.push(row(
        "output tokens",
        cols.iter().map(|(_, r)| (format!("{est}{}", count(sum(r, |c| c.out_tokens))), false)).collect(),
    ));
    out.push(row(
        "  speed while generating",
        cols.iter()
            .map(|(_, r)| {
                let ms = sum(r, |c| c.gen_ms);
                let text = if ms > 0 {
                    format!("{est}{} t/s", rate(1000.0 * sum(r, |c| c.gen_tokens) as f64 / ms as f64))
                } else {
                    "-".into()
                };
                (text, false)
            })
            .collect(),
    ));
    out.push(row(
        "  average over window",
        cols.iter()
            .zip(secs)
            .map(|((_, r), s)| {
                let text = if s > 0 {
                    format!("{est}{} t/s", rate(sum(r, |c| c.out_tokens) as f64 / s as f64))
                } else {
                    "-".into()
                };
                (text, false)
            })
            .collect(),
    ));
    out.push(row(
        "  wait for first output",
        cols.iter()
            .map(|(_, r)| {
                let avg = sum(r, |c| c.ttft_ms).checked_div(sum(r, |c| c.ttft_n));
                (avg.map_or("-".into(), dur_ms), false)
            })
            .collect(),
    ));
    out.push(row(
        "prompt tokens sent",
        cols.iter().map(|(_, r)| (count(sum(r, |c| c.in_tokens)), false)).collect(),
    ));
    if !est.is_empty() {
        out.push(Line::styled(
            "~ = counted from streamed chunks (about one token each): the server sent no usage figures",
            DIM,
        ));
    }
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
    out.push(Line::raw(format!("tokens    {}", series(|c| c.out_tokens))));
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{ActiveCall, KeyStatus, Rate};

    fn text(st: &Snapshot) -> String {
        lines(st).iter().map(|l| l.to_string()).collect::<Vec<_>>().join("\n")
    }

    fn minute(c: Counts) -> Minute {
        Minute { t: 0, counts: c }
    }

    fn base() -> Snapshot {
        let busy = Counts {
            requests: 1,
            out_tokens: 600,
            in_tokens: 9000,
            gen_tokens: 580,
            gen_ms: 20_000,
            ttft_ms: 1500,
            ttft_n: 1,
            ..Counts::default()
        };
        Snapshot {
            uptime_s: 3700,
            slots: 4,
            keys: [("k".to_string(), KeyStatus { inflight: 2, ..KeyStatus::default() })].into(),
            total: Counts { requests: 60, out_tokens: 36_000, gen_tokens: 34_800, gen_ms: 1_200_000, ..busy.clone() },
            minutes: (0..60).map(|_| minute(busy.clone())).collect(),
            rate: Rate { now: 31.4, last60s: 28.0 },
            active: vec![
                ActiveCall { model: Some("kimi".into()), state: "streaming".into(), age_ms: 95_000, tokens: 1432, silent_ms: 400, ..ActiveCall::default() },
                ActiveCall { model: Some("kimi".into()), state: "streaming".into(), age_ms: 400_000, tokens: 12, silent_ms: 130_000, ..ActiveCall::default() },
            ],
            ..Snapshot::default()
        }
    }

    #[test]
    fn shows_token_speed_calls_in_progress_and_flags_silent_ones() {
        let t = text(&base());
        assert!(t.contains("~31.4 tok/s"), "{t}");
        assert!(t.contains("output tokens") && t.contains("speed while generating"), "{t}");
        assert!(t.contains("29.0 t/s"), "34800 tokens over 1200 s: {t}");
        assert!(t.contains("1432 tok") && t.contains("last output 400 ms ago"), "{t}");
        assert!(t.contains("1 call silent for over a minute"), "{t}");
        assert!(!t.contains("about one token each"), "no estimate footnote when usage was reported");
        assert!(t.lines().any(|l| l.starts_with("tokens ") && l.contains('█')), "{t}");
        // the live part sits above the table, so a short terminal still shows it
        assert!(t.find("tok/s").unwrap() < t.find("calls ").unwrap());
    }

    #[test]
    fn marks_estimates_and_reports_an_idle_proxy() {
        let mut st = base();
        st.total.est_reqs = 3;
        st.minutes.iter_mut().for_each(|m| m.counts.est_reqs = 1);
        let t = text(&st);
        assert!(t.contains("~600") || t.contains("~36"), "{t}");
        assert!(t.contains("about one token each"), "{t}");

        st.active.clear();
        st.rate = Rate::default();
        let t = text(&st);
        assert!(t.contains("0 tok/s") && t.contains("no calls in progress"), "{t}");
    }

    #[test]
    fn an_old_snapshot_without_token_fields_still_renders() {
        // what a daemon from before the token statistics would serve
        let old = serde_json::json!({"uptimeS": 10, "slots": 4, "keys": {}, "peak": {"inflight": 0, "queued": 0},
            "total": {"requests": 2}, "minutes": [{"t": 0, "requests": 2}]});
        let st: Snapshot = serde_json::from_value(old).unwrap();
        let t = text(&st);
        assert!(t.contains("output tokens") && t.contains("no calls in progress"), "{t}");
    }

    #[test]
    fn summary_in_the_overview_includes_the_speed() {
        let v = serde_json::to_value(base()).unwrap();
        assert!(summary(&v).text.contains("~31.4 tok/s"));
        let mut idle = base();
        idle.rate = Rate::default();
        assert!(!summary(&serde_json::to_value(idle).unwrap()).text.contains("tok/s"));
    }

    #[test]
    fn nothing_in_the_snapshot_can_hold_a_prompt_or_a_key() {
        let v = serde_json::to_string(&base()).unwrap();
        assert!(!v.contains("Bearer") && !v.contains("prompt\""));
    }
}
