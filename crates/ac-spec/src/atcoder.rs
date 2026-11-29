//! Layer-1 structural extraction for `AtCoder` problem pages (issue #139,
//! design doc §4.3 step 1).
//!
//! Ports the E4 spike's HTML → section dump (`docs/spikes/
//! 125-e4-spec-extraction.md` §2.1) into the product boundary: sections
//! per language, `<pre>` blocks verbatim, prose lines markup-normalized,
//! math elements recovered from `<annotation>` TeX, and time/memory
//! limits. The output is a [`StatementDocument`] whose every line carries
//! a [`SourceSpan`] — the provenance the spike lacked.
//!
//! This module is a pure parser: it performs no network access and holds
//! no OJ/session dependencies (R9 boundary). Fetching pages is the
//! caller's concern.

use std::fmt::Write as _;

use ac_analysis::VersionedRef;
use scraper::node::Node;
use scraper::{ElementRef, Html, Selector};
use sha2::{Digest, Sha256};

use crate::document::{ContentLine, LanguageBlock, SectionBlock, StatementDocument, span_for};
use crate::spec::ResourceLimits;

/// Extracts a [`StatementDocument`] and [`ResourceLimits`] from an
/// `AtCoder` task-page HTML document.
///
/// `problem` is the task id (e.g. `abc477_b`); `fetched` is an ISO date
/// or version string recorded as the statement version; `source_url` is
/// recorded in the document source id when present.
#[must_use]
pub fn parse_task_html(
    problem: &str,
    html: &str,
    fetched: &str,
) -> (StatementDocument, ResourceLimits) {
    let document = Html::parse_document(html);
    let mut canonical = String::new();
    let mut line_no: u32 = 0;

    // Header lines: problem id + limits (limits are parsed separately but
    // recorded in canonical text for span stability).
    let digest = hex_digest(html.as_bytes());
    let source = VersionedRef {
        id: format!("atcoder:{problem}"),
        version: fetched.to_owned(),
        digest: Some(digest),
    };
    push_canonical_line(
        &mut canonical,
        &mut line_no,
        &format!("# problem {problem}"),
    );

    let limits = parse_limits(&document);
    push_canonical_line(
        &mut canonical,
        &mut line_no,
        &format!(
            "# limit time=\"{}\" memory=\"{}\"",
            limits.time_raw(),
            limits.memory_raw(),
        ),
    );

    let langs = parse_languages(&document, &mut canonical, &mut line_no, problem);

    (
        StatementDocument {
            problem: problem.to_owned(),
            source,
            canonical_text: canonical,
            languages: langs,
        },
        limits,
    )
}

fn hex_digest(bytes: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(bytes);
    {
        let digest = h.finalize();
        let mut out = String::with_capacity(64);
        for b in digest {
            let _ = write!(out, "{b:02x}");
        }
        out
    }
}

fn push_canonical_line(canonical: &mut String, line_no: &mut u32, text: &str) {
    *line_no += 1;
    let _ = writeln!(canonical, "{text}");
}

impl ResourceLimits {
    fn time_raw(&self) -> &str {
        self.raw.get("time").map_or("-", String::as_str)
    }

    fn memory_raw(&self) -> &str {
        self.raw.get("memory").map_or("-", String::as_str)
    }
}

fn sel(_html: &Html, s: &str) -> Selector {
    Selector::parse(s).expect("static selector")
}

/// True for tags that terminate the current text line.
fn is_break(tag: &str) -> bool {
    matches!(
        tag,
        "address"
            | "article"
            | "aside"
            | "blockquote"
            | "br"
            | "dd"
            | "details"
            | "dialog"
            | "div"
            | "dl"
            | "dt"
            | "fieldset"
            | "figcaption"
            | "figure"
            | "footer"
            | "form"
            | "h1"
            | "h2"
            | "h3"
            | "h4"
            | "h5"
            | "h6"
            | "header"
            | "hr"
            | "li"
            | "main"
            | "nav"
            | "ol"
            | "p"
            | "section"
            | "summary"
            | "table"
            | "tbody"
            | "td"
            | "tfoot"
            | "th"
            | "thead"
            | "tr"
            | "ul"
    )
}

fn is_skipped(tag: &str) -> bool {
    matches!(tag, "script" | "style" | "noscript" | "template" | "svg")
}

/// Math containers whose TeX lives in an <annotation> child.
fn is_math(element: &ElementRef<'_>) -> bool {
    if matches!(
        element.value().name(),
        "math" | "mjx-container" | "semantics"
    ) {
        return true;
    }
    element.value().attr("class").is_some_and(|c| {
        c.split_whitespace()
            .any(|t| t == "katex" || t.starts_with("MathJax"))
    })
}

fn annotation_text(element: &ElementRef<'_>) -> Option<String> {
    let selector = Selector::parse("annotation").expect("static");
    let mut fallback = None;
    for a in element.select(&selector) {
        let text = a.text().collect::<String>();
        let text = text.trim();
        if text.is_empty() {
            continue;
        }
        let enc = a
            .value()
            .attr("encoding")
            .unwrap_or_default()
            .to_ascii_lowercase();
        if enc.contains("tex") {
            return Some(text.to_owned());
        }
        fallback.get_or_insert_with(|| text.to_owned());
    }
    fallback
}

/// Collects a section's prose lines and `<pre>` blocks in document
/// order, serializing each as one canonical line and recording its span.
fn section_content(
    section: &ElementRef<'_>,
    canonical: &mut String,
    line_no: &mut u32,
    problem: &str,
) -> Vec<ContentLine> {
    // Walk the section emitting (kind, text) pairs in document order.
    enum Item {
        Line(String),
        Pre(String),
    }
    fn flush(cur: &mut String, items: &mut Vec<Item>) {
        let line: String = cur.split_whitespace().collect::<Vec<_>>().join(" ");
        cur.clear();
        if !line.is_empty() {
            items.push(Item::Line(line));
        }
    }

    fn walk(
        node: ego_tree::NodeRef<'_, scraper::node::Node>,
        cur: &mut String,
        items: &mut Vec<Item>,
    ) {
        match node.value() {
            Node::Text(t) => cur.push_str(t),
            Node::Element(_) => {
                let Some(name) = node.value().as_element().map(|e| e.name().to_string()) else {
                    return;
                };
                if is_skipped(&name) {
                    return;
                }
                let Some(er) = ElementRef::wrap(node) else {
                    return;
                };
                if name == "h3" {
                    return; // section title handled by caller
                }
                if is_math(&er) {
                    if let Some(tex) = annotation_text(&er) {
                        cur.push_str(&tex);
                    }
                    return;
                }
                if name == "pre" {
                    flush(cur, items);
                    let text = er.text().collect::<String>();
                    let text = text.strip_prefix('\n').unwrap_or(&text);
                    let text = text.trim_end().to_owned();
                    if !text.trim().is_empty() {
                        items.push(Item::Pre(text));
                    }
                    return;
                }
                if name == "br" {
                    flush(cur, items);
                    return;
                }
                if is_break(&name) {
                    flush(cur, items);
                }
                for child in er.children() {
                    walk(child, cur, items);
                }
                if is_break(&name) {
                    flush(cur, items);
                }
            }
            _ => {}
        }
    }

    let mut items: Vec<Item> = Vec::new();
    let mut cur = String::new();
    for child in section.children() {
        walk(child, &mut cur, &mut items);
    }
    flush(&mut cur, &mut items);

    // Serialize each item as one canonical line and record its span.
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        *line_no += 1;
        let start = canonical.len() as u64;
        match item {
            Item::Line(text) => {
                let _ = writeln!(canonical, "L|{text}");
                let end = canonical.len() as u64;
                out.push(ContentLine::Prose {
                    text,
                    span: span_for(problem, *line_no, start, end),
                });
            }
            Item::Pre(text) => {
                let escaped = text.replace('\n', "\u{1}");
                let _ = writeln!(canonical, "PRE|{escaped}");
                let end = canonical.len() as u64;
                out.push(ContentLine::Pre {
                    text,
                    span: span_for(problem, *line_no, start, end),
                });
            }
        }
    }
    out
}

fn parse_languages(
    document: &Html,
    canonical: &mut String,
    line_no: &mut u32,
    problem: &str,
) -> Vec<LanguageBlock> {
    let lang_span_sel = sel(document, "#task-statement > span.lang > span");
    let section_sel = sel(document, "section");
    let h3_sel = sel(document, "h3");

    let mut langs = Vec::new();
    for span in document.select(&lang_span_sel) {
        let lang = span
            .value()
            .attr("class")
            .and_then(|c| {
                c.split_whitespace()
                    .find_map(|t| t.strip_prefix("lang-"))
                    .map(str::to_owned)
            })
            .unwrap_or_default();
        if lang.is_empty() {
            continue;
        }
        // Language header line in canonical text.
        *line_no += 1;
        let _ = writeln!(canonical, "## lang {lang}");

        let mut sections = Vec::new();
        for section in span.select(&section_sel) {
            let title = section
                .select(&h3_sel)
                .next()
                .map(|h| {
                    h.text()
                        .collect::<String>()
                        .split_whitespace()
                        .collect::<Vec<_>>()
                        .join(" ")
                })
                .unwrap_or_default();
            *line_no += 1;
            let _ = writeln!(canonical, "### {title}");
            let lines = section_content(&section, canonical, line_no, problem);
            sections.push(SectionBlock { title, lines });
        }
        langs.push(LanguageBlock { lang, sections });
    }
    langs
}

/// Parses the page-level time/memory limits.
fn parse_limits(document: &Html) -> ResourceLimits {
    let body_text = document.root_element().text().collect::<String>();
    let mut raw = std::collections::BTreeMap::new();
    let mut limits = ResourceLimits::default();
    if let Some(v) = labeled_limit(&body_text, "Time Limit", "実行時間制限") {
        raw.insert("time".to_owned(), v.clone());
        limits.time_ms = parse_time_limit(&v);
    }
    if let Some(v) = labeled_limit(&body_text, "Memory Limit", "メモリ制限") {
        raw.insert("memory".to_owned(), v.clone());
        limits.memory_bytes = parse_memory_limit(&v);
    }
    limits.raw = raw;
    limits
}

fn labeled_limit(text: &str, en: &str, ja: &str) -> Option<String> {
    for marker in [en, ja] {
        if let Some(idx) = text.find(marker) {
            let rest = &text[idx + marker.len()..];
            let rest = rest.trim_start();
            let Some(rest) = rest.strip_prefix(':') else {
                continue;
            };
            let rest = rest.trim_start();
            let mut end = 0;
            for (i, c) in rest.char_indices() {
                if c.is_ascii_alphanumeric() || matches!(c, '.' | ',' | ' ') {
                    end = i + c.len_utf8();
                } else {
                    break;
                }
            }
            let value = rest[..end].trim();
            if !value.is_empty() {
                return Some(value.to_owned());
            }
        }
    }
    None
}

/// `"2 sec"` → 2000 ms. Returns `None` for unrecognized units — the raw
/// string is still preserved in [`ResourceLimits::raw`].
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_precision_loss
)]
fn parse_time_limit(value: &str) -> Option<u64> {
    let mut parts = value.split_whitespace();
    let n: f64 = parts.next()?.parse().ok()?;
    let unit = parts.next().unwrap_or("sec").to_ascii_lowercase();
    let ms = match unit.as_str() {
        "sec" | "s" | "seconds" => n * 1000.0,
        "msec" | "ms" | "milliseconds" => n,
        _ => return None,
    };
    if ms >= 0.0 && ms <= u64::MAX as f64 {
        Some(ms.round() as u64)
    } else {
        None
    }
}

/// `"1024 MiB"` / `"256 MB"` → bytes. `AtCoder`'s `MB`-family units are
/// binary (1024-based); both spellings map to the same multiplier and the
/// raw string preserves the original.
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_precision_loss
)]
fn parse_memory_limit(value: &str) -> Option<u64> {
    let mut parts = value.split_whitespace();
    let n: f64 = parts.next()?.parse().ok()?;
    let unit = parts.next().unwrap_or("").to_ascii_lowercase();
    let mult = match unit.as_str() {
        "kib" | "kb" => 1024.0,
        "mib" | "mb" => 1024.0 * 1024.0,
        "gib" | "gb" => 1024.0 * 1024.0 * 1024.0,
        _ => return None,
    };
    let bytes = n * mult;
    if bytes >= 0.0 && bytes <= u64::MAX as f64 {
        Some(bytes.round() as u64)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = r#"<!doctype html><html><body>
<div id="task-statement">
<span class="lang"><span class="lang-ja">
<section><h3>問題文</h3><p>N 人の人がいます。</p><pre>N D
X_1 X_2 \dots X_N</pre></section>
<section><h3>制約</h3><p>2 \le N \le 100</p><p>1 \le X_i \le 10^9</p></section>
<section><h3>入力</h3><p>入力は以下の形式で標準入力から与えられる。</p><pre>N D
X_1 X_2 \dots X_N</pre></section>
</span><span class="lang-en">
<section><h3>Problem Statement</h3><p>There are N people.</p></section>
<section><h3>Constraints</h3><p>2 \le N \le 100</p></section>
<section><h3>Input</h3><pre>N D
X_1 X_2 \dots X_N</pre></section>
</span></span>
</div>
<p>Time Limit: 2 sec / Memory Limit: 1024 MB</p>
</body></html>"#;

    #[test]
    fn parses_sections_and_limits() {
        let (doc, limits) = parse_task_html("abc477_b", SAMPLE, "2026-11-29");
        assert_eq!(doc.problem, "abc477_b");
        assert_eq!(doc.source.id, "atcoder:abc477_b");
        assert_eq!(doc.source.version, "2026-11-29");
        assert!(doc.source.digest.is_some());
        assert_eq!(limits.time_ms, Some(2000));
        assert_eq!(limits.memory_bytes, Some(1024 * 1024 * 1024));
        assert_eq!(doc.languages.len(), 2);
        let ja = &doc.languages[0];
        assert_eq!(ja.lang, "ja");
        assert_eq!(ja.sections.len(), 3);
        // Every content line has a span pointing into canonical_text.
        for sec in &ja.sections {
            for line in &sec.lines {
                let span = line.span();
                let start = usize::try_from(span.start.offset.unwrap()).unwrap();
                let end = usize::try_from(span.end.offset.unwrap()).unwrap();
                assert!(start < end && end <= doc.canonical_text.len());
            }
        }
        // The pre block text survives verbatim.
        let input = &ja.sections[2];
        assert!(
            input
                .lines
                .iter()
                .any(|l| matches!(l, ContentLine::Pre { text, .. } if text.contains("X_1 X_2")))
        );
    }
}
