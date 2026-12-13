//! Generated test cases for Algorithm problems (issue #26, A-03/AC-05).
//!
//! Pipeline behind `algorithm.cases`:
//!
//! 1. Select the statement language (requested → `ja` → `en` → first,
//!    mirroring [`crate::problem::select_statement`]).
//! 2. Extract the input-format block (`入力`/`Input` section `<pre>`
//!    text, falling back to section lines) and the constraint lines
//!    (`制約`/`Constraints` section block lines).
//! 3. Feed both into [`ac_algorithm::generate::generate_cases`] —
//!    deterministic, Level-1 constraint subset, conservative skips.
//! 4. Optionally materialize each case as
//!    `<problem>/testcases/generated/<mode>.in`, which
//!    [`crate::testrun::discover_manual_cases`] picks up as
//!    [`CaseKind::Generated`](ac_algorithm::case::CaseKind) execution
//!    checks (generated cases carry no expected output, ADR-0005
//!    invariant 2).

use std::path::{Path, PathBuf};

use ac_algorithm::generate::{self, GenOutcome};
use ac_network::parsers::problem::{LocalizedStatement, ProblemStatement};
use ac_session::session::SessionId;
use serde::Serialize;

/// Directory under `testcases/` that marks discovered cases as
/// [`CaseKind::Generated`].
pub const GENERATED_DIR: &str = "generated";

/// Statement text extracted for generation.
#[derive(Clone, Debug)]
pub struct SpecInput {
    /// Input-format block text (one format line per line).
    pub input_format: String,
    /// Raw constraint lines (prose tolerated; unparseable constraints
    /// make the whole spec unsupported).
    pub constraints: Vec<String>,
    /// Language the sections were taken from.
    pub lang: String,
}

/// `algorithm.cases` wire report.
#[derive(Clone, Debug, Serialize)]
pub struct CasesReport {
    /// Session id.
    pub session: SessionId,
    /// Problem directory name.
    pub problem: String,
    /// Official task screen name, when known.
    pub task: Option<String>,
    /// Statement language used for extraction.
    pub lang: Option<String>,
    /// Seed base actually used.
    pub seed_base: u32,
    /// Generated cases (empty when `unsupported` is set).
    pub cases: Vec<GeneratedCaseReport>,
    /// Modes skipped with reasons (e.g. array length cap).
    pub skipped: Vec<SkippedReport>,
    /// Why no cases could be generated, when the spec is unsupported.
    pub unsupported: Option<String>,
    /// Whether inputs were written under `testcases/generated/`.
    pub materialized: bool,
    /// Files written by this call.
    pub written: Vec<PathBuf>,
}

/// One generated case on the wire.
#[derive(Clone, Debug, Serialize)]
pub struct GeneratedCaseReport {
    /// Case name as discovered by `algorithm test`
    /// (`generated/<mode>`).
    pub name: String,
    /// Generation mode.
    pub mode: String,
    /// xorshift32 seed (reproducibility record).
    pub seed: u32,
    /// Materialized input path, when written.
    pub path: Option<PathBuf>,
}

/// A skipped generation mode on the wire.
#[derive(Clone, Debug, Serialize)]
pub struct SkippedReport {
    /// Mode attempted.
    pub mode: String,
    /// Skip reason.
    pub reason: String,
}

/// `true` for section titles that carry the input-format block
/// (`入力`, `Input`, `Input Format`, …). `Sample Input` headings never
/// reach [`LocalizedStatement::sections`], and `Output` does not
/// contain `input`.
fn is_format_section(title: &str) -> bool {
    title.contains("入力") || title.to_lowercase().starts_with("input")
}

/// `true` for constraint sections (`制約`, `Constraints`, …).
fn is_constraint_section(title: &str) -> bool {
    title.contains("制約") || title.to_lowercase().contains("constraint")
}

/// Picks the localized statement: explicit `lang` first, then `ja`,
/// `en`, then document order — same preference as sample cases.
fn select_localized<'a>(
    statement: &'a ProblemStatement,
    lang: Option<&str>,
) -> Option<&'a LocalizedStatement> {
    if let Some(want) = lang {
        if let Some(found) = statement
            .statements
            .iter()
            .find(|s| s.lang.eq_ignore_ascii_case(want))
        {
            return Some(found);
        }
    }
    statement
        .statements
        .iter()
        .find(|s| s.lang == "ja")
        .or_else(|| statement.statements.iter().find(|s| s.lang == "en"))
        .or_else(|| statement.statements.first())
}

/// Extracts the generation spec input from a parsed statement.
///
/// The format block prefers `<pre>` texts (verbatim multi-line format);
/// sections without `<pre>` fall back to their block lines. Constraint
/// lines come from every matching section's block lines.
///
/// # Errors
///
/// Returns a description when no usable input-format section exists.
pub fn extract_spec_input(
    statement: &ProblemStatement,
    lang: Option<&str>,
) -> Result<SpecInput, String> {
    let localized = select_localized(statement, lang)
        .ok_or_else(|| "problem statement has no localized sections".to_owned())?;

    let format_section = localized
        .sections
        .iter()
        .find(|section| is_format_section(&section.title))
        .ok_or_else(|| "no input-format section found".to_owned())?;
    let input_format = if format_section.pre_texts.is_empty() {
        format_section.body_lines.join("\n")
    } else {
        format_section.pre_texts.join("\n")
    };
    if input_format.trim().is_empty() {
        return Err("input-format section is empty".to_owned());
    }

    let mut constraints = Vec::new();
    for section in localized
        .sections
        .iter()
        .filter(|section| is_constraint_section(&section.title))
    {
        constraints.extend(section.body_lines.iter().cloned());
        // `<pre>` inside a constraint section contributes its lines too.
        for pre in &section.pre_texts {
            constraints.extend(pre.lines().map(str::to_owned));
        }
    }

    Ok(SpecInput {
        input_format,
        constraints,
        lang: localized.lang.clone(),
    })
}

/// Materializes generated inputs under
/// `<case_root>/generated/<mode>.in`.
///
/// # Errors
///
/// [`std::io::Error`] on filesystem failure.
pub fn materialize(
    case_root: &Path,
    outcome: &GenOutcome,
) -> std::io::Result<Vec<(String, PathBuf)>> {
    let dir = case_root.join(GENERATED_DIR);
    std::fs::create_dir_all(&dir)?;
    let mut written = Vec::new();
    for case in &outcome.cases {
        let path = dir.join(format!("{}.in", case.mode.name()));
        std::fs::write(&path, &case.input)?;
        written.push((case.name.clone(), path));
    }
    Ok(written)
}

/// Caller-controlled generation options.
#[derive(Clone, Debug)]
pub struct GenerateOptions {
    /// Preferred statement language for section extraction.
    pub lang: Option<String>,
    /// PRNG seed base override.
    pub seed_base: u32,
    /// Write generated inputs under `testcases/generated/`.
    pub materialize: bool,
}

/// One imported case's materialized files.
#[derive(Clone, Debug)]
pub struct ImportedWrite {
    /// Case name from the YAML document.
    pub name: String,
    /// Written `.in` path.
    pub input: PathBuf,
    /// Written `.out` path, when the case had expected output.
    pub output: Option<PathBuf>,
}

/// Materializes imported cargo-compete YAML cases as
/// `<case_root>/<name>.in` plus `<name>.out` when the case carries
/// expected output — plain manual cases for `algorithm test|run`.
///
/// # Errors
///
/// Returns a description for unsafe case names or I/O failure.
pub fn materialize_import(
    case_root: &Path,
    cases: &[ac_algorithm::testcase_yaml::YamlCase],
) -> Result<Vec<ImportedWrite>, String> {
    let dir = case_root.to_path_buf();
    std::fs::create_dir_all(&dir)
        .map_err(|err| format!("cannot create {}: {err}", dir.display()))?;
    let mut written = Vec::new();
    for case in cases {
        let name = case.name.trim();
        if name.is_empty()
            || name.contains(['/', '\\'])
            || name == "."
            || name == ".."
            || name.starts_with('.')
        {
            return Err(format!("unsafe testcase name `{name}`"));
        }
        let input_path = dir.join(format!("{name}.in"));
        std::fs::write(&input_path, &case.input)
            .map_err(|err| format!("cannot write {}: {err}", input_path.display()))?;
        let output_path = case
            .output
            .as_ref()
            .map(|output| {
                let path = dir.join(format!("{name}.out"));
                std::fs::write(&path, output)
                    .map_err(|err| format!("cannot write {}: {err}", path.display()))?;
                Ok::<PathBuf, String>(path)
            })
            .transpose()?;
        written.push(ImportedWrite {
            name: name.to_owned(),
            input: input_path,
            output: output_path,
        });
    }
    Ok(written)
}

/// `algorithm.cases --import-dir` wire report (#101): bulk testcase
/// YAML import across problem directories.
#[derive(Clone, Debug, Serialize)]
pub struct CaseImportReport {
    /// Session id.
    pub session: SessionId,
    /// Import directory as requested (workspace-root relative).
    pub import_dir: PathBuf,
    /// Whether case files were written (`--list-only` reports only).
    pub materialized: bool,
    /// Per-problem results in workspace order.
    pub problems: Vec<ProblemCaseImport>,
    /// Workspace-level `<dir>/<name>.{yml,yaml}` assets whose name
    /// matches no problem directory (sorted file names).
    pub unmatched: Vec<String>,
}

/// One problem's bulk-import outcome.
#[derive(Clone, Debug, Serialize)]
pub struct ProblemCaseImport {
    /// Problem directory name.
    pub problem: String,
    /// Absolute problem directory.
    pub dir: PathBuf,
    /// Official task screen name, when known.
    pub task: Option<String>,
    /// Imported cases across all YAML assets.
    pub cases: Vec<GeneratedCaseReport>,
    /// Files written by this call.
    pub written: Vec<PathBuf>,
    /// Per-asset errors (unreadable/unparseable YAML, unsafe names);
    /// other assets still import.
    pub errors: Vec<String>,
}

/// Discovers testcase YAML assets for one problem under the bulk
/// import directory (#101):
///
/// - `<workspace_root>/<import_dir>/<dir_name>.{yml,yaml}` — the
///   cargo-compete/ac-test layout (`testcases/<alias>.yml` at the
///   package root).
/// - `<unit>/<import_dir>/*.{yml,yaml}` for per-problem units (e.g.
///   `a/testcases/*.yml`, unchanged from the pre-#522 layout), or
///   `<case_root>/*.{yml,yaml}` for single-package units where the
///   case root `testcases/<unit>/` already is the unit's testcase
///   directory (#522). Skipped when `import_dir` is absolute, which
///   only makes sense workspace-wide.
///
/// Returns sorted paths; missing directories yield nothing.
#[must_use]
pub fn import_assets(
    workspace_root: &Path,
    import_dir: &Path,
    dir_name: &str,
    case_root: &Path,
) -> Vec<PathBuf> {
    let mut assets = Vec::new();
    for ext in ["yml", "yaml"] {
        let candidate = workspace_root
            .join(import_dir)
            .join(format!("{dir_name}.{ext}"));
        if candidate.is_file() {
            assets.push(candidate);
        }
    }
    if !import_dir.is_absolute() {
        let per_unit = match ac_services::workspace_layout(workspace_root) {
            ac_services::UnitLayout::PerProblem => workspace_root.join(dir_name).join(import_dir),
            ac_services::UnitLayout::SinglePackage => case_root.to_path_buf(),
        };
        if let Ok(entries) = std::fs::read_dir(&per_unit) {
            let mut found: Vec<PathBuf> = entries
                .flatten()
                .map(|entry| entry.path())
                .filter(|path| {
                    path.is_file()
                        && path
                            .extension()
                            .is_some_and(|ext| ext == "yml" || ext == "yaml")
                })
                .collect();
            found.sort();
            assets.extend(found);
        }
    }
    assets.sort();
    assets.dedup();
    assets
}

/// Imports one testcase YAML asset into `case_root`: parse the
/// document, then materialize `<name>.in`/`.out` directly under it
/// unless `materialize` is `false`.
///
/// # Errors
///
/// Returns a description when the file cannot be read, the YAML is
/// malformed, or a case name is unsafe / cannot be written.
pub fn import_yaml_asset(
    case_root: &Path,
    yaml_path: &Path,
    materialize: bool,
) -> Result<
    (
        Vec<ac_algorithm::testcase_yaml::YamlCase>,
        Vec<ImportedWrite>,
    ),
    String,
> {
    let text = std::fs::read_to_string(yaml_path)
        .map_err(|err| format!("cannot read {}: {err}", yaml_path.display()))?;
    let cases = ac_algorithm::testcase_yaml::parse_cases(&text)?;
    let writes = if materialize {
        materialize_import(case_root, &cases)?
    } else {
        Vec::new()
    };
    Ok((cases, writes))
}

/// Builds the wire report for a YAML import (no generation involved).
#[must_use]
pub fn import_report(
    session: &SessionId,
    problem: &str,
    task: Option<&str>,
    cases: &[ac_algorithm::testcase_yaml::YamlCase],
    writes: &[ImportedWrite],
) -> CasesReport {
    let by_name: std::collections::BTreeMap<&str, &ImportedWrite> = writes
        .iter()
        .map(|write| (write.name.as_str(), write))
        .collect();
    CasesReport {
        session: session.clone(),
        problem: problem.to_owned(),
        task: task.map(str::to_owned),
        lang: None,
        seed_base: generate::DEFAULT_SEED_BASE,
        cases: cases
            .iter()
            .map(|case| {
                let write = by_name.get(case.name.trim()).copied();
                GeneratedCaseReport {
                    name: case.name.clone(),
                    mode: "imported".to_owned(),
                    seed: 0,
                    path: write.map(|w| w.input.clone()),
                }
            })
            .collect(),
        skipped: Vec::new(),
        unsupported: None,
        materialized: !writes.is_empty(),
        written: writes
            .iter()
            .flat_map(|write| {
                [Some(write.input.clone()), write.output.clone()]
                    .into_iter()
                    .flatten()
            })
            .collect(),
    }
}

/// Runs the full generation pipeline for one problem.
///
/// `task` seeds the PRNG (task screen name preferred; directory label
/// otherwise). Extraction failures (no usable format/constraint
/// sections) surface as `unsupported` — conservative skip, not an
/// error. Only materialization I/O errors are returned.
///
/// # Errors
///
/// [`std::io::Error`] description when writing `testcases/generated/`
/// fails.
pub fn generate_for_problem(
    session: &SessionId,
    problem: &str,
    task: Option<&str>,
    statement: &ProblemStatement,
    case_root: &Path,
    options: &GenerateOptions,
) -> Result<CasesReport, String> {
    let spec_input = match extract_spec_input(statement, options.lang.as_deref()) {
        Ok(input) => input,
        Err(reason) => {
            return Ok(CasesReport {
                session: session.clone(),
                problem: problem.to_owned(),
                task: task.map(str::to_owned),
                lang: None,
                seed_base: options.seed_base,
                cases: Vec::new(),
                skipped: Vec::new(),
                unsupported: Some(reason),
                materialized: false,
                written: Vec::new(),
            });
        }
    };
    let seed_task = task.unwrap_or(problem);
    let outcome = generate::generate_cases(
        &spec_input.input_format,
        &spec_input.constraints,
        seed_task,
        options.seed_base,
    );

    let mut written_paths: std::collections::BTreeMap<String, PathBuf> =
        std::collections::BTreeMap::new();
    if options.materialize && outcome.unsupported.is_none() {
        for (name, path) in
            materialize(case_root, &outcome).map_err(|err| format!("cannot write cases: {err}"))?
        {
            written_paths.insert(name, path);
        }
    }

    let cases = outcome
        .cases
        .iter()
        .map(|case| {
            // Discovered name: `generated/<mode>` under testcases/.
            let discovered = format!("{GENERATED_DIR}/{}", case.mode.name());
            GeneratedCaseReport {
                name: discovered,
                mode: case.mode.name().to_owned(),
                seed: case.seed,
                path: written_paths.get(&case.name).cloned(),
            }
        })
        .collect();
    let skipped = outcome
        .skipped
        .iter()
        .map(|skip| SkippedReport {
            mode: skip.mode.name().to_owned(),
            reason: skip.reason.clone(),
        })
        .collect();

    let materialized = !written_paths.is_empty();
    Ok(CasesReport {
        session: session.clone(),
        problem: problem.to_owned(),
        task: task.map(str::to_owned),
        lang: Some(spec_input.lang),
        seed_base: options.seed_base,
        cases,
        skipped,
        unsupported: outcome.unsupported,
        materialized,
        written: written_paths.into_values().collect(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use ac_network::parsers::problem::{LocalizedStatement, Sample, StatementSection};

    fn section(title: &str, lines: &[&str], pres: &[&str]) -> StatementSection {
        StatementSection {
            title: title.to_owned(),
            body_text: lines.join(" "),
            body_html: String::new(),
            body_lines: lines.iter().map(|l| (*l).to_owned()).collect(),
            pre_texts: pres.iter().map(|p| (*p).to_owned()).collect(),
        }
    }

    fn statement(lang: &str, sections: Vec<StatementSection>) -> ProblemStatement {
        ProblemStatement {
            problem_ref: ac_services::ProblemRef::new("abc351", "abc351_a").expect("valid"),
            score: None,
            time_limit: None,
            memory_limit: None,
            statements: vec![LocalizedStatement {
                lang: lang.to_owned(),
                sections,
                samples: vec![Sample {
                    input: "1\n".to_owned(),
                    output: "1\n".to_owned(),
                }],
            }],
        }
    }

    #[test]
    fn extracts_format_and_constraints() {
        let st = statement(
            "ja",
            vec![
                section("入力", &[], &["N M\nA_1 A_2 ... A_N\n"]),
                section(
                    "制約",
                    &["$1 \\leq N \\leq 10$", "$1 \\leq A_i \\leq N$"],
                    &[],
                ),
            ],
        );
        let input = extract_spec_input(&st, None).expect("extract");
        assert_eq!(input.input_format, "N M\nA_1 A_2 ... A_N\n");
        assert_eq!(input.lang, "ja");
        assert_eq!(input.constraints.len(), 2);
    }

    #[test]
    fn english_sections_and_lang_preference() {
        let mut st = statement(
            "en",
            vec![
                section("Input", &[], &["N\n"]),
                section("Constraints", &["1 <= N <= 10"], &[]),
            ],
        );
        st.statements.push(LocalizedStatement {
            lang: "ja".to_owned(),
            sections: vec![
                section("入力", &[], &["M\n"]),
                section("制約", &["1 <= M <= 5"], &[]),
            ],
            samples: vec![],
        });
        let input = extract_spec_input(&st, Some("ja")).expect("extract");
        assert_eq!(input.input_format, "M\n");
        assert_eq!(input.lang, "ja");
        // No hint → ja preferred over en.
        let input = extract_spec_input(&st, None).expect("extract");
        assert_eq!(input.lang, "ja");
    }

    #[test]
    fn missing_format_section_is_an_error() {
        let st = statement("en", vec![section("Constraints", &["1 <= N <= 5"], &[])]);
        assert!(extract_spec_input(&st, None).is_err());
    }

    #[test]
    fn materialize_writes_mode_files() {
        let tmp = tempfile::tempdir().expect("tmp");
        let problem = tmp.path().join("a");
        std::fs::create_dir_all(&problem).expect("mkdir");
        let outcome = generate::generate_cases(
            "N\n",
            &["1 <= N <= 3".to_owned()],
            "abc351_a",
            generate::DEFAULT_SEED_BASE,
        );
        assert!(outcome.unsupported.is_none());
        let written = materialize(&problem.join("testcases"), &outcome).expect("materialize");
        assert_eq!(written.len(), outcome.cases.len());
        for (_name, path) in &written {
            assert!(path.starts_with(problem.join("testcases").join(GENERATED_DIR)));
            assert!(path.extension().is_some_and(|e| e == "in"));
            assert!(std::fs::read_to_string(path).expect("read").ends_with('\n'));
        }
    }

    #[test]
    fn import_assets_finds_both_layouts() {
        let tmp = tempfile::tempdir().expect("tmp");
        let root = tmp.path();
        let problem = root.join("a");
        std::fs::create_dir_all(problem.join("testcases")).expect("mkdir");
        std::fs::create_dir_all(root.join("testcases")).expect("mkdir root tc");
        std::fs::write(root.join("testcases/a.yml"), "cases: []\n").expect("write");
        std::fs::write(root.join("testcases/a.yaml"), "cases: []\n").expect("write");
        std::fs::write(root.join("testcases/b.yml"), "cases: []\n").expect("write");
        std::fs::write(problem.join("testcases/extra.yml"), "cases: []\n").expect("write");
        std::fs::write(problem.join("testcases/notes.txt"), "x").expect("write");

        let assets = import_assets(
            root,
            Path::new("testcases"),
            "a",
            &problem.join("testcases"),
        );
        let names: Vec<PathBuf> = assets
            .iter()
            .map(|p| p.strip_prefix(root).expect("rel").to_path_buf())
            .collect();
        assert_eq!(
            names,
            [
                Path::new("a").join("testcases").join("extra.yml"),
                Path::new("testcases").join("a.yaml"),
                Path::new("testcases").join("a.yml"),
            ]
        );
    }

    #[test]
    fn import_assets_absolute_dir_skips_per_problem_scan() {
        let tmp = tempfile::tempdir().expect("tmp");
        let root = tmp.path().join("ws");
        let assets_dir = tmp.path().join("assets");
        let problem = root.join("a");
        std::fs::create_dir_all(&assets_dir).expect("mkdir assets");
        std::fs::create_dir_all(problem.join("testcases")).expect("mkdir tc");
        std::fs::write(assets_dir.join("a.yml"), "cases: []\n").expect("write");
        std::fs::write(problem.join("testcases/extra.yml"), "cases: []\n").expect("write");

        let assets = import_assets(&root, &assets_dir, "a", &problem.join("testcases"));
        assert_eq!(assets, vec![assets_dir.join("a.yml")]);
    }

    #[test]
    fn import_yaml_asset_materializes_and_reports_errors() {
        let tmp = tempfile::tempdir().expect("tmp");
        let problem = tmp.path().join("a");
        let yaml = tmp.path().join("cases.yml");
        std::fs::write(
            &yaml,
            "cases:\n  - name: sample1\n    in: |\n      1\n    out: |\n      1\n",
        )
        .expect("yaml");
        let (cases, writes) =
            import_yaml_asset(&problem.join("testcases"), &yaml, true).expect("import");
        assert_eq!(cases.len(), 1);
        assert_eq!(writes.len(), 1);
        assert!(problem.join("testcases/sample1.in").is_file());
        assert!(problem.join("testcases/sample1.out").is_file());

        let bad = tmp.path().join("bad.yml");
        std::fs::write(&bad, "cases: [unclosed").expect("write");
        assert!(import_yaml_asset(&problem.join("testcases"), &bad, true).is_err());
    }

    #[test]
    fn materialized_cases_discover_as_generated() {
        // End-to-end: files written by `materialize` are picked up by
        // `discover_manual_cases` as `generated/<mode>` execution-check
        // cases (no expected output → ExecutionPass path).
        let tmp = tempfile::tempdir().expect("tmp");
        let problem = tmp.path().join("a");
        std::fs::create_dir_all(&problem).expect("mkdir");
        let outcome = generate::generate_cases(
            "N\n",
            &["1 <= N <= 3".to_owned()],
            "abc351_a",
            generate::DEFAULT_SEED_BASE,
        );
        materialize(&problem.join("testcases"), &outcome).expect("materialize");
        let cases = crate::testrun::discover_manual_cases(&problem).expect("discover");
        assert_eq!(cases.len(), outcome.cases.len());
        for case in &cases {
            assert_eq!(case.kind, ac_algorithm::case::CaseKind::Generated);
            assert!(case.name.starts_with("generated/"));
            assert!(case.expected.is_none());
        }
    }
}
