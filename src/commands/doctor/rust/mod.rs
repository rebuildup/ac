//! Requested and effective competition toolchains in Cargo's contest cwd.

use std::env;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::io::ErrorKind;
use std::path::{Component, Path, PathBuf};
use std::process::Command;

use serde_json::json;
use toml_edit::{DocumentMut, Item};

use crate::error::{AppError, Result, io};
use crate::workspace::scope::{ScopeKind, resolve_scope};
use crate::workspace::{boundary, find_root};

mod dependencies;

use super::{Check, PROBE_TIMEOUT, output_bounded};

pub(super) fn checks(cwd: &Path) -> Vec<Check> {
    let Some(root) = find_root(cwd) else {
        return Vec::new();
    };
    let scope = match resolve_scope(&root, cwd) {
        Ok(scope) => scope,
        Err(err) => return vec![Check::fail("rust-environment", err.to_string())],
    };
    let (directory, contest) = match &scope.kind {
        ScopeKind::Collection => (root.root.as_path(), None),
        ScopeKind::Contest(contest) | ScopeKind::Problem { contest, .. } => {
            (contest.dir.as_path(), Some(contest.name.as_str()))
        }
    };
    let expected = match crate::rust_env::doctor_expectation(&root) {
        Ok(expected) => expected,
        Err(err) => return vec![Check::fail("rust-environment", err.to_string())],
    };
    let mut checks = vec![if expected.confirmed {
        Check::ok(
            "rust-official",
            format!(
                "Rust/Cargo {} verified via {}",
                expected.official, expected.source
            ),
        )
    } else {
        Check::warn(
            "rust-official",
            format!(
                "Rust/Cargo {} is the last known value ({}); run atc doctor --sync-rust",
                expected.official, expected.source
            ),
        )
    }];
    let pin = if contest.is_some() {
        match contest_pin(directory) {
            Ok(pin) => pin,
            Err(err) => {
                checks.push(Check::fail("rust-environment", err.to_string()));
                return checks;
            }
        }
    } else {
        Some(expected.collection)
    };
    let Some(pin) = pin else {
        checks.push(Check::warn(
            "rust-environment",
            format!(
                "{}: no exact Rust toolchain pin to verify",
                directory.display()
            ),
        ));
        return checks;
    };
    if !crate::rust_env::exact_version(&pin) {
        checks.push(Check::warn(
            "rust-environment",
            format!(
                "{}: toolchain `{pin}` is not an exact Rust release",
                directory.display()
            ),
        ));
        return checks;
    }
    let result = inspect_tools(directory, &pin);
    let can_probe_cargo = result.failure.is_none() && result.cargo.as_deref() == Some(pin.as_str());
    checks.push(result.check(directory, contest, &pin, &expected.official));
    if contest.is_some() {
        match dependencies::checks(&root, directory, can_probe_cargo) {
            Ok(rows) => checks.extend(rows),
            Err(error) => checks.push(Check::warn("rust-dependencies", error.to_string())),
        }
    }
    checks
}

/// A direct Rustup override is known before Cargo starts, with no probe.
pub(super) fn check_explicit_override(dir: &Path, override_name: Option<&str>) -> Result<()> {
    let Some(effective) = override_name
        .and_then(|toolchain| toolchain.split('-').next())
        .filter(|version| crate::rust_env::exact_version(version))
    else {
        return Ok(());
    };
    if let Some(pin) = contest_pin(dir)?
        && crate::rust_env::exact_version(&pin)
        && effective != pin
    {
        return Err(AppError::usage(format!(
            "{} requires Rust {pin}, but RUSTUP_TOOLCHAIN selects {effective}; unset the override and run atc doctor",
            dir.display()
        )));
    }
    Ok(())
}

fn contest_pin(dir: &Path) -> Result<Option<String>> {
    for name in ["rust-toolchain", "rust-toolchain.toml"] {
        let path = dir.join(name);
        boundary::reject_linked_components(dir, &path)?;
        match fs::symlink_metadata(&path) {
            Ok(meta) if meta.is_file() => (),
            Ok(_) => {
                return Err(AppError::usage(format!(
                    "`{}` must be a regular file",
                    path.display()
                )));
            }
            Err(e) if e.kind() == ErrorKind::NotFound => continue,
            Err(e) => return Err(io(&path, e)),
        }
        let text = fs::read_to_string(&path).map_err(|e| io(&path, e))?;
        if name == "rust-toolchain"
            && text.split_whitespace().count() == 1
            && !text.trim_start().starts_with('[')
        {
            return Ok(Some(text.trim().to_owned()));
        }
        let doc: DocumentMut = text.parse().map_err(|_| {
            AppError::usage(format!(
                "invalid toolchain declaration at `{}`",
                path.display()
            ))
        })?;
        return Ok(doc
            .get("toolchain")
            .and_then(Item::as_table_like)
            .and_then(|table| table.get("channel"))
            .and_then(Item::as_str)
            .map(str::to_owned));
    }
    Ok(None)
}

#[derive(Default)]
struct ToolResult {
    cargo: Option<String>,
    rustc: Option<String>,
    installed: Option<bool>,
    failure: Option<String>,
    unverified: Option<String>,
}

impl ToolResult {
    fn check(self, dir: &Path, contest: Option<&str>, requested: &str, official: &str) -> Check {
        let Self {
            cargo,
            rustc,
            installed,
            failure,
            unverified,
        } = self;
        let target = contest.unwrap_or("collection");
        let version = |v: &Option<String>| v.clone().unwrap_or_else(|| "unverified".to_owned());
        let detail = format!(
            "{target} ({}): official {official}, requested {requested}, effective Cargo {}, rustc {}",
            dir.display(),
            version(&cargo),
            version(&rustc)
        );
        let data = json!({
            "target": target, "directory": dir.display().to_string(),
            "official": official, "requested": requested, "cargo": cargo, "rustc": rustc,
            "rustup_installed": installed,
        });
        let mismatch = cargo.as_deref().is_some_and(|v| v != requested)
            || rustc.as_deref().is_some_and(|v| v != requested);
        let row = if let Some(failure) = failure {
            Check::fail("rust-environment", format!("{detail}; {failure}"))
        } else if mismatch {
            Check::fail(
                "rust-environment",
                format!(
                    "{detail}; check RUSTUP_TOOLCHAIN, directory overrides, PATH and Cargo's compiler configuration"
                ),
            )
        } else if let Some(reason) = unverified {
            Check::warn("rust-environment", format!("{detail}; {reason}"))
        } else if requested == official {
            Check::ok("rust-environment", detail)
        } else {
            Check::warn(
                "rust-environment",
                format!("{detail}; the requested toolchain differs from official Rust"),
            )
        };
        row.with_data(data)
    }
}

fn inspect_tools(dir: &Path, requested: &str) -> ToolResult {
    let mut result = ToolResult::default();
    let cargo = probe(dir, "cargo", &["--version"]);
    result.cargo = cargo
        .as_deref()
        .and_then(|text| release(text, "cargo"))
        .map(str::to_owned);
    if uses_rustup_proxy(dir) {
        inspect_pin(dir, requested, &mut result);
    }
    if cargo.is_none() {
        result.failure.get_or_insert_with(|| {
            "cargo --version failed; check PATH and the active toolchain".to_owned()
        });
    } else if result.cargo.is_none() {
        result.unverified = Some("unrecognized cargo --version response".to_owned());
    }
    match compiler(dir) {
        Ok(Some(executable)) => {
            let rustc = probe(dir, &executable, &["--version"]);
            result.rustc = rustc
                .as_deref()
                .and_then(|text| release(text, "rustc"))
                .map(str::to_owned);
            if rustc.is_none() {
                result.failure.get_or_insert_with(|| {
                    "effective rustc --version failed; check PATH, RUSTC and Cargo build.rustc"
                        .to_owned()
                });
            } else if result.rustc.is_none() {
                result
                    .unverified
                    .get_or_insert_with(|| "unrecognized rustc --version response".to_owned());
            }
        }
        Ok(None) => {
            result.unverified =
                Some("Cargo compiler wrapper configured; inspect its effective rustc".to_owned());
        }
        Err(err) => result.unverified = Some(err.to_string()),
    }
    result
}

fn inspect_pin(dir: &Path, requested: &str, result: &mut ToolResult) {
    for tool in ["cargo", "rustc"] {
        let Some(path) = probe(dir, "rustup", &["which", "--toolchain", requested, tool]) else {
            result.installed = Some(false);
            result.failure = Some(format!(
                "required Rust toolchain is unavailable; run rustup toolchain install {requested}"
            ));
            return;
        };
        if probe(dir, path.trim(), &["--version"])
            .as_deref()
            .and_then(|text| release(text, tool))
            != Some(requested)
        {
            result.failure = Some(format!(
                "required {tool} is not runnable; repair the {requested} toolchain"
            ));
        }
    }
    result.installed = Some(true);
}

fn release<'a>(text: &'a str, tool: &str) -> Option<&'a str> {
    let mut words = text.split_whitespace();
    if words.next()? != tool {
        return None;
    }
    words
        .next()
        .filter(|version| version.as_bytes().first().is_some_and(u8::is_ascii_digit))
}

fn probe(dir: &Path, executable: impl AsRef<OsStr>, args: &[&str]) -> Option<String> {
    let mut cmd = Command::new(executable);
    super::without_tool_install(cmd.args(args).current_dir(dir));
    let output = output_bounded(&mut cmd, PROBE_TIMEOUT).ok()??;
    output
        .status
        .success()
        .then(|| String::from_utf8(output.stdout).ok())
        .flatten()
}

fn uses_rustup_proxy(dir: &Path) -> bool {
    let (Some(cargo), Some(rustup)) = (tool_on_path(dir, "cargo"), tool_on_path(dir, "rustup"))
    else {
        return false;
    };
    if let (Ok(cargo), Ok(rustup)) = (cargo.canonicalize(), rustup.canonicalize()) {
        if cargo == rustup {
            return rustup
                .file_stem()
                .is_some_and(|name| name.eq_ignore_ascii_case("rustup"));
        }
    }
    if let (Ok(cargo_meta), Ok(rustup_meta)) = (cargo.metadata(), rustup.metadata()) {
        // Rustup can install either links or copies of a single executable.
        if cargo_meta.len() == rustup_meta.len() && cargo_meta.len() < 64 * 1024 * 1024 {
            return fs::read(cargo)
                .ok()
                .zip(fs::read(rustup).ok())
                .is_some_and(|(a, b)| a == b);
        }
    }
    false
}

fn tool_on_path(cwd: &Path, name: &str) -> Option<PathBuf> {
    let path = env::var_os("PATH")?;
    env::split_paths(&path)
        .map(|dir| {
            cwd.join(dir)
                .join(format!("{name}{}", env::consts::EXE_SUFFIX))
        })
        .find(|p| super::is_executable(p))
}

fn compiler(dir: &Path) -> Result<Option<OsString>> {
    let config = cargo_build_config(dir)?;
    for (vars, wrapper) in [
        (
            ["RUSTC_WRAPPER", "CARGO_BUILD_RUSTC_WRAPPER"],
            &config.wrapper,
        ),
        (
            [
                "RUSTC_WORKSPACE_WRAPPER",
                "CARGO_BUILD_RUSTC_WORKSPACE_WRAPPER",
            ],
            &config.workspace_wrapper,
        ),
    ] {
        if vars
            .into_iter()
            .find_map(env::var_os)
            .or_else(|| wrapper.clone())
            .is_some_and(|value| !value.is_empty())
        {
            return Ok(None);
        }
    }
    Ok(Some(
        env::var_os("RUSTC")
            .or_else(|| env::var_os("CARGO_BUILD_RUSTC"))
            .map(|value| resolve_executable(value, dir))
            .or(config.rustc)
            .unwrap_or_else(|| OsString::from("rustc")),
    ))
}

#[derive(Default)]
struct BuildConfig {
    rustc: Option<OsString>,
    wrapper: Option<OsString>,
    workspace_wrapper: Option<OsString>,
}

fn cargo_build_config(dir: &Path) -> Result<BuildConfig> {
    let mut config = BuildConfig::default();
    let home = env::var_os("CARGO_HOME")
        .map(|path| dir.join(path))
        .or_else(|| {
            env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
                .map(|home| PathBuf::from(home).join(".cargo"))
        });
    for cargo_dir in dir.ancestors().map(|path| path.join(".cargo")).chain(home) {
        let base = cargo_dir.parent().unwrap_or(dir);
        for file in ["config", "config.toml"] {
            let path = cargo_dir.join(file);
            match fs::metadata(&path) {
                Ok(meta) if meta.is_file() => (),
                Ok(_) => {
                    return Err(AppError::usage(format!(
                        "Cargo config `{}` must be a regular file",
                        path.display()
                    )));
                }
                Err(e) if e.kind() == ErrorKind::NotFound => continue,
                Err(e) => return Err(io(&path, e)),
            }
            let text = fs::read_to_string(&path).map_err(|e| io(&path, e))?;
            let doc: DocumentMut = text.parse().map_err(|_| {
                AppError::usage(format!(
                    "cannot read Cargo compiler settings from `{}`",
                    path.display()
                ))
            })?;
            if let Some(build) = doc.get("build").and_then(Item::as_table_like) {
                for (key, value) in [
                    ("rustc", &mut config.rustc),
                    ("rustc-wrapper", &mut config.wrapper),
                    ("rustc-workspace-wrapper", &mut config.workspace_wrapper),
                ] {
                    if value.is_none() {
                        if let Some(item) = build.get(key) {
                            let executable = item.as_str().ok_or_else(|| {
                                AppError::usage(format!("unsupported Cargo build.{key} setting"))
                            })?;
                            *value = Some(resolve_executable(OsString::from(executable), base));
                        }
                    }
                }
            }
            break;
        }
    }
    Ok(config)
}

fn resolve_executable(value: OsString, base: &Path) -> OsString {
    let path = Path::new(&value);
    if path.is_relative()
        && (path.components().count() > 1 || path.components().next() == Some(Component::CurDir))
    {
        return base.join(path).into_os_string();
    }
    value
}

#[cfg(test)]
mod tests;
