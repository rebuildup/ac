//! Fetch-layer unit tests: URL gating and redirect resolution are
//! pure; transport behavior is covered by the live sync evidence.

use super::*;

#[test]
fn check_url_accepts_allowlisted_https() {
    for url in [
        "https://atcoder.jp/contests/",
        "https://img.atcoder.jp/file/language-update/x.toml",
        "https://raw.githubusercontent.com/o/r/c/Cargo.lock",
    ] {
        assert!(check_url(url).is_ok(), "{url}");
    }
}

#[test]
fn check_url_rejects_off_allowlist_and_non_https() {
    for url in [
        "http://atcoder.jp/contests/",
        "https://evil.example.com/x",
        "https://atcoder.jp.evil.com/x",
        "ftp://atcoder.jp/x",
        "not-a-url",
    ] {
        assert!(check_url(url).is_err(), "{url}");
    }
}

#[test]
fn redirect_resolution_handles_absolute_and_root_relative() {
    assert_eq!(
        resolve_redirect("https://a.jp/x", "https://img.atcoder.jp/y").expect("abs"),
        "https://img.atcoder.jp/y"
    );
    assert_eq!(
        resolve_redirect("https://img.atcoder.jp/a/b", "/file/c").expect("rel"),
        "https://img.atcoder.jp/file/c"
    );
    assert!(resolve_redirect("https://a.jp/x", "//evil.com/y").is_err());
    assert!(resolve_redirect("https://a.jp/x", "javascript:alert(1)").is_err());
}
