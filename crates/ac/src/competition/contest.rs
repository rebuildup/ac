//! Contest discovery, registration, and rules assembly for the
//! participation flow (issue #23).
//!
//! [`ContestGateway`] is the injectable seam between the daemon and
//! `AtCoder`: production wires [`ClientGateway`] over
//! [`ac_network::Client`], tests substitute a fake. Everything here is
//! daemon-side orchestration — the CLI only sees the IPC results.
//!
//! Fetches go through `Client::fetch` so rate policy, backoff, and
//! single-flight apply; the shared [`ResponseCache`] is passed per call
//! so the gateway itself stays `'static` inside the daemon handler.

use std::fmt;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use ac_network::error::Error as NetError;
use ac_network::parsers::contest::{
    ContestDetail, ContestSummary, RulesPageInfo, extract_csrf_token, parse_contest_detail,
    parse_contest_list, parse_rules_page,
};
use ac_network::parsers::problem::{
    ProblemStatement, TaskSummary, parse_problem_statement, parse_task_list,
};
use ac_network::policy::DataKind;
use ac_network::session::ATCODER_BASE;
use ac_network::transport::{HttpRequest, Method};
use ac_network::{Client, CredentialStore, ResponseCache, Transport};
use ac_services::ProblemRef;
use ac_services::submit::{
    GatewayError as SubmitGatewayError, OfficialSubmissionRow, PostOutcome, SubmissionGateway,
    SubmissionPost, SubmissionStatusSnapshot, SubmitForm,
};
use ac_session::rules::{ContestKind, ContestPeriod, ContestRules, Division, RulesVersion};
use serde::Serialize;
use sha2::{Digest, Sha256};

/// Errors surfaced by the contest gateway and flow helpers.
#[derive(Debug)]
pub enum GatewayError {
    /// The `AtCoder` client failed (transport, auth, parse, store).
    Network(NetError),
    /// A flow-level rejection (missing CSRF, ambiguous division, …).
    Message(String),
}

impl fmt::Display for GatewayError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Network(err) => write!(f, "{err}"),
            Self::Message(msg) => f.write_str(msg),
        }
    }
}

impl std::error::Error for GatewayError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Network(err) => Some(err),
            Self::Message(_) => None,
        }
    }
}

impl From<NetError> for GatewayError {
    fn from(err: NetError) -> Self {
        Self::Network(err)
    }
}

impl From<String> for GatewayError {
    fn from(msg: String) -> Self {
        Self::Message(msg)
    }
}

/// Outcome of the official registration POST.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RegisterOutcome {
    /// The POST was accepted (redirect away from the register endpoint).
    Registered,
    /// The page already showed the contest as entered; treated as success.
    AlreadyRegistered,
}

/// A fetched problem statement plus fetch provenance (C-03, UC-05).
///
/// `fetched_at` is the original fetch time even on cache hits, so the
/// caller can always report when the official page was last seen.
#[derive(Clone, Debug)]
pub struct ProblemFetch {
    /// Parsed statement: per-language sections, samples, limits, score.
    pub statement: ProblemStatement,
    /// Canonical source URL that produced `statement`.
    pub url: String,
    /// Fetch time, unix milliseconds (original fetch time on cache hits).
    pub fetched_at: i64,
    /// SHA-256 of the raw response body, hex.
    pub content_hash: String,
    /// `true` when the body came from the shared cache.
    pub from_cache: bool,
    /// `true` when a stale cache entry was served (offline read path).
    pub stale: bool,
}

/// A fetched task page's raw HTML plus fetch provenance (#157).
///
/// Consumers that need the unparsed document — the `ac-spec`
/// extractor parses `#task-statement` itself — use this instead of
/// [`ProblemFetch`], which only carries the parsed statement.
#[derive(Clone, Debug)]
pub struct StatementHtml {
    /// Canonical source URL that produced `body`.
    pub url: String,
    /// Raw response body bytes.
    pub body: Vec<u8>,
    /// Fetch time, unix milliseconds (original fetch time on cache hits).
    pub fetched_at: i64,
    /// `true` when the body came from the shared cache.
    pub from_cache: bool,
    /// `true` when a stale cache entry was served.
    pub stale: bool,
}

/// One contest's detail-page facts plus registration signal.
#[derive(Clone, Debug)]
pub struct ContestPage {
    /// Parsed detail fields.
    pub detail: ContestDetail,
    /// `true` when the page offers the register action (a
    /// `/contests/{slug}/register` link is present).
    pub registerable: bool,
    /// Embedded CSRF token when the page carries one (login required for
    /// the register POST).
    pub csrf_token: Option<String>,
}

/// The injectable `AtCoder` surface used by the participation flow.
///
/// Implementations must not log or surface credentials; the production
/// impl delegates to [`Client::fetch`]/[`Client::send`].
pub trait ContestGateway: Send + Sync {
    /// `GET /contests/` → parsed contest list.
    fn list_contests(
        &self,
        cache: Option<&dyn ResponseCache>,
    ) -> Result<Vec<ContestSummary>, GatewayError>;

    /// `GET /contests/{slug}` → detail + registration signal + CSRF.
    fn contest_page(
        &self,
        slug: &str,
        cache: Option<&dyn ResponseCache>,
    ) -> Result<ContestPage, GatewayError>;

    /// `GET /contests/{slug}/rules` → [`RulesPageInfo`].
    fn rules_page(
        &self,
        slug: &str,
        cache: Option<&dyn ResponseCache>,
    ) -> Result<RulesPageInfo, GatewayError>;

    /// `GET /contests/{slug}/tasks` → parsed task list.
    fn task_list(
        &self,
        slug: &str,
        cache: Option<&dyn ResponseCache>,
    ) -> Result<Vec<TaskSummary>, GatewayError>;

    /// `GET /contests/{contest}/tasks/{task}` → parsed statement plus
    /// provenance. `contest` is the contest slug, `task` the task screen
    /// name (`abc351_a`).
    fn problem_statement(
        &self,
        contest: &str,
        task: &str,
        cache: Option<&dyn ResponseCache>,
    ) -> Result<ProblemFetch, GatewayError>;

    /// `GET /contests/{contest}/tasks/{task}` → raw page HTML plus
    /// provenance, for consumers that parse the document themselves
    /// (#157 `spec.build`).
    fn statement_html(
        &self,
        contest: &str,
        task: &str,
        cache: Option<&dyn ResponseCache>,
    ) -> Result<StatementHtml, GatewayError>;

    /// Official registration: fetch the contest page for its CSRF token,
    /// then `POST /contests/{slug}/register`. Never retried — a
    /// registration is a one-shot mutation (spike #8 §6 discipline).
    fn register(&self, slug: &str) -> Result<RegisterOutcome, GatewayError>;
}

/// Production [`ContestGateway`] over [`Client::fetch`]/[`Client::send`].
pub struct ClientGateway<T, C> {
    client: Client<T, C>,
}

impl<T, C> ClientGateway<T, C> {
    /// Wraps an configured client.
    pub fn new(client: Client<T, C>) -> Self {
        Self { client }
    }

    /// The wrapped client, for seams that must share its session state
    /// (e.g. [`crate::auth::AuthGateway`]).
    pub(crate) fn client(&self) -> &Client<T, C> {
        &self.client
    }
}

impl<T: Transport, C: CredentialStore> ContestGateway for ClientGateway<T, C> {
    fn list_contests(
        &self,
        cache: Option<&dyn ResponseCache>,
    ) -> Result<Vec<ContestSummary>, GatewayError> {
        let outcome = self.client.fetch(
            DataKind::ContestList,
            &format!("{ATCODER_BASE}/contests/"),
            cache,
        )?;
        Ok(parse_contest_list(&String::from_utf8_lossy(&outcome.body))?)
    }

    fn contest_page(
        &self,
        slug: &str,
        cache: Option<&dyn ResponseCache>,
    ) -> Result<ContestPage, GatewayError> {
        let url = format!("{ATCODER_BASE}/contests/{slug}");
        let outcome = self.client.fetch(DataKind::ContestDetail, &url, cache)?;
        let html = String::from_utf8_lossy(&outcome.body);
        let detail = parse_contest_detail(&html)?;
        let register_path = format!("/contests/{slug}/register");
        Ok(ContestPage {
            detail,
            registerable: html.contains(&register_path),
            csrf_token: extract_csrf_token(&html),
        })
    }

    fn rules_page(
        &self,
        slug: &str,
        cache: Option<&dyn ResponseCache>,
    ) -> Result<RulesPageInfo, GatewayError> {
        let url = format!("{ATCODER_BASE}/contests/{slug}/rules");
        let outcome = self.client.fetch(DataKind::ContestRules, &url, cache)?;
        Ok(parse_rules_page(&String::from_utf8_lossy(&outcome.body))?)
    }

    fn task_list(
        &self,
        slug: &str,
        cache: Option<&dyn ResponseCache>,
    ) -> Result<Vec<TaskSummary>, GatewayError> {
        let url = format!("{ATCODER_BASE}/contests/{slug}/tasks");
        let outcome = self.client.fetch(DataKind::TaskList, &url, cache)?;
        Ok(parse_task_list(&String::from_utf8_lossy(&outcome.body))?)
    }

    fn problem_statement(
        &self,
        contest: &str,
        task: &str,
        cache: Option<&dyn ResponseCache>,
    ) -> Result<ProblemFetch, GatewayError> {
        let url = format!("{ATCODER_BASE}/contests/{contest}/tasks/{task}");
        let outcome = self.client.fetch(DataKind::ProblemStatement, &url, cache)?;
        let statement = parse_problem_statement(&String::from_utf8_lossy(&outcome.body), &url)?;
        Ok(ProblemFetch {
            statement,
            url: outcome.url,
            fetched_at: outcome.fetched_at,
            content_hash: format!("{:x}", Sha256::digest(&outcome.body)),
            from_cache: outcome.from_cache,
            stale: outcome.stale,
        })
    }

    fn statement_html(
        &self,
        contest: &str,
        task: &str,
        cache: Option<&dyn ResponseCache>,
    ) -> Result<StatementHtml, GatewayError> {
        let url = format!("{ATCODER_BASE}/contests/{contest}/tasks/{task}");
        let outcome = self.client.fetch(DataKind::ProblemStatement, &url, cache)?;
        Ok(StatementHtml {
            url: outcome.url,
            body: outcome.body,
            fetched_at: outcome.fetched_at,
            from_cache: outcome.from_cache,
            stale: outcome.stale,
        })
    }

    fn register(&self, slug: &str) -> Result<RegisterOutcome, GatewayError> {
        // Registration is a mutation: require a verified session before
        // any POST. Public reads stay anonymous; an unauthenticated
        // `/register` POST would at best bounce to `/login` and at
        // worst be misread as `AlreadyRegistered` on a 200 re-render.
        self.client.ensure_authenticated()?;
        let page = self.contest_page(slug, None)?;
        let csrf = page.csrf_token.ok_or_else(|| {
            GatewayError::Message(format!(
                "contest `{slug}` page carries no csrf_token; log in and retry"
            ))
        })?;
        let url = format!("{ATCODER_BASE}/contests/{slug}/register");
        let body = urlencoded(&[("csrf_token", csrf.as_str())]);
        let response = self.client.send(&HttpRequest {
            method: Method::Post,
            url,
            headers: vec![(
                "content-type".to_owned(),
                "application/x-www-form-urlencoded".to_owned(),
            )],
            body: Some(body.into_bytes()),
            follow_redirects: false,
        })?;
        Ok(match response.status {
            300..=399 => RegisterOutcome::Registered,
            // A 200 re-render usually means the contest was already
            // entered; the page state is ambiguous, so report it
            // distinctly rather than claiming success.
            200 => RegisterOutcome::AlreadyRegistered,
            status => {
                return Err(GatewayError::Message(format!(
                    "register POST for `{slug}` returned HTTP {status}"
                )));
            }
        })
    }
}

/// Delegates the submission pipeline's gateway seam to the same
/// [`Client`] so contest fetches and submits share one cookie jar, rate
/// policy, and credential store (issue #27).
impl<T: Transport, C: CredentialStore> SubmissionGateway for ClientGateway<T, C> {
    fn submit_form(&self, problem: &ProblemRef) -> Result<SubmitForm, SubmitGatewayError> {
        self.client.submit_form(problem)
    }

    fn my_submissions(
        &self,
        contest: &str,
        page: u32,
    ) -> Result<Vec<OfficialSubmissionRow>, SubmitGatewayError> {
        self.client.my_submissions(contest, page)
    }

    fn submission_status(
        &self,
        contest: &str,
        submission_ids: &[String],
    ) -> Result<SubmissionStatusSnapshot, SubmitGatewayError> {
        self.client.submission_status(contest, submission_ids)
    }

    fn submission_source(
        &self,
        contest: &str,
        submission_id: &str,
    ) -> Result<Vec<u8>, SubmitGatewayError> {
        self.client.submission_source(contest, submission_id)
    }

    fn post_submission(&self, post: &SubmissionPost) -> Result<PostOutcome, SubmitGatewayError> {
        self.client.post_submission(post)
    }
}

fn urlencoded(pairs: &[(&str, &str)]) -> String {
    pairs
        .iter()
        .map(|(k, v)| {
            format!(
                "{k}={}",
                v.replace('%', "%25")
                    .replace('&', "%26")
                    .replace('=', "%3D")
            )
        })
        .collect::<Vec<_>>()
        .join("&")
}

// ---------------------------------------------------------------------------
// Flow helpers: time parsing and rules assembly.
// ---------------------------------------------------------------------------

/// Parses the `starts_at` text printed on the contest list
/// (`2026-12-06 21:00:00`, optionally with a weekday marker). `AtCoder`
/// prints JST; Japan has no DST so the offset is a fixed +09:00.
#[must_use]
pub fn parse_start_time(text: &str) -> Option<SystemTime> {
    let is_date_at = |i: usize| {
        let b = text.as_bytes();
        i + 10 <= b.len()
            && b[i..i + 4].iter().all(u8::is_ascii_digit)
            && b[i + 4] == b'-'
            && b[i + 5..i + 7].iter().all(u8::is_ascii_digit)
            && b[i + 7] == b'-'
            && b[i + 8..i + 10].iter().all(u8::is_ascii_digit)
    };
    let date_start = (0..text.len().saturating_sub(9)).find(|&i| is_date_at(i))?;
    let date = &text[date_start..date_start + 10];
    let mut dp = date.split('-');
    let (year, month, day) = (
        dp.next()?.parse::<i64>().ok()?,
        dp.next()?.parse::<u32>().ok()?,
        dp.next()?.parse::<u32>().ok()?,
    );
    // First `H:MM[:SS]`-shaped token after the date (weekday markers like
    // `(日)` may sit between them).
    let after = &text[date_start + 10..];
    let token: String = after
        .split(|c: char| !(c.is_ascii_digit() || c == ':'))
        .find(|part| {
            let mut it = part.split(':');
            matches!(
                (it.next(), it.next(), it.next(), it.next()),
                (Some(h), Some(m), None | Some(_), None)
                    if h.parse::<u32>().is_ok() && m.parse::<u32>().is_ok()
            )
        })?
        .to_owned();
    let mut tp = token.split(':');
    let (hour, minute, second) = (
        tp.next()?.parse::<u32>().ok()?,
        tp.next()?.parse::<u32>().ok()?,
        tp.next().map_or(Some(0), |v| v.parse::<u32>().ok())?,
    );
    if hour >= 24 || minute >= 60 || second >= 60 {
        return None;
    }
    // Days since epoch via civil-from-days algorithm (Howard Hinnant).
    let y_adj = if month <= 2 { year - 1 } else { year };
    let era = if y_adj >= 0 { y_adj } else { y_adj - 399 } / 400;
    let yoe = y_adj - era * 400;
    let mp = (i64::from(month) + 9) % 12;
    let doy = (153 * mp + 2) / 5 + i64::from(day) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    let secs = days * 86_400 + i64::from(hour) * 3600 + i64::from(minute) * 60 + i64::from(second);
    // JST = UTC+9.
    SystemTime::UNIX_EPOCH.checked_add(Duration::from_secs(u64::try_from(secs - 9 * 3600).ok()?))
}

/// Parses a printed duration like `120 minutes`, `2 hours`, `1 day`,
/// or the `HH:MM` form the contest list actually prints (`01:40`),
/// into minutes.
#[must_use]
pub fn parse_duration_minutes(text: &str) -> Option<u64> {
    let trimmed = text.trim();
    if trimmed.contains(':') && trimmed.chars().all(|c| c.is_ascii_digit() || c == ':') {
        let parts: Vec<u64> = trimmed
            .split(':')
            .map(str::parse::<u64>)
            .collect::<Result<_, _>>()
            .ok()?;
        let (hours, minutes, seconds) = match parts.as_slice() {
            [hours, minutes] => (*hours, *minutes, 0),
            [hours, minutes, seconds] => (*hours, *minutes, *seconds),
            _ => return None,
        };
        if minutes >= 60 || seconds >= 60 {
            return None;
        }
        // Round up so a period end never lands before the real end.
        return Some(hours * 60 + minutes + u64::from(seconds > 0));
    }
    let lower = text.to_lowercase();
    let factor = |unit: &str| {
        if unit.starts_with("day") {
            Some(1440u64)
        } else if unit.starts_with("hour") {
            Some(60)
        } else if unit.starts_with("min") {
            Some(1)
        } else {
            None
        }
    };
    let mut total = 0u64;
    let mut found = false;
    let mut pending: Option<u64> = None;
    for tok in lower.split(|c: char| !(c.is_ascii_alphanumeric())) {
        if tok.is_empty() {
            continue;
        }
        let digit_len = tok.chars().take_while(char::is_ascii_digit).count();
        let (num, unit) = tok.split_at(digit_len);
        if let Ok(n) = num.parse::<u64>() {
            if !unit.is_empty() {
                if let Some(f) = factor(unit) {
                    total = total.saturating_add(n.saturating_mul(f));
                    found = true;
                    continue;
                }
            }
            pending = Some(n);
            continue;
        }
        if let (Some(n), Some(f)) = (pending.take(), factor(tok)) {
            total = total.saturating_add(n.saturating_mul(f));
            found = true;
        }
    }
    found.then_some(total)
}

/// Builds the official [`ContestPeriod`] from a list-row summary when
/// both start text and duration parse.
#[must_use]
pub fn period_from_summary(summary: &ContestSummary) -> Option<ContestPeriod> {
    let starts_at = parse_start_time(summary.starts_at.as_deref()?)?;
    let minutes = parse_duration_minutes(summary.duration.as_deref()?)?;
    let ends_at = starts_at.checked_add(Duration::from_secs(minutes * 60))?;
    ContestPeriod::new(starts_at, ends_at).ok()
}

/// Derives the session [`ContestKind`] for a slug, refining `ahc` via
/// the rules page's long-term hint. Returns `None` for slugs outside
/// the known series — those sessions keep `RulesAvailability::Unknown`.
#[must_use]
pub fn kind_for_slug(slug: &str, rules: &RulesPageInfo) -> Option<ContestKind> {
    if slug.starts_with("ahc") {
        return Some(if rules.long_term {
            ContestKind::AhcLong
        } else {
            ContestKind::AhcShort
        });
    }
    ContestKind::for_slug(slug)
}

/// Resolves the division a session should record.
///
/// - Explicit request wins when the rules page offers it (or offers
///   nothing detectable — the request is trusted).
/// - No request: a single detected offering is selected; multiple
///   offerings are an explicit error (never guess, plan §13).
///
/// # Errors
///
/// Returns a message when the request conflicts with detected offerings
/// or a choice is required but absent.
pub fn resolve_division(
    rules: &RulesPageInfo,
    requested: Option<Division>,
) -> Result<Option<Division>, String> {
    let offered = |division: Division| {
        let label = match division {
            Division::WithAi => "With AI",
            Division::HumanOnly => "Human Only",
        };
        rules.divisions.iter().any(|d| d == label)
    };
    if let Some(division) = requested {
        return if rules.divisions.is_empty() || offered(division) {
            Ok(Some(division))
        } else {
            Err(format!(
                "contest does not offer the requested division {division:?}"
            ))
        };
    }
    let mut available = Vec::new();
    for division in [Division::WithAi, Division::HumanOnly] {
        if offered(division) {
            available.push(division);
        }
    }
    match available.as_slice() {
        [] => Ok(None),
        [only] => Ok(Some(*only)),
        _ => {
            Err("contest offers multiple divisions; pass --division with_ai|human_only".to_owned())
        }
    }
}

/// Assembles the versioned [`ContestRules`] a session records. Returns
/// `None` when the contest kind cannot be determined — callers then
/// leave rules `Unknown` rather than fabricating a classification.
#[must_use]
pub fn assemble_rules(
    slug: &str,
    rules_info: &RulesPageInfo,
    period: Option<ContestPeriod>,
    division: Option<Division>,
    now: SystemTime,
) -> Option<ContestRules> {
    let kind = kind_for_slug(slug, rules_info)?;
    Some(ContestRules {
        kind,
        division,
        period,
        version: RulesVersion {
            label: now.duration_since(UNIX_EPOCH).map_or_else(
                |_| "unknown".to_owned(),
                |d| {
                    // Date label (YYYY-MM-DD) derived from unix days.
                    let days = d.as_secs() / 86_400;
                    let (y, m, dd) = civil_from_days(i64::try_from(days).unwrap_or(i64::MAX));
                    format!("{y:04}-{m:02}-{dd:02}")
                },
            ),
            effective_at: now,
        },
        fetched_at: now,
    })
}

/// Inverse of the days-from-civil algorithm used by [`parse_start_time`].
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = u32::try_from(doy - (153 * mp + 2) / 5 + 1).unwrap_or(0);
    let month = u32::try_from(if mp < 10 { mp + 3 } else { mp - 9 }).unwrap_or(0);
    (if month <= 2 { year + 1 } else { year }, month, day)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_jst_start_time() {
        // 2026-12-06 21:00:00 JST = 2026-12-06 12:00:00 UTC.
        let t = parse_start_time("2026-12-06 21:00:00").expect("parse");
        let secs = t.duration_since(UNIX_EPOCH).expect("positive").as_secs();
        // 2026-12-06 12:00 UTC.
        assert_eq!(secs % 86_400, 12 * 3600);
        assert!(parse_start_time("not a date").is_none());
    }

    #[test]
    fn parses_weekday_prefixed_start_time() {
        assert!(parse_start_time("2026-12-06(日) 21:00").is_some());
    }

    #[test]
    fn parses_durations() {
        assert_eq!(parse_duration_minutes("120 minutes"), Some(120));
        assert_eq!(parse_duration_minutes("2 hours"), Some(120));
        assert_eq!(parse_duration_minutes("1 day 2 hours"), Some(1560));
        assert_eq!(parse_duration_minutes("unknown"), None);
    }

    #[test]
    fn period_from_summary_roundtrip() {
        let summary = ContestSummary {
            id: "abc351".to_owned(),
            name: "ABC 351".to_owned(),
            starts_at: Some("2026-12-06 21:00:00".to_owned()),
            duration: Some("120 minutes".to_owned()),
            rated_range: None,
        };
        let period = period_from_summary(&summary).expect("period");
        assert_eq!(
            period
                .ends_at
                .duration_since(period.starts_at)
                .expect("ends after start"),
            Duration::from_secs(120 * 60)
        );
    }

    #[test]
    fn ahc_kind_uses_long_term_hint() {
        let short = RulesPageInfo::default();
        assert_eq!(kind_for_slug("ahc001", &short), Some(ContestKind::AhcShort));
        let long = RulesPageInfo {
            divisions: vec![],
            long_term: true,
        };
        assert_eq!(kind_for_slug("ahc001", &long), Some(ContestKind::AhcLong));
        assert_eq!(kind_for_slug("abc351", &short), Some(ContestKind::Abc));
        assert_eq!(kind_for_slug("xyz", &short), None);
    }

    #[test]
    fn division_resolution_rules() {
        let both = RulesPageInfo {
            divisions: vec!["With AI".to_owned(), "Human Only".to_owned()],
            long_term: true,
        };
        // Multiple offerings without a request is an explicit error.
        assert!(resolve_division(&both, None).is_err());
        assert_eq!(
            resolve_division(&both, Some(Division::WithAi)),
            Ok(Some(Division::WithAi))
        );
        assert!(resolve_division(&both, Some(Division::HumanOnly)).is_ok());
        // Conflicting request is rejected.
        let only_ai = RulesPageInfo {
            divisions: vec!["With AI".to_owned()],
            long_term: false,
        };
        assert!(resolve_division(&only_ai, Some(Division::HumanOnly)).is_err());
        // No detected offerings: single-option auto-select does not fire.
        assert_eq!(resolve_division(&RulesPageInfo::default(), None), Ok(None));
    }

    // -- problem statement fetch + shared-cache fast path (#24) ---------

    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use ac_network::error::TransportError;
    use ac_network::transport::HttpResponse;

    /// Transport returning one canned statement page and counting hits.
    struct StatementTransport(Arc<AtomicUsize>);

    impl Transport for StatementTransport {
        fn send(&self, request: &HttpRequest) -> Result<HttpResponse, TransportError> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Ok(HttpResponse {
                status: 200,
                url: request.url.clone(),
                headers: vec![("content-type".to_owned(), "text/html".to_owned())],
                body: STATEMENT_HTML.as_bytes().to_vec(),
            })
        }
    }

    const STATEMENT_HTML: &str = r#"<html><body>
<span>Score: 100 points</span>
<span>Time Limit: 2 sec</span>
<span>Memory Limit: 1024 MB</span>
<div data-lang="ja"><h3>問題文</h3><p>整数を足せ。</p>
<h3>Sample Input</h3><pre>1 2
</pre><h3>Sample Output</h3><pre>3
</pre></div>
<div data-lang="en"><h3>Problem Statement</h3><p>Add two integers.</p></div>
</body></html>"#;

    #[test]
    fn problem_statement_serves_cache_without_transport() {
        let dir = tempfile::tempdir().expect("tmp");
        let mut store =
            ac_services::store::Store::open(&dir.path().join("state.db")).expect("store");
        store.migrate().expect("migrate");
        let hits = Arc::new(AtomicUsize::new(0));
        let client = Client::with_policy(
            StatementTransport(hits.clone()),
            ac_network::MemoryStore::new(),
            ac_network::RatePolicy {
                min_interval: Duration::ZERO,
                ..Default::default()
            },
        );
        let gateway = ClientGateway::new(client);
        let cache_dir = dir.path().join("cache");
        let cache = ac_network::SharedCache::new(&store, &cache_dir);

        let first = gateway
            .problem_statement("abc351", "abc351_a", Some(&cache))
            .expect("first fetch");
        assert!(!first.from_cache);
        assert_eq!(hits.load(std::sync::atomic::Ordering::SeqCst), 1);
        assert_eq!(first.statement.score, Some(100));
        assert_eq!(first.statement.statements.len(), 2);

        // Second call must be served from the shared cache: no transport.
        let second = gateway
            .problem_statement("abc351", "abc351_a", Some(&cache))
            .expect("cached fetch");
        assert!(second.from_cache);
        assert!(!second.stale);
        assert_eq!(hits.load(std::sync::atomic::Ordering::SeqCst), 1);
        // Provenance survives the cache round-trip: the cached payload
        // reports the original fetch's content hash (fetch timestamps
        // may differ by a millisecond between response and store).
        assert_eq!(first.content_hash, second.content_hash);
        assert!(second.fetched_at > 0);
    }

    // -- anonymous registration guard (#253) ------------------------------

    /// Transport that answers `/settings` with a login redirect (the
    /// anonymous liveness signal) and counts non-GET requests; any
    /// `POST /register` attempt is a test failure.
    struct AnonymousTransport {
        posts: Arc<AtomicUsize>,
    }

    impl Transport for AnonymousTransport {
        fn send(&self, request: &HttpRequest) -> Result<HttpResponse, TransportError> {
            if request.method == Method::Post {
                self.posts.fetch_add(1, Ordering::SeqCst);
            }
            if request.url.ends_with("/settings") {
                return Ok(HttpResponse {
                    status: 302,
                    url: request.url.clone(),
                    headers: vec![("location".to_owned(), "/login".to_owned())],
                    body: Vec::new(),
                });
            }
            Ok(HttpResponse {
                status: 200,
                url: request.url.clone(),
                headers: vec![("content-type".to_owned(), "text/html".to_owned())],
                body: STATEMENT_HTML.as_bytes().to_vec(),
            })
        }
    }

    #[test]
    fn register_fails_before_post_when_anonymous() {
        let posts = Arc::new(AtomicUsize::new(0));
        let client = Client::with_policy(
            AnonymousTransport {
                posts: posts.clone(),
            },
            ac_network::MemoryStore::new(),
            ac_network::RatePolicy {
                min_interval: Duration::ZERO,
                ..Default::default()
            },
        );
        let gateway = ClientGateway::new(client);
        let err = gateway
            .register("abc351")
            .expect_err("anonymous register must fail");
        assert!(
            matches!(err, GatewayError::Network(NetError::AuthRequired(_))),
            "unexpected error: {err}"
        );
        assert_eq!(posts.load(Ordering::SeqCst), 0);
    }
}
