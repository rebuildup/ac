//! Browser handoff: pairing URL, default-browser launch, and
//! exporting the bundled MV3 extension into `.atc/browser-extension/`.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::error::{AppError, Result, io};
use crate::state::WorkspaceRoot;

/// Extension files embedded in the binary. Every file under
/// `src/resources/` must appear here — `extension_files_cover_resources`
/// fails otherwise, so the export can never silently drop a module,
/// stylesheet, or page the manifest references.
const EXTENSION_FILES: &[(&str, &str)] = &[
    ("manifest.json", include_str!("resources/manifest.json")),
    ("background.js", include_str!("resources/background.js")),
    ("content.js", include_str!("resources/content.js")),
    ("catalog.js", include_str!("resources/catalog.js")),
    ("settings.js", include_str!("resources/settings.js")),
    ("modules.js", include_str!("resources/modules.js")),
    (
        "modules/dropdown-tasks.js",
        include_str!("resources/modules/dropdown-tasks.js"),
    ),
    (
        "modules/all-open.js",
        include_str!("resources/modules/all-open.js"),
    ),
    (
        "modules/language-buttons.js",
        include_str!("resources/modules/language-buttons.js"),
    ),
    (
        "modules/user-colorizer.js",
        include_str!("resources/modules/user-colorizer.js"),
    ),
    (
        "modules/performance-colorizer.js",
        include_str!("resources/modules/performance-colorizer.js"),
    ),
    (
        "modules/difficulty-display.js",
        include_str!("resources/modules/difficulty-display.js"),
    ),
    (
        "modules/all-editorials.js",
        include_str!("resources/modules/all-editorials.js"),
    ),
    (
        "modules/ac-predictor.js",
        include_str!("resources/modules/ac-predictor.js"),
    ),
    (
        "modules/result-notifier.js",
        include_str!("resources/modules/result-notifier.js"),
    ),
    (
        "main/perf-graph.js",
        include_str!("resources/main/perf-graph.js"),
    ),
    (
        "main/standings-analysis.js",
        include_str!("resources/main/standings-analysis.js"),
    ),
    (
        "THIRD_PARTY_LICENSES.txt",
        include_str!("resources/THIRD_PARTY_LICENSES.txt"),
    ),
    ("options.html", include_str!("resources/options.html")),
    ("options.js", include_str!("resources/options.js")),
];

/// Embedded extension files as `(relative path, contents)` pairs.
pub(crate) fn extension_files() -> &'static [(&'static str, &'static str)] {
    EXTENSION_FILES
}

/// Login pairing fragment value: `atc-login=<port>.<token>.<expiresAtMs>`.
/// `ttl_secs == 0` yields `expiresAtMs = 0` (no expiry) — the bridge
/// reuses port+token across runs, so credentials stay valid.
#[must_use]
pub fn pairing_fragment(port: u16, token: &str, ttl_secs: u64) -> String {
    let expires = if ttl_secs == 0 {
        0
    } else {
        let now_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX));
        now_ms.saturating_add(ttl_secs.saturating_mul(1000))
    };
    format!("atc-login={port}.{token}.{expires}")
}

/// Full login URL carrying the pairing fragments: the one-time
/// `atc-login` session pairing plus the persistent `atc-service`
/// Turnstile pairing (same port+token while `bridge.json` is stable).
#[must_use]
pub fn login_url(port: u16, token: &str, ttl_secs: u64) -> String {
    format!(
        "https://atcoder.jp/login#{}&atc-service={port}.{token}",
        pairing_fragment(port, token, ttl_secs)
    )
}

/// `atc-turnstile=<port>.<token>` fragment for the submit wake-up URL.
#[must_use]
pub fn turnstile_fragment(port: u16, token: &str) -> String {
    format!("atc-turnstile={port}.{token}")
}

/// Best-effort default-browser name for doctor output.
#[must_use]
pub fn detect_browser() -> &'static str {
    if cfg!(target_os = "macos") {
        for (app, name) in [
            ("Google Chrome", "Google Chrome"),
            ("Chromium", "Chromium"),
            ("Microsoft Edge", "Microsoft Edge"),
            ("Safari", "Safari"),
            ("Firefox", "Firefox"),
            ("Brave Browser", "Brave"),
            ("Arc", "Arc"),
        ] {
            if Path::new(&format!("/Applications/{app}.app")).exists() {
                return name;
            }
        }
        return "Safari";
    }
    "default browser"
}

/// Opens `url` in the platform default browser.
///
/// # Errors
///
/// When no opener exists or it fails to launch.
pub fn open_url(url: &str) -> Result<()> {
    let (program, args) = open_argv(url);
    Command::new(program)
        .args(&args)
        .spawn()
        .map_err(|e| AppError::env(format!("cannot open browser ({program}): {e}")))?;
    Ok(())
}

/// `(program, args)` used by [`open_url`]. Split out so the Windows
/// argument shape is unit-testable.
fn open_argv(url: &str) -> (&'static str, Vec<String>) {
    if cfg!(target_os = "macos") {
        ("open", vec![url.to_owned()])
    } else if cfg!(windows) {
        windows_open_argv(url)
    } else {
        ("xdg-open", vec![url.to_owned()])
    }
}

/// Windows opener: `rundll32 url.dll,FileProtocolHandler` hands the
/// URL to the shell's URL association without a cmd/powershell layer,
/// so `#` fragments and `&` separators survive verbatim. `cmd /c
/// start` reparses the command line and splits on unquoted `&`.
fn windows_open_argv(url: &str) -> (&'static str, Vec<String>) {
    (
        "rundll32",
        vec!["url.dll,FileProtocolHandler".to_owned(), url.to_owned()],
    )
}

/// Writes the bundled MV3 extension into `.atc/browser-extension/`,
/// returning the directory. Existing files are overwritten.
///
/// # Errors
///
/// I/O failures.
pub fn export_extension(project: &WorkspaceRoot) -> Result<PathBuf> {
    let dir = project.atc_dir().join("browser-extension");
    project.check_state_path(&dir)?;
    fs::create_dir_all(&dir).map_err(|e| io(&dir, e))?;
    for (name, contents) in EXTENSION_FILES {
        let path = dir.join(name);
        project.check_state_path(&path)?;
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|e| io(parent, e))?;
        }
        fs::write(&path, contents).map_err(|e| io(&path, e))?;
    }
    Ok(dir)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn resources_dir() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("src/resources")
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

    /// `src="…"` / `href="…"` references inside exported HTML pages.
    fn html_references(html: &str) -> Vec<String> {
        let document = scraper::Html::parse_document(html);
        let selector =
            scraper::Selector::parse("script[src], link[href]").expect("selector parses");
        document
            .select(&selector)
            .filter_map(|node| {
                node.value()
                    .attr("src")
                    .or_else(|| node.value().attr("href"))
                    .map(str::to_owned)
            })
            .collect()
    }

    #[test]
    fn extension_files_cover_resources() {
        let mut on_disk = Vec::new();
        collect_files(&resources_dir(), &resources_dir(), &mut on_disk);
        let mut exported: Vec<String> = EXTENSION_FILES
            .iter()
            .map(|(name, _)| (*name).to_owned())
            .collect();
        exported.sort();
        on_disk.sort();
        assert_eq!(exported, on_disk, "export list must match src/resources");
    }

    #[test]
    fn extension_manifest_references_exist() {
        let manifest = manifest();
        let mut on_disk = Vec::new();
        collect_files(&resources_dir(), &resources_dir(), &mut on_disk);
        for reference in manifest_references(&manifest) {
            assert!(
                on_disk.contains(&reference),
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
                for reference in html_references(contents) {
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
                reachable.contains(&file),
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
    fn login_url_carries_both_fragments() {
        let url = login_url(41000, "tok", 0);
        assert!(url.starts_with("https://atcoder.jp/login#atc-login=41000.tok.0"));
        assert!(url.contains("&atc-service=41000.tok"));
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
}
