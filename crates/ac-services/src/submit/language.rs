//! Language resolution against the live submit form.
//!
//! `AtCoder` exposes `data.LanguageId` options per contest/problem and the
//! list can change without notice, so the pipeline resolves the caller's
//! language pattern at submit time and stores both the official id and the
//! display name on the intent. Resolution never guesses: zero matches and
//! multiple matches are both errors.

use crate::submit::gateway::SubmitForm;

/// Official language identity resolved from [`SubmitForm`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResolvedLanguage {
    /// Value submitted as `data.LanguageId`.
    pub id: String,
    /// Official display name recorded for provenance and reconciliation.
    pub name: String,
}

/// Why a language query could not be resolved safely.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum LanguageError {
    /// The submit form exposed no language options.
    #[error("submit form exposes no language options")]
    EmptyOptions,
    /// No option matched the requested pattern.
    #[error("no language option matches {query:?}")]
    NotFound {
        /// Requested language pattern.
        query: String,
    },
    /// More than one option matched; the caller must disambiguate.
    #[error("language query {query:?} is ambiguous: {candidates:?}")]
    Ambiguous {
        /// Requested language pattern.
        query: String,
        /// Candidate display names.
        candidates: Vec<String>,
    },
}

/// Resolves `query` against `form.languages`.
///
/// Matching is case-insensitive and prefers an exact normalized name match
/// over a prefix/substring match so `rust` selects `Rust (…)` without
/// accidentally accepting unrelated languages. Any residual ambiguity is an
/// error rather than a guess.
///
/// # Errors
///
/// Returns [`LanguageError`] when the option list is empty, nothing
/// matches, or multiple options remain tied.
pub fn resolve_language(form: &SubmitForm, query: &str) -> Result<ResolvedLanguage, LanguageError> {
    if form.languages.is_empty() {
        return Err(LanguageError::EmptyOptions);
    }
    let query_norm = normalize(query);
    if query_norm.is_empty() {
        return Err(LanguageError::NotFound {
            query: query.to_owned(),
        });
    }

    let mut exact = Vec::new();
    let mut partial = Vec::new();
    for option in &form.languages {
        let name_norm = normalize(&option.name);
        if name_norm == query_norm {
            exact.push(option);
        } else if name_norm.contains(&query_norm) || query_norm.contains(&name_norm) {
            partial.push(option);
        }
    }

    let chosen = if exact.len() == 1 {
        exact[0]
    } else if !exact.is_empty() {
        return Err(LanguageError::Ambiguous {
            query: query.to_owned(),
            candidates: exact.iter().map(|o| o.name.clone()).collect(),
        });
    } else if partial.len() == 1 {
        partial[0]
    } else if partial.is_empty() {
        return Err(LanguageError::NotFound {
            query: query.to_owned(),
        });
    } else {
        return Err(LanguageError::Ambiguous {
            query: query.to_owned(),
            candidates: partial.iter().map(|o| o.name.clone()).collect(),
        });
    };

    Ok(ResolvedLanguage {
        id: chosen.id.clone(),
        name: chosen.name.clone(),
    })
}

/// Finds a previously resolved language id in a fresh form.
///
/// Used at send time so a stored intent cannot silently post a different
/// `data.LanguageId` after the official option list changed.
///
/// # Errors
///
/// Returns [`LanguageError::NotFound`] when the id is absent, or
/// [`LanguageError::Ambiguous`] when duplicate ids map to different names.
pub fn language_by_id(
    form: &SubmitForm,
    language_id: &str,
    expected_name: Option<&str>,
) -> Result<ResolvedLanguage, LanguageError> {
    let matches = form
        .languages
        .iter()
        .filter(|option| option.id == language_id)
        .collect::<Vec<_>>();
    match matches.as_slice() {
        [] => Err(LanguageError::NotFound {
            query: language_id.to_owned(),
        }),
        [only] => {
            if let Some(expected) = expected_name {
                if !only.name.trim().eq_ignore_ascii_case(expected.trim()) {
                    return Err(LanguageError::Ambiguous {
                        query: language_id.to_owned(),
                        candidates: vec![only.name.clone()],
                    });
                }
            }
            Ok(ResolvedLanguage {
                id: only.id.clone(),
                name: only.name.clone(),
            })
        }
        many => Err(LanguageError::Ambiguous {
            query: language_id.to_owned(),
            candidates: many.iter().map(|o| o.name.clone()).collect(),
        }),
    }
}

fn normalize(value: &str) -> String {
    value
        .split('(')
        .next()
        .unwrap_or(value)
        .trim()
        .to_lowercase()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::submit::gateway::{LanguageOption, SubmitForm};

    fn form() -> SubmitForm {
        SubmitForm {
            csrf_token: "csrf".to_owned(),
            tasks: vec!["abc351_a".to_owned()],
            languages: vec![
                LanguageOption {
                    id: "1".to_owned(),
                    name: "C++20 (gcc 13.2)".to_owned(),
                },
                LanguageOption {
                    id: "2".to_owned(),
                    name: "Rust (1.70.0)".to_owned(),
                },
                LanguageOption {
                    id: "3".to_owned(),
                    name: "Python (PyPy 3.10)".to_owned(),
                },
            ],
            turnstile_sitekey: None,
        }
    }

    #[test]
    fn resolves_unique_language_by_name_pattern() {
        let resolved = resolve_language(&form(), "rust").expect("rust resolves");
        assert_eq!(resolved.id, "2");
        assert_eq!(resolved.name, "Rust (1.70.0)");
    }

    #[test]
    fn ambiguous_query_is_an_error_not_a_guess() {
        let mut form = form();
        form.languages.push(LanguageOption {
            id: "4".to_owned(),
            name: "Rust (1.75.0)".to_owned(),
        });
        let err = resolve_language(&form, "rust").expect_err("ambiguous");
        assert!(matches!(err, LanguageError::Ambiguous { .. }));
    }

    #[test]
    fn missing_language_is_an_error() {
        let err = resolve_language(&form(), "fortran").expect_err("missing");
        assert!(matches!(err, LanguageError::NotFound { .. }));
    }

    #[test]
    fn language_by_id_rejects_changed_name() {
        let resolved = language_by_id(&form(), "2", Some("Rust (1.70.0)")).expect("id");
        assert_eq!(resolved.name, "Rust (1.70.0)");
        let err = language_by_id(&form(), "2", Some("Rust (1.75.0)")).expect_err("name changed");
        assert!(matches!(err, LanguageError::Ambiguous { .. }));
    }
}
