use std::fs;
use std::path::{Path, PathBuf};

use super::extension::*;
use super::*;

fn resources_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("src/resources")
}

/// Vendored `KaTeX` tree; its files ship under `vendor/katex/` inside
/// the exported extension even though the sources live in
/// `external/katex/`.
fn vendor_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("external/katex")
}

/// Every file the export must cover: `src/resources/` entries by
/// their relative path, plus `external/katex/` entries mapped onto
/// their `vendor/katex/` export names.
fn collect_export_names(out: &mut Vec<String>) {
    collect_files(&resources_dir(), &resources_dir(), out);
    let mut vendored = Vec::new();
    collect_files(&vendor_dir(), &vendor_dir(), &mut vendored);
    out.extend(vendored.into_iter().map(|f| format!("vendor/katex/{f}")));
}

fn collect_files(dir: &Path, base: &Path, out: &mut Vec<String>) {
    let mut entries: Vec<_> = fs::read_dir(dir)
        .expect("read resources dir")
        .map(|e| e.expect("dir entry").path())
        .collect();
    entries.sort();
    for path in entries {
        if path.is_dir() {
            collect_files(&path, base, out);
        } else {
            out.push(
                path.strip_prefix(base)
                    .expect("under resources")
                    .to_string_lossy()
                    .replace('\\', "/"),
            );
        }
    }
}

/// `*` globs (`web_accessible_resources` font dirs) match any file
/// under the same directory prefix + suffix.
fn glob_match(reference: &str, file: &str) -> bool {
    if !reference.contains('*') {
        return reference == file;
    }
    let (prefix, suffix) = reference.split_once('*').expect("one glob");
    file.starts_with(prefix) && file.ends_with(suffix) && file.len() >= prefix.len() + suffix.len()
}

fn manifest() -> serde_json::Value {
    serde_json::from_str(EXTENSION_FILES[0].1).expect("manifest.json parses")
}

/// Files the manifest pulls in directly: service worker, content
/// scripts, options page, icons, and web-accessible resources.
fn manifest_references(manifest: &serde_json::Value) -> Vec<String> {
    fn push(refs: &mut Vec<String>, value: Option<&serde_json::Value>) {
        if let Some(s) = value.and_then(serde_json::Value::as_str) {
            refs.push(s.to_owned());
        }
    }
    fn push_list(refs: &mut Vec<String>, value: Option<&serde_json::Value>) {
        if let Some(list) = value.and_then(serde_json::Value::as_array) {
            for item in list {
                push(refs, Some(item));
            }
        }
    }
    let mut refs = Vec::new();
    push(&mut refs, Some(&manifest["background"]["service_worker"]));
    if let Some(scripts) = manifest["content_scripts"].as_array() {
        for script in scripts {
            push_list(&mut refs, Some(&script["js"]));
            push_list(&mut refs, Some(&script["css"]));
        }
    }
    push(&mut refs, Some(&manifest["options_ui"]["page"]));
    push(&mut refs, Some(&manifest["options_page"]));
    push(&mut refs, Some(&manifest["action"]["default_popup"]));
    if let Some(icons) = manifest["icons"].as_object() {
        for icon in icons.values() {
            push(&mut refs, Some(icon));
        }
    }
    if let Some(war) = manifest["web_accessible_resources"].as_array() {
        for entry in war {
            push_list(&mut refs, Some(&entry["resources"]));
        }
    }
    refs
}

/// `src="…"` / `href="…"` references inside an exported HTML page,
/// resolved against the page's own export path so `../shared.js` and
/// `local.js` both compare correctly with the flat export names.
fn html_references(page: &str, html: &str) -> Vec<String> {
    let document = scraper::Html::parse_document(html);
    let selector = scraper::Selector::parse("script[src], link[href]").expect("selector parses");
    document
        .select(&selector)
        .filter_map(|node| {
            node.value()
                .attr("src")
                .or_else(|| node.value().attr("href"))
                .map(|reference| resolve_page_ref(page, reference))
        })
        .collect()
}

fn resolve_page_ref(page: &str, reference: &str) -> String {
    if let Some(rooted) = reference.strip_prefix('/') {
        return rooted.trim_start_matches('/').to_owned();
    }
    let mut parts: Vec<&str> = page.split('/').collect();
    parts.pop();
    for segment in reference.split('/') {
        match segment {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            other => parts.push(other),
        }
    }
    parts.join("/")
}

#[test]
fn extension_files_cover_resources() {
    let mut on_disk = Vec::new();
    collect_export_names(&mut on_disk);
    let mut exported: Vec<String> = EXTENSION_FILES
        .iter()
        .map(|(name, _)| (*name).to_owned())
        .chain(
            EXTENSION_BINARY_FILES
                .iter()
                .map(|(name, _)| (*name).to_owned()),
        )
        .collect();
    exported.sort();
    on_disk.sort();
    assert_eq!(
        exported, on_disk,
        "export list must match src/resources + external/katex"
    );
}

#[test]
fn extension_manifest_references_exist() {
    let manifest = manifest();
    let mut on_disk = Vec::new();
    collect_export_names(&mut on_disk);
    for reference in manifest_references(&manifest) {
        assert!(
            on_disk.iter().any(|f| glob_match(&reference, f)),
            "manifest references missing file: {reference}"
        );
    }
    // Every non-manifest file must be reachable: referenced by the
    // manifest, by an exported HTML page, or by name inside
    // background.js (MAIN-world modules are injected via
    // chrome.scripting.executeScript, which needs no manifest or
    // web_accessible_resources entry), so nothing dead ships.
    let mut reachable: std::collections::BTreeSet<String> =
        manifest_references(&manifest).into_iter().collect();
    for (name, contents) in EXTENSION_FILES {
        if Path::new(name)
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("html"))
        {
            for reference in html_references(name, contents) {
                reachable.insert(reference);
            }
        }
        if *name == "background.js" {
            for token in contents.split(|c: char| {
                !(c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '/' || c == '.')
            }) {
                if token.starts_with("main/")
                    && Path::new(token)
                        .extension()
                        .is_some_and(|ext| ext.eq_ignore_ascii_case("js"))
                {
                    reachable.insert(token.to_owned());
                }
            }
        }
    }
    for file in on_disk {
        if file == "manifest.json" {
            continue;
        }
        assert!(
            reachable.iter().any(|r| glob_match(r, &file)),
            "unreferenced file would ship dead: {file}"
        );
    }
}

#[test]
fn extension_manifest_version_tracks_crate() {
    let manifest = manifest();
    assert_eq!(
        manifest["version"].as_str(),
        Some(env!("CARGO_PKG_VERSION")),
        "extension version must match the crate version"
    );
}

#[test]
fn pairing_fragment_roundtrip_shape() {
    let frag = pairing_fragment(41000, "tok.en", 3600);
    assert!(frag.starts_with("atc-login=41000.tok.en."));
    assert!(frag.len() > "atc-login=41000.tok.en.".len());
    // ttl 0 → no expiry marker.
    assert!(pairing_fragment(1, "t", 0).ends_with(".0"));
}

#[test]
fn login_url_carries_pairing_fragments() {
    let url = login_url(41000, "tok", "state-tok", 0, "trial-1");
    assert!(url.starts_with("https://atcoder.jp/login#atc-login=41000.tok.0"));
    assert!(url.contains("&atc-trial=trial-1"));
    assert!(url.contains("&atc-service=41000.tok"));
    assert!(url.contains("&atc-state=41000.state-tok"));
}

#[test]
fn windows_open_argv_preserves_fragment_and_ampersand() {
    let url = format!(
        "https://atcoder.jp/login#{}&atc-service=1.t",
        pairing_fragment(1, "t", 0)
    );
    let (program, args) = windows_open_argv(&url);
    assert_eq!(program, "rundll32");
    assert_eq!(args, vec!["url.dll,FileProtocolHandler".to_owned(), url]);
    // The URL must arrive as ONE argument: no shell re-splitting.
    assert_eq!(args.len(), 2);
}
