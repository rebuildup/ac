//! `SubmissionGateway` adapter over the shared `Client` (Issue #21).
//!
//! This module owns the `AtCoder`-specific submit contract from spike #8:
//! the form POST to `/contests/{contest}/submit`, `submissions/me`
//! history polling, `status/json` status polling, and submission-detail
//! source extraction for reconciliation. It performs no automatic resend;
//! ambiguous POST outcomes are returned as
//! [`PostOutcome::Unknown`] for the service-layer state machine.

use std::fmt::Write as _;

use ac_services::ProblemRef;
use ac_services::submit::{
    GatewayError, LanguageOption, OfficialSubmissionRow, PostOutcome, StatusEntry,
    SubmissionGateway, SubmissionPost, SubmissionStatusSnapshot, SubmitForm,
};
use scraper::{ElementRef, Html, Selector};

use crate::credentials::CredentialStore;
use crate::error::{Error, TransportError};
use crate::parsers::submission::{parse_my_submissions, parse_submission_status};
use crate::policy::DataKind;
use crate::session::{ATCODER_BASE, Client};
use crate::transport::{HttpRequest, Transport};

impl<T: Transport, C: CredentialStore> SubmissionGateway for Client<T, C> {
    fn submit_form(&self, problem: &ProblemRef) -> Result<SubmitForm, GatewayError> {
        let problem_url = format!(
            "{ATCODER_BASE}/contests/{}/tasks/{}",
            problem.contest(),
            problem.task()
        );
        if let Ok(form) = self
            .fetch(DataKind::SubmitPage, &problem_url, None)
            .map_err(gw_error)
            .and_then(|outcome| parse_submit_form(&String::from_utf8_lossy(&outcome.body)))
        {
            if form_usable_for(&form, problem.task()) {
                return Ok(form);
            }
        }
        let submit_url = format!("{ATCODER_BASE}/contests/{}/submit", problem.contest());
        let outcome = self
            .fetch(DataKind::SubmitPage, &submit_url, None)
            .map_err(gw_error)?;
        let form = parse_submit_form(&String::from_utf8_lossy(&outcome.body))?;
        if !form_usable_for(&form, problem.task()) {
            return Err(GatewayError::Parse(
                "submit form does not expose the requested problem".to_owned(),
            ));
        }
        Ok(form)
    }

    fn my_submissions(
        &self,
        contest: &str,
        page: u32,
    ) -> Result<Vec<OfficialSubmissionRow>, GatewayError> {
        let url = format!("{ATCODER_BASE}/contests/{contest}/submissions/me?page={page}");
        let outcome = self
            .fetch(DataKind::MySubmissions, &url, None)
            .map_err(gw_error)?;
        let rows = parse_my_submissions(&String::from_utf8_lossy(&outcome.body))
            .map_err(|err| GatewayError::Parse(err.to_string()))?;
        Ok(rows
            .into_iter()
            .map(|row| OfficialSubmissionRow {
                submission_id: row.submission_id.unwrap_or_default(),
                submitted_at: row.submitted_at,
                task: row.task,
                language: row.language,
                code_size: row.code_size,
                status: row.status,
            })
            .collect())
    }

    fn submission_status(
        &self,
        contest: &str,
        submission_ids: &[String],
    ) -> Result<SubmissionStatusSnapshot, GatewayError> {
        let mut url =
            format!("{ATCODER_BASE}/contests/{contest}/submissions/me/status/json?reload=true");
        for id in submission_ids {
            let _ = write!(url, "&sids[]={id}");
        }
        let outcome = self
            .fetch(DataKind::SubmissionStatusJson, &url, None)
            .map_err(gw_error)?;
        let parsed = parse_submission_status(&String::from_utf8_lossy(&outcome.body))
            .map_err(|err| GatewayError::Parse(err.to_string()))?;
        Ok(SubmissionStatusSnapshot {
            interval_ms: parsed.interval_ms,
            entries: parsed
                .results
                .into_iter()
                .map(|(submission_id, entry)| StatusEntry {
                    submission_id,
                    html: entry.html,
                    score: entry.score.and_then(|score| score.parse::<f64>().ok()),
                })
                .collect(),
        })
    }

    fn submission_source(
        &self,
        contest: &str,
        submission_id: &str,
    ) -> Result<Vec<u8>, GatewayError> {
        let url = format!("{ATCODER_BASE}/contests/{contest}/submissions/{submission_id}");
        let outcome = self
            .fetch(DataKind::SubmissionDetail, &url, None)
            .map_err(gw_error)?;
        parse_submission_source(&String::from_utf8_lossy(&outcome.body))
    }

    fn post_submission(&self, post: &SubmissionPost) -> Result<PostOutcome, GatewayError> {
        if let Err(err) = self.ensure_authenticated() {
            return Ok(PostOutcome::Rejected {
                reason: format!("authentication required: {err}"),
            });
        }
        let url = format!(
            "{ATCODER_BASE}/contests/{}/submit",
            post.problem_ref.contest()
        );
        let body = encode_submit_form(post);
        let request = HttpRequest::post_form(url, body);
        match self.send(&request) {
            Ok(response) => Ok(classify_post_response(&response)),
            Err(Error::AuthRequired(_)) => Ok(PostOutcome::Rejected {
                reason: "authentication required".to_owned(),
            }),
            Err(Error::Transport(TransportError::Connect(reason))) => {
                Ok(PostOutcome::NotSent { reason })
            }
            Err(Error::Transport(err)) => Ok(PostOutcome::Unknown {
                reason: err.to_string(),
            }),
            Err(err) => Ok(PostOutcome::NotSent {
                reason: err.to_string(),
            }),
        }
    }
}

fn gw_error(err: Error) -> GatewayError {
    match err {
        Error::AuthRequired(auth) => GatewayError::AuthRequired(auth.as_str().to_owned()),
        Error::Parse { what, detail } => GatewayError::Parse(format!("{what}: {detail}")),
        Error::HttpStatus { status, .. } => GatewayError::Unavailable(format!("http {status}")),
        Error::Transport(err) => GatewayError::Unavailable(err.to_string()),
        Error::RetriesExhausted { reason, .. } => GatewayError::Unavailable(reason),
        Error::Store(err) => GatewayError::Unavailable(err.to_string()),
        Error::Io(err) => GatewayError::Unavailable(err.to_string()),
        Error::Credentials(err) | Error::Coalesced(err) => GatewayError::Unavailable(err),
    }
}

fn form_usable_for(form: &SubmitForm, problem: &str) -> bool {
    !form.csrf_token.is_empty()
        && !form.languages.is_empty()
        && (form.tasks.is_empty() || form.tasks.iter().any(|task| task == problem))
}

fn parse_submit_form(html: &str) -> Result<SubmitForm, GatewayError> {
    let document = Html::parse_document(html);
    let form_selector = Selector::parse("form").map_err(|err| sel_err(err))?;
    let csrf_selector =
        Selector::parse("input[name=\"csrf_token\"]").map_err(|err| sel_err(err))?;
    let lang_selector =
        Selector::parse("select[name=\"data.LanguageId\"]").map_err(|err| sel_err(err))?;
    let option_selector = Selector::parse("option").map_err(|err| sel_err(err))?;
    let task_select_selector =
        Selector::parse("select[name=\"data.TaskScreenName\"]").map_err(|err| sel_err(err))?;
    let task_input_selector =
        Selector::parse("input[name=\"data.TaskScreenName\"]").map_err(|err| sel_err(err))?;

    for form in document.select(&form_selector) {
        let csrf = form
            .select(&csrf_selector)
            .find_map(|input| input.value().attr("value"))
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_owned);
        let Some(csrf_token) = csrf else {
            continue;
        };
        let languages = form
            .select(&lang_selector)
            .flat_map(|select| select.select(&option_selector))
            .filter_map(|option| {
                let id = option.value().attr("value")?.trim().to_owned();
                if id.is_empty() {
                    return None;
                }
                let name = option.text().collect::<String>().trim().to_owned();
                (!name.is_empty()).then_some(LanguageOption { id, name })
            })
            .collect::<Vec<_>>();
        let mut tasks = form
            .select(&task_select_selector)
            .flat_map(|select| select.select(&option_selector))
            .filter_map(|option| {
                option
                    .value()
                    .attr("value")
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                    .map(str::to_owned)
            })
            .collect::<Vec<_>>();
        tasks.extend(
            form.select(&task_input_selector)
                .filter_map(|input| input.value().attr("value"))
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(str::to_owned),
        );
        tasks.sort();
        tasks.dedup();
        if languages.is_empty() && tasks.is_empty() {
            continue;
        }
        return Ok(SubmitForm {
            csrf_token,
            languages,
            tasks,
            turnstile_sitekey: turnstile_sitekey(&document),
        });
    }
    Err(GatewayError::Parse(
        "no submit form with csrf_token found".to_owned(),
    ))
}

/// Cloudflare Turnstile sitekey advertised by the page's challenge
/// widget (`data-sitekey` on `.cf-challenge`/`.cf-turnstile`), when the
/// official site gates the submit POST behind a browser check (issue
/// #494). The widget markup lives outside the form element, so this
/// scans the whole document.
fn turnstile_sitekey(document: &Html) -> Option<String> {
    let selector = Selector::parse("[data-sitekey]").ok()?;
    document
        .select(&selector)
        .filter_map(|element| element.value().attr("data-sitekey"))
        .map(str::trim)
        .find(|value| !value.is_empty())
        .map(str::to_owned)
}

fn parse_submission_source(html: &str) -> Result<Vec<u8>, GatewayError> {
    let document = Html::parse_document(html);
    let by_id = Selector::parse("#submission-code").map_err(|err| sel_err(err))?;
    let element = document.select(&by_id).next().or_else(|| {
        let pre = Selector::parse("pre").ok()?;
        document.select(&pre).find(|element| {
            let marker = format!(
                "{} {}",
                element.value().attr("id").unwrap_or_default(),
                element.value().attr("class").unwrap_or_default()
            )
            .to_lowercase();
            marker.contains("submission") || marker.contains("source")
        })
    });
    let Some(element) = element else {
        return Err(GatewayError::Parse(
            "submission source block not found".to_owned(),
        ));
    };
    let text = source_text(&element);
    if text.is_empty() {
        return Err(GatewayError::Parse(
            "submission source block is empty".to_owned(),
        ));
    }
    Ok(text.into_bytes())
}

fn source_text(element: &ElementRef<'_>) -> String {
    element.text().collect::<String>()
}

fn encode_submit_form(post: &SubmissionPost) -> Vec<u8> {
    let mut body = Vec::new();
    push_field(&mut body, "csrf_token", post.csrf_token.as_bytes());
    push_field(
        &mut body,
        "data.TaskScreenName",
        post.problem_ref.task().as_bytes(),
    );
    push_field(&mut body, "data.LanguageId", post.language_id.as_bytes());
    push_field(&mut body, "sourceCode", &post.source);
    if let Some(token) = post.turnstile_token.as_deref() {
        push_field(&mut body, "cf-turnstile-response", token.as_bytes());
    }
    body
}

fn push_field(body: &mut Vec<u8>, name: &str, value: &[u8]) {
    if !body.is_empty() {
        body.push(b'&');
    }
    push_encoded(body, name.as_bytes());
    body.push(b'=');
    push_encoded(body, value);
}

fn push_encoded(out: &mut Vec<u8>, bytes: &[u8]) {
    for &byte in bytes {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(byte);
        } else {
            out.extend_from_slice(format!("%{byte:02X}").as_bytes());
        }
    }
}

fn classify_post_response(response: &crate::transport::HttpResponse) -> PostOutcome {
    if (300..400).contains(&response.status) {
        if let Some(location) = response.location() {
            if location.contains("/submissions/me") {
                return PostOutcome::Accepted {
                    location: Some(location.to_owned()),
                };
            }
        }
        return PostOutcome::Unknown {
            reason: format!(
                "redirect without submissions/me target (http {})",
                response.status
            ),
        };
    }
    if (400..500).contains(&response.status) {
        return PostOutcome::Rejected {
            reason: format!("http {}", response.status),
        };
    }
    // A 200 re-render of the submit form is `AtCoder`'s rejection
    // channel (missing/invalid Turnstile token, validation failure):
    // the page carries an `alert-danger` notice instead of creating a
    // submission (issue #494). Without this the outcome fell through to
    // `Unknown` and the record parked in `reconciling` although the
    // site had provably not accepted anything.
    if let Some(reason) = rejection_reason(response) {
        return PostOutcome::Rejected { reason };
    }
    PostOutcome::Unknown {
        reason: format!("unclassified http {}", response.status),
    }
}

/// Extracts the `alert-danger` notice text from a re-rendered submit
/// page; `None` when the response carries no rejection signal.
fn rejection_reason(response: &crate::transport::HttpResponse) -> Option<String> {
    let html = response.text();
    if !html.contains("alert-danger") {
        return None;
    }
    let document = Html::parse_document(&html);
    let selector = Selector::parse(".alert-danger").ok()?;
    let text = document
        .select(&selector)
        .next()
        .map(|element| element.text().collect::<String>())
        .map(|text| {
            text.split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
                .trim()
                .to_owned()
        })
        .filter(|text| !text.is_empty());
    Some(
        text.unwrap_or_else(|| {
            format!("atcoder rejected the submission (http {})", response.status)
        }),
    )
}

#[allow(clippy::needless_pass_by_value)]
fn sel_err(err: scraper::error::SelectorErrorKind<'_>) -> GatewayError {
    GatewayError::Parse(format!("selector error: {err}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_submit_form_extracts_csrf_languages_tasks() {
        let html = r#"<html><body>
        <form action="/contests/abc351/submit" method="post">
          <input type="hidden" name="csrf_token" value="tok123">
          <select name="data.TaskScreenName" id="select-task">
            <option value="abc351_a">A</option><option value="abc351_b">B</option>
          </select>
          <div id="select-lang"><select name="data.LanguageId">
            <option value="1">C++20</option><option value="2">Rust (1.70.0)</option>
          </select></div>
        </form></body></html>"#;
        let form = parse_submit_form(html).expect("form");
        assert_eq!(form.csrf_token, "tok123");
        assert_eq!(form.languages.len(), 2);
        assert!(form.tasks.contains(&"abc351_a".to_owned()));
        assert_eq!(form.turnstile_sitekey, None);
    }

    #[test]
    fn parse_submit_form_extracts_turnstile_sitekey() {
        let html = r#"<html><body>
        <form><input type="hidden" name="csrf_token" value="tok">
          <select name="data.LanguageId"><option value="1">C++20</option></select>
        </form>
        <script src="https://challenges.cloudflare.com/turnstile/v0/api.js"></script>
        <div class="cf-challenge" data-sitekey="0x4AAAAAAA6HJUmmLP7mLxx0" data-theme="light"></div>
        </body></html>"#;
        let form = parse_submit_form(html).expect("form");
        assert_eq!(
            form.turnstile_sitekey.as_deref(),
            Some("0x4AAAAAAA6HJUmmLP7mLxx0")
        );
    }

    #[test]
    fn submit_body_includes_turnstile_response_when_present() {
        let post = SubmissionPost {
            problem_ref: ProblemRef::new("abc351", "abc351_a").expect("valid problem"),
            language_id: "2".to_owned(),
            csrf_token: "tok".to_owned(),
            source: b"fn main() {}\n".to_vec(),
            turnstile_token: Some("ts-token".to_owned()),
        };
        let body = String::from_utf8(encode_submit_form(&post)).expect("utf8");
        assert!(body.contains("cf-turnstile-response=ts-token"));
    }

    #[test]
    fn classify_200_with_danger_alert_is_rejected() {
        let response = crate::transport::HttpResponse {
            status: 200,
            url: "https://atcoder.jp/contests/abc487/submit".to_owned(),
            headers: Vec::new(),
            body: br#"<html><body><div class="alert alert-danger alert-dismissible" role="alert"><span class="glyphicon glyphicon-exclamation-sign"></span> Error.</div></body></html>"#.to_vec(),
        };
        match classify_post_response(&response) {
            PostOutcome::Rejected { reason } => assert!(reason.contains("Error.")),
            other => panic!("expected rejected, got {other:?}"),
        }
    }

    #[test]
    fn classify_200_without_alert_stays_unknown() {
        let response = crate::transport::HttpResponse {
            status: 200,
            url: "https://atcoder.jp/contests/abc487/submit".to_owned(),
            headers: Vec::new(),
            body: b"<html><body>ok</body></html>".to_vec(),
        };
        assert!(matches!(
            classify_post_response(&response),
            PostOutcome::Unknown { .. }
        ));
    }

    #[test]
    fn submit_body_percent_encodes_source_bytes() {
        let post = SubmissionPost {
            problem_ref: ProblemRef::new("abc351", "abc351_a").expect("valid problem"),
            language_id: "2".to_owned(),
            csrf_token: "tok".to_owned(),
            source: b"fn main() { println!(\"<&>\"); }\n".to_vec(),
            turnstile_token: None,
        };
        let body = encode_submit_form(&post);
        let text = String::from_utf8(body).expect("utf8");
        assert!(text.contains(
            "sourceCode=fn%20main%28%29%20%7B%20println%21%28%22%3C%26%3E%22%29%3B%20%7D%0A"
        ));
        assert!(text.starts_with("csrf_token=tok&data.TaskScreenName=abc351_a&data.LanguageId=2&"));
    }
}
