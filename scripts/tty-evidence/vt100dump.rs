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
                    // Terminal cell width: wide (CJK/fullwidth) chars
                    // occupy two columns; zero-width marks occupy none.
                    // Counting chars as one cell each drifts every
                    // following glyph on the row — the reason earlier
                    // dumps showed phantom insertions inside Japanese
                    // text.
                    let w = char_cells(ch);
                    if w > 0 && s.c < s.cols && s.r < s.rows {
                        s.grid[s.r][s.c] = ch;
                        if w == 2 && s.c + 1 < s.cols {
                            s.grid[s.r][s.c + 1] = ' ';
                        }
                    }
                    s.c += w;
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

/// Display cell width of `ch` (0/1/2), covering the East-Asian Wide
/// and Fullwidth ranges plus common emoji. Combining marks and other
/// zero-width code points return 0. This is a pragmatic subset of
/// `unicode-width`, sufficient for the Japanese/English UI text the
/// evidence scenarios render.
fn char_cells(ch: char) -> usize {
    let c = ch as u32;
    // Combining diacriticals and common zero-width code points.
    if (0x0300..=0x036F).contains(&c)
        || (0x1AB0..=0x1AFF).contains(&c)
        || (0x1DC0..=0x1DFF).contains(&c)
        || (0x20D0..=0x20FF).contains(&c)
        || (0xFE00..=0xFE0F).contains(&c)
        || c == 0x200B
        || c == 0xFEFF
    {
        return 0;
    }
    // East Asian Wide / Fullwidth ranges.
    let wide = (0x1100..=0x115F).contains(&c)
        || (0x231A..=0x231B).contains(&c)
        || (0x2329..=0x232A).contains(&c)
        || (0x23E9..=0x23EC).contains(&c)
        || (0x23F0..=0x23F0).contains(&c)
        || (0x23F3..=0x23F3).contains(&c)
        || (0x25FD..=0x25FE).contains(&c)
        || (0x2614..=0x2615).contains(&c)
        || (0x2648..=0x2653).contains(&c)
        || (0x267F..=0x267F).contains(&c)
        || (0x2693..=0x2693).contains(&c)
        || (0x26A1..=0x26A1).contains(&c)
        || (0x26AA..=0x26AB).contains(&c)
        || (0x26BD..=0x26BE).contains(&c)
        || (0x26C4..=0x26C5).contains(&c)
        || (0x26CE..=0x26CE).contains(&c)
        || (0x26D4..=0x26D4).contains(&c)
        || (0x26EA..=0x26EA).contains(&c)
        || (0x26F2..=0x26F3).contains(&c)
        || (0x26F5..=0x26F5).contains(&c)
        || (0x26FA..=0x26FA).contains(&c)
        || (0x26FD..=0x26FD).contains(&c)
        || (0x2705..=0x2705).contains(&c)
        || (0x270A..=0x270B).contains(&c)
        || (0x2728..=0x2728).contains(&c)
        || (0x274C..=0x274C).contains(&c)
        || (0x274E..=0x274E).contains(&c)
        || (0x2753..=0x2755).contains(&c)
        || (0x2757..=0x2757).contains(&c)
        || (0x2795..=0x2797).contains(&c)
        || (0x27B0..=0x27B0).contains(&c)
        || (0x27BF..=0x27BF).contains(&c)
        || (0x2B1B..=0x2B1C).contains(&c)
        || (0x2B50..=0x2B50).contains(&c)
        || (0x2B55..=0x2B55).contains(&c)
        || (0x2E80..=0x303E).contains(&c)
        || (0x3041..=0x33FF).contains(&c)
        || (0x3400..=0x4DBF).contains(&c)
        || (0x4E00..=0x9FFF).contains(&c)
        || (0xA000..=0xA4CF).contains(&c)
        || (0xAC00..=0xD7A3).contains(&c)
        || (0xF900..=0xFAFF).contains(&c)
        || (0xFE10..=0xFE19).contains(&c)
        || (0xFE30..=0xFE52).contains(&c)
        || (0xFE54..=0xFE66).contains(&c)
        || (0xFE68..=0xFE6B).contains(&c)
        || (0xFF00..=0xFF60).contains(&c)
        || (0xFFE0..=0xFFE6).contains(&c)
        || (0x16FE0..=0x16FE4).contains(&c)
        || (0x17000..=0x187F7).contains(&c)
        || (0x18800..=0x18CD5).contains(&c)
        || (0x18D00..=0x18D08).contains(&c)
        || (0x1AFF0..=0x1AFF3).contains(&c)
        || (0x1AFF5..=0x1AFFB).contains(&c)
        || (0x1AFFD..=0x1AFFE).contains(&c)
        || (0x1B000..=0x1B152).contains(&c)
        || (0x1B164..=0x1B167).contains(&c)
        || (0x1B170..=0x1B2FB).contains(&c)
        || c == 0x1F004
        || (0x1F0CF..=0x1F0CF).contains(&c)
        || c == 0x1F18E
        || (0x1F191..=0x1F19A).contains(&c)
        || (0x1F200..=0x1F202).contains(&c)
        || (0x1F210..=0x1F23B).contains(&c)
        || (0x1F240..=0x1F248).contains(&c)
        || (0x1F250..=0x1F251).contains(&c)
        || (0x1F260..=0x1F265).contains(&c)
        || (0x1F300..=0x1F320).contains(&c)
        || (0x1F32D..=0x1F335).contains(&c)
        || (0x1F337..=0x1F37C).contains(&c)
        || (0x1F37E..=0x1F393).contains(&c)
        || (0x1F3A0..=0x1F3CA).contains(&c)
        || (0x1F3CF..=0x1F3D3).contains(&c)
        || (0x1F3E0..=0x1F3F0).contains(&c)
        || c == 0x1F3F4
        || (0x1F3F8..=0x1F43E).contains(&c)
        || c == 0x1F440
        || (0x1F442..=0x1F4FC).contains(&c)
        || (0x1F4FF..=0x1F53D).contains(&c)
        || (0x1F54B..=0x1F54E).contains(&c)
        || (0x1F550..=0x1F567).contains(&c)
        || c == 0x1F57A
        || (0x1F595..=0x1F596).contains(&c)
        || c == 0x1F5A4
        || (0x1F5FB..=0x1F64F).contains(&c)
        || (0x1F680..=0x1F6C5).contains(&c)
        || c == 0x1F6CC
        || (0x1F6D0..=0x1F6D2).contains(&c)
        || (0x1F6D5..=0x1F6D7).contains(&c)
        || (0x1F6DC..=0x1F6DF).contains(&c)
        || (0x1F6EB..=0x1F6EC).contains(&c)
        || (0x1F6F4..=0x1F6FC).contains(&c)
        || (0x1F7E0..=0x1F7EB).contains(&c)
        || c == 0x1F7F0
        || (0x1F90C..=0x1F93A).contains(&c)
        || (0x1F93C..=0x1F945).contains(&c)
        || (0x1F947..=0x1F9FF).contains(&c)
        || (0x1FA70..=0x1FA7C).contains(&c)
        || (0x1FA80..=0x1FA88).contains(&c)
        || (0x1FA90..=0x1FABD).contains(&c)
        || (0x1FABF..=0x1FAC5).contains(&c)
        || (0x1FACE..=0x1FADB).contains(&c)
        || (0x1FAE0..=0x1FAE8).contains(&c)
        || (0x1FAF0..=0x1FAF8).contains(&c)
        || (0x20000..=0x2FFFD).contains(&c)
        || (0x30000..=0x3FFFD).contains(&c);
    if wide { 2 } else { 1 }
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
