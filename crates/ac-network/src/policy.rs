//! Fetch policy: per-data-kind TTLs, auth requirements, robots-aware
//! access modes, rate spacing, and retry/backoff (spike #9 §6,
//! architecture.md §2, plan §13).
//!
//! `robots.txt` disallows `/contests/*/standings/`,
//! `/contests/*/submissions/`, `/contests/*/clarifications/`,
//! `/submissions/`, `/servertime/`, and `/users/*/history/` for
//! `User-agent: *`. Those endpoints are marked
//! [`EndpointClass::OnDemandOnly`]: they may be fetched when a user
//! action needs them, but never bulk-collected or polled in the
//! background. Whether that boundary satisfies the site terms for our
//! use is a human decision tracked outside this module.

use std::time::Duration;

/// What kind of official data a fetch returns. Drives TTL, auth
/// requirement, and access-mode policy.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum DataKind {
    /// `GET /contests/` (and `?page=N`): contest list.
    ContestList,
    /// `GET /contests/{id}`: contest detail (duration, rated range,
    /// penalty).
    ContestDetail,
    /// `GET /contests/{id}/rules` or `/glossary`: rule text.
    ContestRules,
    /// `GET /contests/{id}/tasks`: task list.
    TaskList,
    /// `GET /contests/{id}/tasks/{task}`: statement, samples, score.
    ProblemStatement,
    /// `GET /contests/{id}/clarifications`: Clar list (robots-disallowed).
    Clarifications,
    /// `GET /contests/{id}/editorial`: editorial index.
    Editorial,
    /// `GET /contests/{id}/standings` (HTML) — login required.
    Standings,
    /// `GET /contests/{id}/standings/json` — login required.
    StandingsJson,
    /// `GET /contests/{id}/standings/virtual` or `/extended`.
    VirtualStandings,
    /// `GET /contests/{id}/submissions` (all users) — login required.
    Submissions,
    /// `GET /contests/{id}/submissions/me` — login required.
    MySubmissions,
    /// `GET /contests/{id}/submissions/me/status/json` — login required.
    SubmissionStatusJson,
    /// `GET /contests/{id}/submissions/{id}` — login required.
    SubmissionDetail,
    /// `GET /contests/{id}/submit` — login required; yields the CSRF
    /// token and language list consumed by issue #21.
    SubmitPage,
    /// `GET /users/{user}/history/json` — robots-disallowed.
    UserHistoryJson,
    /// `GET /users/{user}` profile page.
    UserProfile,
    /// Immutable binary assets under `img.atcoder.jp` (AHC tools, etc.).
    AssetDownload,
}

/// Access classification derived from `robots.txt` and the auth
/// boundary measured in spike #9.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EndpointClass {
    /// Public page, safe to cache and revalidate on a schedule.
    Public,
    /// Requires an authenticated session (302 → `/login` otherwise).
    Authenticated,
    /// `robots.txt`-disallowed: on-demand fetches only, never bulk or
    /// background polling.
    OnDemandOnly,
}

impl DataKind {
    /// Stable slug used in cache keys.
    #[must_use]
    pub fn slug(self) -> &'static str {
        match self {
            Self::ContestList => "contest-list",
            Self::ContestDetail => "contest-detail",
            Self::ContestRules => "contest-rules",
            Self::TaskList => "task-list",
            Self::ProblemStatement => "problem-statement",
            Self::Clarifications => "clarifications",
            Self::Editorial => "editorial",
            Self::Standings => "standings",
            Self::StandingsJson => "standings-json",
            Self::VirtualStandings => "virtual-standings",
            Self::Submissions => "submissions",
            Self::MySubmissions => "my-submissions",
            Self::SubmissionStatusJson => "submission-status-json",
            Self::SubmissionDetail => "submission-detail",
            Self::SubmitPage => "submit-page",
            Self::UserHistoryJson => "user-history-json",
            Self::UserProfile => "user-profile",
            Self::AssetDownload => "asset-download",
        }
    }

    /// Default TTL from spike #9 §6. `None` means "no expiry"
    /// (immutable assets). These are starting points, not guarantees;
    /// callers holding contest-state knowledge (e.g. ended vs ongoing)
    /// may substitute longer TTLs.
    #[must_use]
    pub fn ttl(self) -> Option<Duration> {
        const MINUTE: u64 = 60;
        const HOUR: u64 = 60 * MINUTE;
        const DAY: u64 = 24 * HOUR;
        match self {
            // Hourly-cadence pages: contest list (upcoming detection needs
            // ~1h; callers tighten to 5min near start), editorial
            // (empty→published transition detection), user profile.
            Self::ContestList | Self::Editorial | Self::UserProfile => {
                Some(Duration::from_secs(HOUR))
            }
            // Detail/rules: 10min while a contest may be live;
            // clarifications: 5–10min during contest.
            Self::ContestDetail | Self::ContestRules | Self::Clarifications => {
                Some(Duration::from_secs(10 * MINUTE))
            }
            // Task lists are fixed once problems open (a day covers the
            // announcement window); submission detail and user history
            // are effectively immutable per fetch.
            Self::TaskList | Self::SubmissionDetail | Self::UserHistoryJson => {
                Some(Duration::from_secs(DAY))
            }
            // Statements: versioned fetch + periodic hash comparison;
            // 15min matches the spike's 15–30min correction window.
            Self::ProblemStatement => Some(Duration::from_secs(15 * MINUTE)),
            // Standings: near-realtime during contest; adaptive polling
            // is the caller's job, 60s is the conservative floor.
            Self::Standings | Self::StandingsJson | Self::VirtualStandings => {
                Some(Duration::from_secs(MINUTE))
            }
            // Own submissions: short window after submit, then settle.
            Self::Submissions | Self::MySubmissions => Some(Duration::from_secs(30)),
            // Status JSON is polled at the server's `Interval`; keep the
            // cache window smaller than any sane interval.
            Self::SubmissionStatusJson => Some(Duration::from_secs(2)),
            // Submit page: CSRF token + language list; short-lived.
            Self::SubmitPage => Some(Duration::from_secs(MINUTE)),
            // AHC tools/sample zips are content-addressed and immutable.
            Self::AssetDownload => None,
        }
    }

    /// Whether the endpoint requires an authenticated session.
    #[must_use]
    pub fn requires_auth(self) -> bool {
        matches!(
            self,
            Self::Standings
                | Self::StandingsJson
                | Self::VirtualStandings
                | Self::Submissions
                | Self::MySubmissions
                | Self::SubmissionStatusJson
                | Self::SubmissionDetail
                | Self::SubmitPage
        )
    }

    /// Whether `robots.txt` disallows automated access; such kinds are
    /// [`EndpointClass::OnDemandOnly`].
    #[must_use]
    pub fn robots_disallowed(self) -> bool {
        matches!(
            self,
            Self::Standings
                | Self::StandingsJson
                | Self::VirtualStandings
                | Self::Submissions
                | Self::MySubmissions
                | Self::SubmissionStatusJson
                | Self::SubmissionDetail
                | Self::Clarifications
                | Self::UserHistoryJson
        )
    }

    /// Access class combining auth and robots policy.
    #[must_use]
    pub fn endpoint_class(self) -> EndpointClass {
        if self.robots_disallowed() {
            EndpointClass::OnDemandOnly
        } else if self.requires_auth() {
            EndpointClass::Authenticated
        } else {
            EndpointClass::Public
        }
    }

    /// Cache key for `url`: `<slug>:<url>`. The URL is part of the key so
    /// distinct queries (filters, pages) never collide.
    #[must_use]
    pub fn cache_key(self, url: &str) -> String {
        format!("{}:{}", self.slug(), url)
    }
}

/// Self-imposed spacing between requests to `atcoder.jp`.
///
/// No official rate limit is published (spike #9 §4); a conservative
/// fixed interval plus exponential backoff is the safe default.
#[derive(Clone, Copy, Debug)]
pub struct RatePolicy {
    /// Minimum interval between request starts.
    pub min_interval: Duration,
    /// Total attempts per fetch including the first try.
    pub max_attempts: u32,
    /// Backoff schedule for retryable failures.
    pub backoff: BackoffPolicy,
}

impl Default for RatePolicy {
    fn default() -> Self {
        Self {
            min_interval: Duration::from_secs(3),
            max_attempts: 4,
            backoff: BackoffPolicy::default(),
        }
    }
}

/// Exponential backoff schedule: `base * 2^(attempt-1)` capped at `max`.
#[derive(Clone, Copy, Debug)]
pub struct BackoffPolicy {
    /// Delay before the first retry.
    pub base: Duration,
    /// Cap on any single delay.
    pub max: Duration,
}

impl Default for BackoffPolicy {
    fn default() -> Self {
        Self {
            base: Duration::from_secs(1),
            max: Duration::from_secs(300),
        }
    }
}

impl BackoffPolicy {
    /// Delay before retry number `retry` (1-based: first retry = 1).
    #[must_use]
    pub fn delay(&self, retry: u32) -> Duration {
        let shift = retry.saturating_sub(1).min(16);
        let multiplier = 1u64.checked_shl(shift).unwrap_or(u64::MAX);
        let base_ms = u64::try_from(self.base.as_millis()).unwrap_or(u64::MAX);
        let max_ms = u64::try_from(self.max.as_millis()).unwrap_or(u64::MAX);
        Duration::from_millis(base_ms.saturating_mul(multiplier).min(max_ms))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backoff_doubles_and_caps() {
        let policy = BackoffPolicy::default();
        assert_eq!(policy.delay(1), Duration::from_secs(1));
        assert_eq!(policy.delay(2), Duration::from_secs(2));
        assert_eq!(policy.delay(3), Duration::from_secs(4));
        assert_eq!(policy.delay(10), Duration::from_secs(300));
    }

    #[test]
    fn robots_disallowed_kinds_are_on_demand() {
        for kind in [
            DataKind::Standings,
            DataKind::StandingsJson,
            DataKind::VirtualStandings,
            DataKind::Submissions,
            DataKind::MySubmissions,
            DataKind::SubmissionStatusJson,
            DataKind::SubmissionDetail,
            DataKind::Clarifications,
            DataKind::UserHistoryJson,
        ] {
            assert_eq!(
                kind.endpoint_class(),
                EndpointClass::OnDemandOnly,
                "{kind:?}"
            );
        }
        assert_eq!(
            DataKind::SubmitPage.endpoint_class(),
            EndpointClass::Authenticated
        );
        assert_eq!(
            DataKind::ContestList.endpoint_class(),
            EndpointClass::Public
        );
    }

    #[test]
    fn ttl_is_positive_or_none() {
        for kind in [
            DataKind::ContestList,
            DataKind::ContestDetail,
            DataKind::ContestRules,
            DataKind::TaskList,
            DataKind::ProblemStatement,
            DataKind::Clarifications,
            DataKind::Editorial,
            DataKind::Standings,
            DataKind::StandingsJson,
            DataKind::VirtualStandings,
            DataKind::Submissions,
            DataKind::MySubmissions,
            DataKind::SubmissionStatusJson,
            DataKind::SubmissionDetail,
            DataKind::SubmitPage,
            DataKind::UserHistoryJson,
            DataKind::UserProfile,
            DataKind::AssetDownload,
        ] {
            assert!(
                kind.ttl().is_none_or(|ttl| ttl > Duration::ZERO),
                "{kind:?}"
            );
        }
    }
}
