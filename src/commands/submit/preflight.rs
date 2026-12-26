//! Verifies what a CLI or TUI submit would send before the POST path.

use std::fmt;
use std::fs;

use crate::activity::results::{TestStatus, submission_test_status};
use crate::error::{AppError, Result, io};
use crate::http::Client;
use crate::parse::submit::{LanguageOption, SubmitForm};
use crate::state::WorkspaceRoot;
use crate::workspace::scope::select_problem;
use crate::workspace::{ProblemRef, Scope, read_problem};

use super::{manual_recovery, not_sent};

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct SubmitPlan {
    pub problem: ProblemRef,
    pub language: LanguageOption,
    pub requested_language: String,
    pub test: TestStatus,
    pub warn_on_test: bool,
    source: String,
}

impl fmt::Debug for SubmitPlan {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SubmitPlan")
            .field("problem", &self.problem.key())
            .field("language", &self.language)
            .finish_non_exhaustive()
    }
}

pub(crate) const TOOLCHAIN_STATUS: &str = "Local compiler parity with AtCoder is unverified";

impl SubmitPlan {
    pub(super) fn description(&self) -> String {
        format!(
            "submit target: {} · {} · {} (ID {}). {TOOLCHAIN_STATUS}",
            self.problem.key(),
            self.problem.source_path().display(),
            self.language.name,
            self.language.id,
        )
    }

    pub(super) fn check_source(&self, problem: &ProblemRef, source: &str) -> Result<()> {
        if self.problem != *problem || self.source != source {
            return Err(not_sent(AppError::usage(
                "target or source changed; reopen submit and review it again",
            )));
        }
        Ok(())
    }

    pub(super) fn verify_source(&self) -> Result<()> {
        let source = read_source(&self.problem)?;
        self.check_source(&self.problem, &source)
    }

    pub(super) fn check_language(&self, actual: &LanguageOption) -> Result<()> {
        if self.language != *actual {
            return Err(not_sent(AppError::usage(format!(
                "official Rust option changed from {} (ID {}) to {} (ID {}); reopen submit to review it",
                self.language.name, self.language.id, actual.name, actual.id
            ))));
        }
        Ok(())
    }

    pub(super) fn fields(&self, csrf: String) -> [(String, String); 4] {
        [
            ("csrf_token".to_owned(), csrf),
            (
                "data.TaskScreenName".to_owned(),
                self.problem.task().to_owned(),
            ),
            ("data.LanguageId".to_owned(), self.language.id.clone()),
            ("sourceCode".to_owned(), self.source.clone()),
        ]
    }

    pub(super) fn source_len(&self) -> usize {
        self.source.len()
    }

    pub(super) fn current_test_status(&self, root: &WorkspaceRoot) -> TestStatus {
        submission_test_status(root, &self.problem, &self.source)
    }
}

pub(super) fn read_source(problem: &ProblemRef) -> Result<String> {
    problem.verify_files().map_err(not_sent)?;
    crate::commands::doctor::check_rust_override(&problem.package).map_err(not_sent)?;
    if read_problem(&problem.cases_dir()).map_err(not_sent)? != *problem {
        return Err(not_sent(AppError::usage(
            "local problem metadata changed; select the problem again",
        )));
    }
    let path = problem.source_path();
    fs::read_to_string(&path).map_err(|err| not_sent(io(&path, err)))
}

pub(super) fn fetch_form(client: &Client, problem: &ProblemRef) -> Result<SubmitForm> {
    client
        .ensure_authenticated()
        .map_err(|err| manual_recovery(problem, err, None))?;
    crate::atcoder::submit_form(client, problem.contest(), problem.task())
        .map_err(|err| manual_recovery(problem, err, None))
}

pub(super) fn plan_for_form(
    root: &WorkspaceRoot,
    problem: ProblemRef,
    source: String,
    requested_language: &str,
    form: &SubmitForm,
    warn_on_test: bool,
) -> Result<SubmitPlan> {
    crate::atcoder::verify_form_target(form, problem.contest(), problem.task())
        .map_err(not_sent)?;
    let language = crate::atcoder::resolve_language(form, requested_language)
        .map_err(not_sent)?
        .clone();
    let test = submission_test_status(root, &problem, &source);
    Ok(SubmitPlan {
        problem,
        source,
        language,
        requested_language: requested_language.to_owned(),
        test,
        warn_on_test,
    })
}

pub(crate) fn prepare_confirmation(
    root: &WorkspaceRoot,
    scope: &Scope,
    target: &ProblemRef,
    requested_language: &str,
) -> Result<SubmitPlan> {
    crate::atcoder::validate_rust_request(requested_language).map_err(not_sent)?;
    let problem = select_problem(scope, Some(&target.key())).map_err(not_sent)?;
    if &problem != target {
        return Err(not_sent(AppError::usage(
            "selected problem changed; select it again",
        )));
    }
    let source = read_source(&problem)?;
    let client = Client::new(root.clone());
    let form = fetch_form(&client, &problem)?;
    let config = crate::config::load_config(root);
    let plan = plan_for_form(
        root,
        problem,
        source,
        requested_language,
        &form,
        config.submit_require_pass,
    )?;
    super::require_direct_form(&plan.problem, &form, Some(&plan.language))?;
    plan.verify_source()?;
    Ok(plan)
}

#[cfg(test)]
pub(crate) fn plan_for_fixture(problem: ProblemRef, test: TestStatus) -> SubmitPlan {
    SubmitPlan {
        problem,
        language: LanguageOption {
            name: "Rust (1.89.0)".to_owned(),
            id: "6900".to_owned(),
        },
        requested_language: "rust".to_owned(),
        test,
        warn_on_test: true,
        source: "fn main() {}".to_owned(),
    }
}
