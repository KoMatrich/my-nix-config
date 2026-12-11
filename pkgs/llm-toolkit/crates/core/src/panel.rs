//! What the TUI needs from a module: how to draw its snapshot.

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use serde_json::Value;

pub struct Summary {
    pub text: String,
    /// Draw the line in the warning colour (something is queued, failing, ...).
    pub warn: bool,
}

/// A TUI tab. It only ever sees the module's JSON snapshot, so the daemon side
/// of the module can live in another process (or be absent: then the tab shows
/// "not running").
pub struct Panel {
    pub name: &'static str,
    pub title: &'static str,
    /// One line for the overview tab.
    pub summary: fn(&Value) -> Summary,
    pub render: fn(&Value, Rect, &mut Buffer),
}

/// The characters of a rendered buffer, one string per row, trailing blanks cut.
/// Used for `llm status` and in tests.
pub fn buffer_lines(buf: &Buffer) -> Vec<String> {
    let area = buf.area;
    (area.y..area.y + area.height)
        .map(|y| {
            let mut line = String::new();
            for x in area.x..area.x + area.width {
                line.push_str(buf[(x, y)].symbol());
            }
            line.trim_end().to_string()
        })
        .collect()
}
