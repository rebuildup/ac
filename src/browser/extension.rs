//! Embedded MV3 extension payload and its export into
//! `.atc/browser-extension/`.

use std::fs;
use std::path::PathBuf;

use crate::error::{Result, io};
use crate::state::WorkspaceRoot;

/// Extension files embedded in the binary. Every file under
/// `src/resources/` must appear here, and every file under
/// `external/katex/` must appear in one of the two tables below —
/// `extension_files_cover_resources` fails otherwise, so the export
/// can never silently drop a module, stylesheet, vendored asset, or
/// page the manifest references.
pub(super) const EXTENSION_FILES: &[(&str, &str)] = &[
    ("manifest.json", include_str!("../resources/manifest.json")),
    ("background.js", include_str!("../resources/background.js")),
    ("content.js", include_str!("../resources/content.js")),
    ("catalog.js", include_str!("../resources/catalog.js")),
    ("settings.js", include_str!("../resources/settings.js")),
    ("modules.js", include_str!("../resources/modules.js")),
    (
        "modules/dropdown-tasks.js",
        include_str!("../resources/modules/dropdown-tasks.js"),
    ),
    (
        "modules/all-open.js",
        include_str!("../resources/modules/all-open.js"),
    ),
    (
        "modules/language-buttons.js",
        include_str!("../resources/modules/language-buttons.js"),
    ),
    (
        "modules/user-colorizer.js",
        include_str!("../resources/modules/user-colorizer.js"),
    ),
    (
        "modules/performance-colorizer.js",
        include_str!("../resources/modules/performance-colorizer.js"),
    ),
    (
        "modules/difficulty-display.js",
        include_str!("../resources/modules/difficulty-display.js"),
    ),
    (
        "modules/all-editorials.js",
        include_str!("../resources/modules/all-editorials.js"),
    ),
    (
        "modules/ac-predictor.js",
        include_str!("../resources/modules/ac-predictor.js"),
    ),
    (
        "modules/result-notifier.js",
        include_str!("../resources/modules/result-notifier.js"),
    ),
    (
        "main/perf-graph.js",
        include_str!("../resources/main/perf-graph.js"),
    ),
    (
        "main/standings-analysis.js",
        include_str!("../resources/main/standings-analysis.js"),
    ),
    (
        "vendor/katex/katex.min.js",
        include_str!("../../external/katex/katex.min.js"),
    ),
    (
        "vendor/katex/auto-render.min.js",
        include_str!("../../external/katex/auto-render.min.js"),
    ),
    (
        "vendor/katex/katex.min.css",
        include_str!("../../external/katex/katex.min.css"),
    ),
    (
        "THIRD_PARTY_LICENSES.txt",
        include_str!("../resources/THIRD_PARTY_LICENSES.txt"),
    ),
    (
        "pages/options.html",
        include_str!("../resources/pages/options.html"),
    ),
    (
        "pages/options.js",
        include_str!("../resources/pages/options.js"),
    ),
    (
        "pages/popup.html",
        include_str!("../resources/pages/popup.html"),
    ),
    (
        "pages/popup.js",
        include_str!("../resources/pages/popup.js"),
    ),
];

/// Binary extension files (`KaTeX` woff2 fonts). `include_str!` cannot
/// hold non-UTF-8 data, so these ship as bytes and are written
/// verbatim by `export_extension`.
pub(super) const EXTENSION_BINARY_FILES: &[(&str, &[u8])] = &[
    (
        "vendor/katex/fonts/KaTeX_AMS-Regular.woff2",
        include_bytes!("../../external/katex/fonts/KaTeX_AMS-Regular.woff2"),
    ),
    (
        "vendor/katex/fonts/KaTeX_Caligraphic-Bold.woff2",
        include_bytes!("../../external/katex/fonts/KaTeX_Caligraphic-Bold.woff2"),
    ),
    (
        "vendor/katex/fonts/KaTeX_Caligraphic-Regular.woff2",
        include_bytes!("../../external/katex/fonts/KaTeX_Caligraphic-Regular.woff2"),
    ),
    (
        "vendor/katex/fonts/KaTeX_Fraktur-Bold.woff2",
        include_bytes!("../../external/katex/fonts/KaTeX_Fraktur-Bold.woff2"),
    ),
    (
        "vendor/katex/fonts/KaTeX_Fraktur-Regular.woff2",
        include_bytes!("../../external/katex/fonts/KaTeX_Fraktur-Regular.woff2"),
    ),
    (
        "vendor/katex/fonts/KaTeX_Main-Bold.woff2",
        include_bytes!("../../external/katex/fonts/KaTeX_Main-Bold.woff2"),
    ),
    (
        "vendor/katex/fonts/KaTeX_Main-BoldItalic.woff2",
        include_bytes!("../../external/katex/fonts/KaTeX_Main-BoldItalic.woff2"),
    ),
    (
        "vendor/katex/fonts/KaTeX_Main-Italic.woff2",
        include_bytes!("../../external/katex/fonts/KaTeX_Main-Italic.woff2"),
    ),
    (
        "vendor/katex/fonts/KaTeX_Main-Regular.woff2",
        include_bytes!("../../external/katex/fonts/KaTeX_Main-Regular.woff2"),
    ),
    (
        "vendor/katex/fonts/KaTeX_Math-BoldItalic.woff2",
        include_bytes!("../../external/katex/fonts/KaTeX_Math-BoldItalic.woff2"),
    ),
    (
        "vendor/katex/fonts/KaTeX_Math-Italic.woff2",
        include_bytes!("../../external/katex/fonts/KaTeX_Math-Italic.woff2"),
    ),
    (
        "vendor/katex/fonts/KaTeX_SansSerif-Bold.woff2",
        include_bytes!("../../external/katex/fonts/KaTeX_SansSerif-Bold.woff2"),
    ),
    (
        "vendor/katex/fonts/KaTeX_SansSerif-Italic.woff2",
        include_bytes!("../../external/katex/fonts/KaTeX_SansSerif-Italic.woff2"),
    ),
    (
        "vendor/katex/fonts/KaTeX_SansSerif-Regular.woff2",
        include_bytes!("../../external/katex/fonts/KaTeX_SansSerif-Regular.woff2"),
    ),
    (
        "vendor/katex/fonts/KaTeX_Script-Regular.woff2",
        include_bytes!("../../external/katex/fonts/KaTeX_Script-Regular.woff2"),
    ),
    (
        "vendor/katex/fonts/KaTeX_Size1-Regular.woff2",
        include_bytes!("../../external/katex/fonts/KaTeX_Size1-Regular.woff2"),
    ),
    (
        "vendor/katex/fonts/KaTeX_Size2-Regular.woff2",
        include_bytes!("../../external/katex/fonts/KaTeX_Size2-Regular.woff2"),
    ),
    (
        "vendor/katex/fonts/KaTeX_Size3-Regular.woff2",
        include_bytes!("../../external/katex/fonts/KaTeX_Size3-Regular.woff2"),
    ),
    (
        "vendor/katex/fonts/KaTeX_Size4-Regular.woff2",
        include_bytes!("../../external/katex/fonts/KaTeX_Size4-Regular.woff2"),
    ),
    (
        "vendor/katex/fonts/KaTeX_Typewriter-Regular.woff2",
        include_bytes!("../../external/katex/fonts/KaTeX_Typewriter-Regular.woff2"),
    ),
];

/// Embedded extension files as `(relative path, contents)` pairs.
pub(crate) fn extension_files() -> &'static [(&'static str, &'static str)] {
    EXTENSION_FILES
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
    for (name, contents) in EXTENSION_BINARY_FILES {
        let path = dir.join(name);
        project.check_state_path(&path)?;
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|e| io(parent, e))?;
        }
        fs::write(&path, contents).map_err(|e| io(&path, e))?;
    }
    Ok(dir)
}
