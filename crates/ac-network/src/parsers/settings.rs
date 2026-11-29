//! `GET /settings` session page: the account handle link.
//!
//! The page is the liveness probe of spike #7 (200 = authenticated,
//! 302 → `/login` = expired). When authenticated it also carries the
//! signed-in user's `/users/{name}` link, which `ac auth status`
//! reports as the account. Markup is non-contractual — extraction is
//! best-effort and absence is not an error.

use scraper::Selector;

/// Extracts the signed-in account handle from a `/settings` page: the
/// name segment of the first `/users/{name}` link. Returns `None` when
/// no such link exists (markup change or logged-out variant).
#[must_use]
pub fn account_from_settings(html: &str) -> Option<String> {
    let document = scraper::Html::parse_document(html);
    let selector = Selector::parse("a[href*='/users/']").ok()?;
    document.select(&selector).find_map(|element| {
        let href = element.value().attr("href")?;
        account_from_href(href)
    })
}

/// Takes the path segment after `/users/` up to the next `/`, `?`, or
/// `#`. Handles both relative (`/users/x`) and absolute
/// (`https://atcoder.jp/users/x`) hrefs.
fn account_from_href(href: &str) -> Option<String> {
    let rest = href.split("/users/").nth(1)?;
    let name: String = rest
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
        .collect();
    (!name.is_empty()).then_some(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_relative_user_link() {
        let html = r#"<html><body><a href="/users/some_handle">profile</a></body></html>"#;
        assert_eq!(account_from_settings(html).as_deref(), Some("some_handle"));
    }

    #[test]
    fn extracts_absolute_user_link() {
        let html = r#"<a href="https://atcoder.jp/users/abc_123?lang=ja">x</a>"#;
        assert_eq!(account_from_settings(html).as_deref(), Some("abc_123"));
    }

    #[test]
    fn returns_none_without_user_link() {
        assert_eq!(account_from_settings("<html>login</html>"), None);
        assert_eq!(
            account_from_settings(r#"<a href="/contests/abc351">c</a>"#),
            None
        );
    }

    #[test]
    fn skips_anchor_without_name() {
        let html = r#"<a href="/users/">empty</a><a href="/users/real_name">r</a>"#;
        assert_eq!(account_from_settings(html).as_deref(), Some("real_name"));
    }
}
