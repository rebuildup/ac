//! Rule policy: contest kind, division, period, and the versioned rules
//! document a session operates under (C-02, plan §13).
//!
//! Rules are owned by `AtCoder`; this module records *which* versioned
//! revision applies and whether it has been fetched at all. "Unknown" is
//! an explicit state — consumers must surface the uncertainty instead of
//! treating missing rules as permissive (plan §13: 不明な条件では利用者に
//! 不確実性を示す). Fetching itself is owned by issue #19.

use std::time::SystemTime;

use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Contest classification used to select the applicable rule set.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ContestKind {
    /// `ABC` — `AtCoder` Beginner Contest.
    Abc,
    /// `ARC` — `AtCoder` Regular Contest.
    Arc,
    /// `AGC` — `AtCoder` Grand Contest.
    Agc,
    /// Short-term heuristic contest (`AHC`).
    AhcShort,
    /// Long-term heuristic contest (multi-day `AHC`-style).
    AhcLong,
}

impl ContestKind {
    /// Best-effort kind from a contest slug prefix.
    ///
    /// `ahc` slugs do not distinguish short- from long-term contests and
    /// return `None`; the fetched rules document is authoritative. Slugs
    /// with other prefixes (practice sessions, future series) also return
    /// `None`.
    #[must_use]
    pub fn for_slug(slug: &str) -> Option<Self> {
        match slug.get(..3)? {
            "abc" => Some(Self::Abc),
            "arc" => Some(Self::Arc),
            "agc" => Some(Self::Agc),
            _ => None,
        }
    }
}

/// Participation division within a contest.
///
/// Long-term heuristic contests require an explicit division choice
/// (`With AI` / `Human Only`, plan §13); algorithm contests leave this
/// `None`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Division {
    /// `With AI` division: generative-AI assistance is permitted.
    WithAi,
    /// `Human Only` division: no generative-AI assistance.
    HumanOnly,
}

/// Official contest window.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContestPeriod {
    /// When the contest becomes accessible.
    pub starts_at: SystemTime,
    /// When the contest ends.
    pub ends_at: SystemTime,
}

/// Error returned when a [`ContestPeriod`] is constructed backwards.
#[derive(Clone, Copy, Debug, Error, PartialEq, Eq)]
#[error("contest period ends before it starts")]
pub struct InvalidPeriod;

impl ContestPeriod {
    /// Creates a period, requiring `starts_at < ends_at`.
    ///
    /// # Errors
    ///
    /// Returns [`InvalidPeriod`] when `ends_at <= starts_at`.
    pub fn new(starts_at: SystemTime, ends_at: SystemTime) -> Result<Self, InvalidPeriod> {
        if ends_at <= starts_at {
            return Err(InvalidPeriod);
        }
        Ok(Self { starts_at, ends_at })
    }
}

/// Version identity of an official rules revision.
///
/// `label` is the human-facing revision marker as published (e.g. a date
/// like `2026-10-14`); `effective_at` is when the revision took effect.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RulesVersion {
    /// Published revision label.
    pub label: String,
    /// When this revision became effective.
    pub effective_at: SystemTime,
}

/// Fetched, versioned contest rules metadata.
///
/// This is the pointer to the official rules, not the rules text itself:
/// fetching and parsing rule bodies is owned by the network layer (#19).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ContestRules {
    /// Contest classification the rules belong to.
    pub kind: ContestKind,
    /// Selected division, when the contest has divisions.
    pub division: Option<Division>,
    /// Official contest window, when published.
    pub period: Option<ContestPeriod>,
    /// Version of the rules document.
    pub version: RulesVersion,
    /// When this document was fetched from the official source.
    pub fetched_at: SystemTime,
}

/// Why rules are not currently usable.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RulesUnknownReason {
    /// No fetch has been attempted yet.
    NotFetched,
    /// The last fetch attempt failed (network, parse, auth).
    FetchFailed,
    /// The contest has not published applicable rules.
    NotPublished,
}

/// Availability of the versioned rules a session operates under.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RulesAvailability {
    /// Rules fetched and pinned to a [`ContestRules`] revision.
    Available(ContestRules),
    /// Rules are not usable; the reason is explicit so callers can decide
    /// between retrying, warning, or falling back to conservative behavior.
    Unknown(RulesUnknownReason),
}

/// Position of `now` relative to the official contest period.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ContestTiming {
    /// Rules or period are not known well enough to place `now`.
    Unknown,
    /// Before the contest starts; `starts_at` is the scheduled opening.
    Upcoming { starts_at: SystemTime },
    /// Inside the contest window; `ends_at` is the scheduled close.
    Running { ends_at: SystemTime },
    /// Past the contest window; `ends_at` is the scheduled close.
    Ended { ends_at: SystemTime },
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn contest_kind_maps_unambiguous_slug_prefixes() {
        assert_eq!(ContestKind::for_slug("abc351"), Some(ContestKind::Abc));
        assert_eq!(ContestKind::for_slug("arc187"), Some(ContestKind::Arc));
        assert_eq!(ContestKind::for_slug("agc045"), Some(ContestKind::Agc));
        // AHC short/long cannot be told apart from the slug alone.
        assert_eq!(ContestKind::for_slug("ahc001"), None);
        assert_eq!(ContestKind::for_slug("practice"), None);
        assert_eq!(ContestKind::for_slug("ab"), None);
    }

    #[test]
    fn contest_period_rejects_empty_window() {
        let start = SystemTime::UNIX_EPOCH + Duration::from_secs(100);
        let end = start + Duration::from_secs(10);
        assert!(ContestPeriod::new(start, end).is_ok());
        assert_eq!(
            ContestPeriod::new(end, start),
            Err(InvalidPeriod),
            "ends_at must be after starts_at"
        );
        assert_eq!(ContestPeriod::new(start, start), Err(InvalidPeriod));
    }

    #[test]
    fn rules_availability_serializes_unknown_explicitly() {
        let unknown = RulesAvailability::Unknown(RulesUnknownReason::NotFetched);
        let json = serde_json::to_string(&unknown).expect("serialize");
        assert!(json.contains("not_fetched"));
        let back: RulesAvailability = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(back, unknown);
    }
}
