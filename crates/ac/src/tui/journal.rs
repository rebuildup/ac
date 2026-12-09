//! Capture-run state journal (issue #457).
//!
//! When `AC_TUI_JOURNAL` names a path, every completed frame appends one
//! record so the capture harness can verify the *same* terminal session
//! that produced the recording reached the expected states — a separate
//! replay can no longer stand in as evidence.
//!
//! Record format (one frame per record, `\x1e`-free plain text):
//!
//! ```text
//! @@@ac-journal frame=<seq> ts=<epoch-ms> route=<key> overlay=<kind> link=<kind> gen=<n>
//! <screen row 0>
//! ...
//! @@@end
//! ```

use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use ratatui::buffer::Buffer;

use crate::tui::interaction::State;
use crate::tui::model::Overlay;

/// Append-only journal writer; `None` when the env gate is unset.
pub struct Journal {
    out: BufWriter<File>,
    seq: u64,
    /// Post-draw buffer hand-off: `Frame` only lives inside the draw
    /// closure, so v2 stashes the clone here for `write_frame`.
    pub pending: Option<Buffer>,
}

impl Journal {
    /// Opens the journal named by `AC_TUI_JOURNAL`, or returns `None`.
    /// A journal that cannot be created disables journaling rather than
    /// failing the TUI — verification failure surfaces at capture time.
    #[must_use]
    pub fn from_env() -> Option<Self> {
        let path = std::env::var_os("AC_TUI_JOURNAL").map(PathBuf::from)?;
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let file = File::create(path).ok()?;
        Some(Self {
            out: BufWriter::new(file),
            seq: 0,
            pending: None,
        })
    }

    /// Appends one frame record built from the post-draw buffer.
    pub fn write_frame(&mut self, state: &State, buffer: &Buffer) {
        self.seq += 1;
        let area = buffer.area;
        let ts = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_millis());
        let _ = writeln!(
            self.out,
            "@@@ac-journal frame={} ts={} route={} overlay={} link={} gen={}",
            self.seq,
            ts,
            state.route.target_key(),
            overlay_kind(&state.overlay),
            link_kind(&state.link),
            state.generation,
        );
        for y in 0..area.height {
            let mut row = String::new();
            for x in 0..area.width {
                if let Some(cell) = buffer.cell((x, y)) {
                    row.push_str(cell.symbol());
                }
            }
            let _ = writeln!(self.out, "{}", row.trim_end());
        }
        let _ = writeln!(self.out, "@@@end");
        let _ = self.out.flush();
    }
}

fn overlay_kind(overlay: &Overlay) -> &'static str {
    match overlay {
        Overlay::None => "none",
        Overlay::Palette { .. } => "palette",
        Overlay::Picker(_) => "picker",
        Overlay::Form(_) => "form",
        Overlay::Confirm(_) => "confirm",
        Overlay::Auth(_) => "auth",
        Overlay::Help { .. } => "help",
        Overlay::Detail(_) => "detail",
    }
}

fn link_kind(link: &crate::tui::interaction::Link) -> &'static str {
    match link {
        crate::tui::interaction::Link::Connected => "connected",
        crate::tui::interaction::Link::Down { .. } => "down",
        crate::tui::interaction::Link::Reconnecting => "reconnecting",
    }
}
