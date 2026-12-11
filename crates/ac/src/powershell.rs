//! Opt-in shell integration for `ac` command resolution (#465;
//! onboarding contract §3).
//!
//! Windows PowerShell ships a built-in `ac` alias for `Add-Content`
//! that shadows every `ac`/`ac.exe` on `PATH`. This module implements
//! the contract: the user explicitly runs `ac integration powershell
//! install|uninstall|status`; only the default `Add-Content` alias is
//! managed; user-defined aliases, functions, and cmdlets named `ac`
//! are preserved and abort the change; `uninstall` restores the
//! previous resolution. No profile, execution-policy, or system `PATH`
//! change happens without this explicit command.

use std::path::PathBuf;

/// First line of the managed profile block.
const BLOCK_BEGIN: &str = "# >>> ac-integrated: begin (managed by `ac integration powershell`) >>>";
/// Last line of the managed profile block.
const BLOCK_END: &str = "# <<< ac-integrated: end <<<";

/// A PowerShell host we can manage: the executable to probe and the
/// profile it loads for the current user.
struct Host {
    /// Display name (`powershell` = Windows PowerShell 5.1, `pwsh` =
    /// PowerShell 7+).
    name: &'static str,
    /// Executable invoked for profile lookup, inspection, and
    /// verification.
    exe: &'static str,
}

const HOSTS: &[Host] = &[
    Host {
        name: "powershell",
        exe: "powershell.exe",
    },
    Host {
        name: "pwsh",
        exe: "pwsh.exe",
    },
];

/// Runs `<exe>` with the given `-Command` script and returns stdout.
/// `profile` controls whether the host loads its profiles: `true`
/// verifies what a new interactive shell resolves; `false` inspects
/// the raw state before our managed block runs.
fn run_host(host: &Host, script: &str, profile: bool) -> Option<String> {
    let mut command = std::process::Command::new(host.exe);
    command.arg("-NoLogo");
    if !profile {
        command.arg("-NoProfile");
    }
    command.arg("-Command").arg(script);
    let output = command.output().ok()?;
    if !output.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// Asks the host for `$PROFILE.CurrentUserAllHosts` without loading
/// any profile.
fn profile_path(host: &Host) -> Option<PathBuf> {
    let out = run_host(
        host,
        "[Console]::OutputEncoding=[System.Text.Encoding]::UTF8; $PROFILE.CurrentUserAllHosts",
        false,
    )?;
    let path = out.trim();
    (!path.is_empty()).then(|| PathBuf::from(path))
}

/// Script fragment resolving every `ac` candidate into
/// `TYPE|NAME|DEF|SOURCE` lines, in precedence order.
const INSPECT_SCRIPT: &str = "[Console]::OutputEncoding=[System.Text.Encoding]::UTF8; \
Get-Command ac -All -ErrorAction SilentlyContinue | ForEach-Object { \
'{0}|{1}|{2}|{3}' -f $_.CommandType, $_.Name, \
($_.Definition -replace '\\|','/'), ($_.Source -replace '\\|','/') }";

/// Script resolving only the winning `ac` command into `TYPE|DEF`.
const VERIFY_SCRIPT: &str = "[Console]::OutputEncoding=[System.Text.Encoding]::UTF8; \
$c = Get-Command ac -ErrorAction SilentlyContinue; \
if ($null -eq $c) { 'None|' } else { '{0}|{1}' -f $c.CommandType, $c.Definition }";

/// One `Get-Command ac` resolution row.
#[derive(Debug)]
enum Resolution {
    /// The built-in `Add-Content` alias — the only alias we manage.
    DefaultAlias,
    /// A user-defined alias (any other definition).
    ForeignAlias(String),
    /// Function, filter, cmdlet, or external script named `ac`.
    ForeignCommand(String),
    /// An `ac`/`ac.exe` application found on `PATH`.
    Application,
    /// Nothing named `ac` resolved.
    None,
}

/// Parses `INSPECT_SCRIPT` output into resolution rows.
fn parse_resolutions(output: &str) -> Vec<Resolution> {
    output
        .lines()
        .filter_map(|line| {
            let mut parts = line.splitn(4, '|');
            let kind = parts.next()?;
            let _name = parts.next()?;
            let definition = parts.next().unwrap_or("");
            Some(match kind {
                "Alias" if definition == "Add-Content" => Resolution::DefaultAlias,
                "Alias" => Resolution::ForeignAlias(definition.to_string()),
                "Application" => Resolution::Application,
                "None" => Resolution::None,
                other => Resolution::ForeignCommand(format!("{other}:{definition}")),
            })
        })
        .collect()
}

/// The resolution a bare `ac` would get: the first row `Get-Command`
/// reports (aliases precede functions, which precede applications).
fn primary_resolution(rows: &[Resolution]) -> &Resolution {
    rows.first().unwrap_or(&Resolution::None)
}

/// Whether `install` may proceed for this host: only the default
/// `Add-Content` alias, applications, or nothing may be present. Any
/// user-defined command named `ac` aborts with its description.
fn install_blocker(rows: &[Resolution]) -> Option<String> {
    match primary_resolution(rows) {
        Resolution::ForeignAlias(def) => {
            Some(format!("`ac` is already a user-defined alias ({def})"))
        }
        Resolution::ForeignCommand(desc) => Some(format!("`ac` already resolves to {desc}")),
        Resolution::DefaultAlias | Resolution::Application | Resolution::None => None,
    }
}

/// The path we embed in the profile and compare against: `current_exe`
/// may carry a `\\?\` verbatim prefix that is noise inside PowerShell.
fn exe_display(exe: &std::path::Path) -> String {
    let text = exe.display().to_string();
    text.strip_prefix("\\\\?\\").unwrap_or(&text).to_string()
}

/// PowerShell snippet written between the managed markers. It
/// re-checks the live resolution at every shell start so a later
/// user-defined `ac` is never clobbered.
fn profile_block(exe: &std::path::Path) -> String {
    // Single-quoted PowerShell literal; `'` escapes as `''`.
    let path = exe_display(exe).replace('\'', "''");
    format!(
        "{BLOCK_BEGIN}\n\
         $__acCmd = Get-Command ac -ErrorAction SilentlyContinue\n\
         $__acOk = $false\n\
         if ($null -eq $__acCmd) {{ $__acOk = $true }}\n\
         elseif ($__acCmd.CommandType -eq 'Alias' -and $__acCmd.Definition -eq 'Add-Content') {{\n\
         \x20   Remove-Item -Path Alias:\\ac -Force -ErrorAction SilentlyContinue\n\
         \x20   $__acOk = $true\n\
         }}\n\
         elseif ($__acCmd.CommandType -eq 'Application') {{ $__acOk = $true }}\n\
         if ($__acOk) {{\n\
         \x20   Set-Alias -Name ac -Value '{path}' -Option AllScope -Scope Global -Force\n\
         }} else {{\n\
         \x20   Write-Warning \"ac integration skipped: 'ac' resolves to $($__acCmd.CommandType) '$($__acCmd.Definition)'\"\n\
         }}\n\
         Remove-Variable __acCmd, __acOk -ErrorAction SilentlyContinue\n\
         {BLOCK_END}\n"
    )
}

/// Removes a previously written managed block. Returns the remaining
/// content; `None` when nothing managed was present.
fn strip_block(content: &str) -> Option<String> {
    let begin = content.find(BLOCK_BEGIN)?;
    let end = content.find(BLOCK_END)? + BLOCK_END.len();
    let mut rest = String::with_capacity(content.len());
    rest.push_str(&content[..begin]);
    rest.push_str(&content[end..]);
    Some(rest)
}

fn read_profile(path: &std::path::Path) -> String {
    std::fs::read_to_string(path).unwrap_or_default()
}

/// Outcome of one host's install attempt.
enum HostOutcome {
    /// Managed block written (or refreshed) and verified in a new
    /// shell.
    Installed { profile: PathBuf, verified: bool },
    /// Nothing to do: resolution already points at our binary.
    Already { profile: PathBuf },
    /// Skipped because the host executable is unavailable.
    Unavailable,
    /// Refused: a user-defined `ac` command would be clobbered, or the
    /// profile is not writable.
    Refused(String),
}

fn install_host(host: &Host, exe: &std::path::Path) -> HostOutcome {
    let Some(profile) = profile_path(host) else {
        return HostOutcome::Unavailable;
    };
    let Some(raw) = run_host(host, INSPECT_SCRIPT, false) else {
        return HostOutcome::Unavailable;
    };
    let rows = parse_resolutions(&raw);
    if let Some(reason) = install_blocker(&rows) {
        return HostOutcome::Refused(reason);
    }
    // Already managed and pointing at this binary?
    let existing = read_profile(&profile);
    if existing.contains(BLOCK_BEGIN) && existing.contains(&exe_display(exe)) {
        return HostOutcome::Already { profile };
    }
    let block = profile_block(exe);
    let updated = if let Some(rest) = strip_block(&existing) {
        format!("{}{}", rest.trim_end_matches(['\r', '\n']), "\n") + &block
    } else {
        let mut content = existing;
        if !content.is_empty() && !content.ends_with('\n') {
            content.push('\n');
        }
        content + &block
    };
    if let Some(parent) = profile.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if std::fs::write(&profile, updated).is_err() {
        return HostOutcome::Refused(format!("cannot write {}", profile.display()));
    }
    // Verify in a fresh shell that loads the profile: the winning
    // `ac` command must be our managed alias targeting this binary.
    let want = exe_display(exe);
    let verified = run_host(host, VERIFY_SCRIPT, true).is_some_and(|out| {
        let mut parts = out.trim().lines().next().unwrap_or("").splitn(2, '|');
        let kind = parts.next().unwrap_or("");
        let definition = parts.next().unwrap_or("");
        kind == "Alias" && definition == want
    });
    HostOutcome::Installed { profile, verified }
}

fn uninstall_host(host: &Host) -> Option<PathBuf> {
    let profile = profile_path(host)?;
    let content = read_profile(&profile);
    let rest = strip_block(&content)?;
    // If the file held only our block, remove the file entirely so
    // uninstall restores the pre-install state.
    if rest.trim().is_empty() {
        let _ = std::fs::remove_file(&profile);
    } else {
        let _ = std::fs::write(&profile, rest);
    }
    Some(profile)
}

fn describe_resolution(kind: &str, definition: &str, exe: &str) -> String {
    match (kind, definition) {
        ("Alias", "Add-Content") => "Add-Content (built-in alias)".to_string(),
        ("Alias", def) if def == exe => format!("managed alias -> {def}"),
        ("Alias", def) => format!("user alias -> {def}"),
        ("None", _) => "unresolved".to_string(),
        (other, def) => format!("{other}: {def}"),
    }
}

fn status_host(host: &Host, exe: &str) -> Option<String> {
    let profile = profile_path(host)?;
    let managed = read_profile(&profile).contains(BLOCK_BEGIN);
    let resolution = run_host(host, VERIFY_SCRIPT, true).map(|out| {
        let mut parts = out.trim().lines().next().unwrap_or("").splitn(2, '|');
        describe_resolution(parts.next().unwrap_or(""), parts.next().unwrap_or(""), exe)
    });
    Some(format!(
        "  {:<12} profile: {}\n             managed block: {}\n             new-shell `ac`: {}",
        host.name,
        profile.display(),
        if managed { "present" } else { "absent" },
        resolution.as_deref().unwrap_or("host unavailable")
    ))
}

fn guard_windows() -> bool {
    if cfg!(windows) {
        true
    } else {
        eprintln!("`ac integration` is only supported on Windows");
        false
    }
}

/// `ac integration powershell install [--exe PATH]`
pub fn install(exe_override: Option<&std::path::Path>) -> bool {
    if !guard_windows() {
        return false;
    }
    let exe = match exe_override {
        Some(path) => {
            if !path.is_file() {
                eprintln!("error: --exe is not an existing file: {}", path.display());
                return false;
            }
            path.to_path_buf()
        }
        None => match std::env::current_exe() {
            Ok(exe) => exe,
            Err(_) => {
                eprintln!("error: cannot determine the running ac executable path");
                return false;
            }
        },
    };
    let exe = &exe;
    println!("ac executable: {}", exe_display(exe));
    let mut failed = false;
    for host in HOSTS {
        match install_host(host, exe) {
            HostOutcome::Installed { profile, verified } => {
                println!(
                    "  {:<12} installed -> {}{}",
                    host.name,
                    profile.display(),
                    if verified {
                        " (verified in new shell)"
                    } else {
                        " (verification failed)"
                    }
                );
                if !verified {
                    failed = true;
                }
            }
            HostOutcome::Already { profile } => {
                println!(
                    "  {:<12} already managed -> {}",
                    host.name,
                    profile.display()
                );
            }
            HostOutcome::Unavailable => {
                println!("  {:<12} skipped (executable not found)", host.name);
            }
            HostOutcome::Refused(reason) => {
                println!("  {:<12} refused: {reason}", host.name);
                failed = true;
            }
        }
    }
    println!(
        "\nCurrent session is unaffected; restart the shell or dot-source \
         the profile to pick up `ac`. `ac integration powershell uninstall` \
         removes the managed block and restores the default resolution."
    );
    !failed
}

/// `ac integration powershell uninstall`
pub fn uninstall() -> bool {
    if !guard_windows() {
        return false;
    }
    let mut removed = false;
    for host in HOSTS {
        match uninstall_host(host) {
            Some(profile) => {
                println!(
                    "  {:<12} removed managed block -> {}",
                    host.name,
                    profile.display()
                );
                removed = true;
            }
            None => println!("  {:<12} no managed block", host.name),
        }
    }
    if !removed {
        println!("nothing to uninstall");
    }
    true
}

/// `ac integration powershell status`
pub fn status() -> bool {
    if !guard_windows() {
        return false;
    }
    let exe = std::env::current_exe()
        .map(|p| exe_display(&p))
        .unwrap_or_default();
    if !exe.is_empty() {
        println!("this ac: {exe}");
    }
    for host in HOSTS {
        match status_host(host, &exe) {
            Some(line) => println!("{line}"),
            None => println!("  {:<12} host unavailable", host.name),
        }
    }
    true
}
