//! Rebuilds the final screen text from an expect typescript at given
//! byte offsets. Ported from the scratch `vt100dump.py` used for the
//! issue #243 TTY evidence; kept as a single-file Rust program so the
//! repository's "no new .py scripts" rule (AGENTS.md §7) is respected.
//!
//! Usage: vt100dump <typescript> <offsets-file> <outdir> [rows cols]
//!
//! offsets-file lines: "<name> <byte-offset>" — the screen state is
//! reconstructed from bytes [0, offset) and the last full screen is
//! written to <outdir>/<name>.txt. `rows`/`cols` default to 40/120,
//! matching the `stty rows 40 cols 120` used by the expect scripts.

use std::env;
use std::fs;
use std::path::Path;

#[derive(Clone)]
struct Screen {
    rows: usize,
    cols: usize,
    grid: Vec<Vec<char>>,
    r: usize,
    c: usize,
}

impl Screen {
    fn new(rows: usize, cols: usize) -> Self {
        Self {
            rows,
            cols,
            grid: vec![vec![' '; cols]; rows],
            r: 0,
            c: 0,
        }
    }

    fn clamp(&mut self) {
        if self.rows == 0 || self.cols == 0 {
            return;
        }
        self.r = self.r.min(self.rows - 1);
        self.c = self.c.min(self.cols - 1);
    }

    /// Parses `params` like the Python `nums` helper: split on ';',
    /// empty fields become 0.
    fn nums(params: &str) -> Vec<usize> {
        if params.is_empty() {
            return vec![0];
        }
        params
            .split(';')
            .map(|p| {
                if p.is_empty() {
                    0
                } else {
                    p.parse().unwrap_or(0)
                }
            })
            .collect()
    }

    fn erase_display(&mut self, mode: usize) {
        match mode {
            2 | 3 => {
                self.grid = vec![vec![' '; self.cols]; self.rows];
            }
            0 => {
                for cc in self.c..self.cols {
                    self.grid[self.r][cc] = ' ';
                }
                for rr in (self.r + 1)..self.rows {
                    self.grid[rr] = vec![' '; self.cols];
                }
            }
            1 => {
                for cc in 0..=self.c.min(self.cols - 1) {
                    self.grid[self.r][cc] = ' ';
                }
                for rr in 0..self.r {
                    self.grid[rr] = vec![' '; self.cols];
                }
            }
            _ => {}
        }
    }

    fn erase_line(&mut self, mode: usize) {
        match mode {
            0 => {
                for cc in self.c..self.cols {
                    self.grid[self.r][cc] = ' ';
                }
            }
            1 => {
                for cc in 0..=self.c.min(self.cols - 1) {
                    self.grid[self.r][cc] = ' ';
                }
            }
            2 => {
                self.grid[self.r] = vec![' '; self.cols];
            }
            _ => {}
        }
    }
}

/// Feeds `text` (already UTF-8 decoded) through a minimal VT100
/// interpreter, mirroring the Python reference implementation.
fn rebuild(text: &str, rows: usize, cols: usize) -> Vec<String> {
    let chars: Vec<char> = text.chars().collect();
    let mut s = Screen::new(rows, cols);
    let mut i = 0usize;
    let n = chars.len();

    while i < n {
        let ch = chars[i];
        if ch == '\x1b' {
            // CSI: ESC [ params final, params in [0-9;?]*, final in
            // [A-Za-z@`].
            if i + 1 < n && chars[i + 1] == '[' {
                let mut j = i + 2;
                let mut params = String::new();
                while j < n && matches!(chars[j], '0'..='9' | ';' | '?') {
                    params.push(chars[j]);
                    j += 1;
                }
                if j < n && matches!(chars[j], 'A'..='Z' | 'a'..='z' | '@' | '`') {
                    let cmd = chars[j];
                    let stripped = params.trim_start_matches('?');
                    let nums = Screen::nums(stripped);
                    let num = |k: usize| nums.get(k).copied().unwrap_or(0);
                    match cmd {
                        'H' | 'f' => {
                            s.r = num(0).max(1) - 1;
                            s.c = if nums.len() > 1 { num(1).max(1) - 1 } else { 0 };
                            s.clamp();
                        }
                        'A' => {
                            s.r = s.r.saturating_sub(num(0).max(1));
                        }
                        'B' => s.r += num(0).max(1),
                        'C' => s.c += num(0).max(1),
                        'D' => s.c = s.c.saturating_sub(num(0).max(1)),
                        'E' => {
                            s.r += num(0).max(1);
                            s.c = 0;
                        }
                        'F' => {
                            s.r = s.r.saturating_sub(num(0).max(1));
                            s.c = 0;
                        }
                        'G' | '`' => s.c = num(0).max(1) - 1,
                        'd' => s.r = num(0).max(1) - 1,
                        'J' => s.erase_display(num(0)),
                        'K' => s.erase_line(num(0)),
                        _ => {}
                    }
                    s.clamp();
                    i = j + 1;
                    continue;
                }
                // Malformed CSI: skip the ESC only, like the Python
                // fallback paths below.
                i += 1;
                continue;
            }
            // Other escape sequences: ESC ( X, ESC ) X, ESC =, ESC >,
            // etc. — consume ESC plus 1-2 following chars.
            if i + 1 < n {
                let c1 = chars[i + 1];
                if matches!(c1, '(' | ')') && i + 2 < n && matches!(chars[i + 2], '0'..='9' | 'A'..='B') {
                    i += 3;
                    continue;
                }
                if matches!(
                    c1,
                    '=' | '>' | '7' | '8' | 'c' | 'D' | 'E' | 'H' | 'M' | 'N' | 'O' | 'P' | 'X'
                        | 'Z' | '\\' | '^' | '_'
                ) {
                    // `.?` in the Python regex does not match '\n'.
                    i += if i + 2 < n && chars[i + 2] != '\n' { 3 } else { 2 };
                    continue;
                }
            }
            i += 1;
            continue;
        }
        match ch {
            '\r' => {
                s.c = 0;
                i += 1;
            }
            '\n' => {
                s.r += 1;
                s.clamp();
                i += 1;
            }
            '\x08' => {
                s.c = s.c.saturating_sub(1);
                i += 1;
            }
            '\x07' | '\x00' => {
                i += 1;
            }
            _ => {
                if (ch as u32) >= 32 {
                    if s.c < s.cols && s.r < s.rows {
                        s.grid[s.r][s.c] = ch;
                    }
                    s.c += 1;
                    if s.c >= s.cols {
                        s.c = s.cols.saturating_sub(1);
                    }
                }
                i += 1;
            }
        }
    }

    s.grid
        .iter()
        .map(|row| row.iter().collect::<String>().trim_end().to_string())
        .collect()
}

fn main() {
    let args: Vec<String> = env::args().collect();
    if args.len() < 4 {
        eprintln!("usage: {} <typescript> <offsets-file> <outdir> [rows cols]", args[0]);
        std::process::exit(2);
    }
    let (ts_path, offsets_path, outdir) = (&args[1], &args[2], &args[3]);
    let rows: usize = args.get(4).and_then(|v| v.parse().ok()).unwrap_or(40);
    let cols: usize = args.get(5).and_then(|v| v.parse().ok()).unwrap_or(120);

    let data = fs::read(ts_path).expect("read typescript");
    fs::create_dir_all(outdir).expect("create outdir");

    for line in fs::read_to_string(offsets_path)
        .expect("read offsets")
        .lines()
    {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let mut parts = line.split_whitespace();
        let name = parts.next().expect("offset name");
        let off: usize = parts.next().expect("offset value").parse().expect("offset int");
        let prefix = String::from_utf8_lossy(&data[..off.min(data.len())]);
        let screen = rebuild(&prefix, rows, cols);
        let out = Path::new(outdir).join(format!("{name}.txt"));
        fs::write(&out, screen.join("\n") + "\n").expect("write screen");
        println!("wrote {}", out.display());
    }
}
