use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;
use std::time::{Duration, Instant};

use scraper::{Html, Selector};
use url::Url;

use crate::error::Result;

use super::{Snapshot, Sources, declaration, invalid, lock, sha256};

const ANNOUNCEMENTS: &str = "https://atcoder.jp/important-posts?lang=ja";
const TIMEOUT: Duration = Duration::from_secs(5);
const SIZE_LIMIT: u64 = 2 * 1024 * 1024;

pub(super) fn fetch_snapshot(
    list_override: Option<&str>,
    contest: Option<&str>,
) -> Result<Snapshot> {
    let agent = agent();
    synchronize(list_override, contest, &|url| fetch(&agent, url))
}

pub(super) fn contest_version(contest: &str) -> Result<String> {
    let url = rules_url(contest)?;
    rules_version(&fetch(&agent(), &url)?)
}

fn agent() -> ureq::Agent {
    ureq::AgentBuilder::new()
        .redirects(0)
        .timeout(TIMEOUT)
        .build()
}

pub(super) fn synchronize(
    list_override: Option<&str>,
    contest: Option<&str>,
    fetch: &impl Fn(&Url) -> Result<String>,
) -> Result<Snapshot> {
    let list_url = if let Some(value) = list_override {
        language_url(value, "html")?
    } else {
        let announcements = Url::parse(ANNOUNCEMENTS).expect("constant URL");
        discover_list(&fetch(&announcements)?)?
    };
    let listed = parse_list(&list_url, &fetch(&list_url)?)?;
    if let Some(contest) = contest {
        let rules = rules_url(contest)?;
        let version = rules_version(&fetch(&rules)?)?;
        if version != listed.version {
            return Err(invalid(
                "contest rules and official language list disagree on Rust release",
            ));
        }
    }
    let definition = declaration::parse_definition(&fetch(&listed.definition_url)?)?;
    if definition.version != listed.version {
        return Err(invalid(
            "official language list and construction definition disagree on Rust release",
        ));
    }
    let manifest = declaration::document(&definition.manifest, "construction manifest")?;
    let direct = library_labels(&declaration::manifest_versions(&manifest)?);
    if direct != listed.libraries {
        return Err(invalid(
            "official Rust library list and construction dependencies differ",
        ));
    }
    let lock_url = pinned_lock_url(&definition.lock_url)?;
    let lockfile = fetch(&lock_url)?;
    let lock_digest = sha256(lockfile.as_bytes());
    // The existing published pin also has an independently recorded digest.
    if lock_url.as_str() == super::BUNDLED_LOCK_URL && lock_digest != super::BUNDLED_LOCK_DIGEST {
        return Err(invalid(
            "Cargo.lock digest differs from the recorded official pin",
        ));
    }
    let snapshot = Snapshot {
        version: definition.version,
        manifest: definition.manifest,
        lockfile,
        cfg: definition.cfg.to_owned(),
        sources: Sources {
            list_url: list_url.to_string(),
            definition_url: listed.definition_url.to_string(),
            definition_digest: definition.digest,
            lock_url: lock_url.to_string(),
            lock_digest,
        },
    };
    snapshot.validate()?;
    Ok(snapshot)
}

fn discover_list(page: &str) -> Result<Url> {
    let page = Html::parse_document(page);
    let entries = selector(".blog-post");
    for entry in page.select(&entries) {
        // Announcements serve Markdown as text for client-side rendering.
        let text: String = entry.text().collect();
        let candidates = text
            .split("https://img.atcoder.jp/")
            .skip(1)
            .filter_map(|part| {
                let path = part
                    .split(|c: char| {
                        !(c.is_ascii_alphanumeric() || matches!(c, '/' | '-' | '_' | '.'))
                    })
                    .next()?;
                path.ends_with("/language-list.html")
                    .then(|| format!("https://img.atcoder.jp/{path}"))
            });
        let links: BTreeSet<_> = candidates.collect();
        if !links.is_empty() {
            let link = declaration::one(links.into_iter())
                .ok_or_else(|| invalid("ambiguous official language list announcement"))?;
            return language_url(&link, "html");
        }
    }
    Err(invalid(
        "official language list was absent from announcements; provide --rust-language-list",
    ))
}

struct ListedRust {
    version: String,
    definition_url: Url,
    libraries: BTreeMap<String, String>,
}

fn parse_list(list_url: &Url, page: &str) -> Result<ListedRust> {
    let html = Html::parse_document(page);
    let entries = selector("details");
    let summary = selector("summary");
    let languages = html.select(&entries).filter_map(|entry| {
        let display: String = entry.select(&summary).next()?.text().collect();
        Some((entry, declaration::display_version(&display)?.to_owned()))
    });
    let (rust, version) = declaration::one(languages)
        .ok_or_else(|| invalid("missing or ambiguous Rust entry in official language list"))?;
    let links = selector("a[href]");
    let definition = declaration::one(
        rust.select(&links)
            .filter_map(|a| a.value().attr("href"))
            .filter(|href| {
                std::path::Path::new(href)
                    .extension()
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("toml"))
            }),
    )
    .ok_or_else(|| invalid("missing or ambiguous Rust definition link"))?;
    let definition_url = list_url
        .join(definition)
        .map_err(|_| invalid("invalid Rust definition link"))?;
    let definition_url = language_url(definition_url.as_str(), "toml")?;
    let rows = selector("tr");
    let headings = selector("th");
    let library_table_row = declaration::one(rust.select(&rows).filter(|row| {
        row.select(&headings)
            .next()
            .is_some_and(|heading| heading.text().collect::<String>().trim() == "ライブラリ")
    }))
    .ok_or_else(|| invalid("missing or ambiguous official Rust library table"))?;
    let codes = selector("td > code");
    let mut libraries = BTreeMap::new();
    for row in library_table_row.select(&rows) {
        let cells: Vec<String> = row
            .select(&codes)
            .map(|code| code.text().collect())
            .collect();
        if let [name, version] = cells.as_slice() {
            if !declaration::exact_version(version)
                || libraries.insert(name.clone(), version.clone()).is_some()
            {
                return Err(invalid("invalid or duplicate official Rust library row"));
            }
        } else {
            return Err(invalid("unrecognized official Rust library row"));
        }
    }
    if libraries.is_empty() {
        return Err(invalid("empty Rust library list"));
    }
    Ok(ListedRust {
        version,
        definition_url,
        libraries,
    })
}

pub(super) fn library_labels(versions: &BTreeMap<String, String>) -> BTreeMap<String, String> {
    versions
        .iter()
        .map(|(name, version)| {
            (
                format!("{name}-{}", version.replace('.', "-")),
                version.clone(),
            )
        })
        .collect()
}

fn rules_url(contest: &str) -> Result<Url> {
    if !crate::workspace::is_safe_component(contest) {
        return Err(invalid("invalid rules contest id"));
    }
    Ok(Url::parse(&format!(
        "https://atcoder.jp/contests/{contest}/rules?lang=en"
    ))
    .expect("validated contest id"))
}

fn rules_version(page: &str) -> Result<String> {
    let html = Html::parse_document(page);
    let cells = selector("td");
    let versions: BTreeSet<String> = html
        .select(&cells)
        .filter_map(|cell| {
            declaration::display_version(&cell.text().collect::<String>()).map(str::to_owned)
        })
        .collect();
    declaration::one(versions.into_iter())
        .ok_or_else(|| invalid("missing or ambiguous Rust release in contest rules"))
}

fn selector(css: &str) -> Selector {
    Selector::parse(css).expect("constant selector")
}

pub(super) fn language_url(value: &str, extension: &str) -> Result<Url> {
    let url = origin_url(value, "img.atcoder.jp")?;
    if !url.path().starts_with("/file/language-update/")
        || !url.path().ends_with(&format!(".{extension}"))
    {
        return Err(invalid(
            "language data URL is outside the AtCoder language update directory",
        ));
    }
    Ok(url)
}

pub(super) fn pinned_lock_url(value: &str) -> Result<Url> {
    let url = origin_url(value, "raw.githubusercontent.com")?;
    if !url
        .path()
        .strip_prefix("/rust-lang-ja/atcoder-proposal/")
        .and_then(|path| path.strip_suffix("/Cargo.lock"))
        .is_some_and(|commit| lock::hex(commit, 40))
    {
        return Err(invalid(
            "Cargo.lock must refer to a pinned rust-lang-ja/atcoder-proposal commit",
        ));
    }
    Ok(url)
}

fn origin_url(value: &str, host: &str) -> Result<Url> {
    let url = Url::parse(value).map_err(|_| invalid("invalid source URL"))?;
    if url.scheme() != "https"
        || url.host_str() != Some(host)
        || url.port().is_some()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err(invalid("unapproved source URL"));
    }
    Ok(url)
}

fn fetch(agent: &ureq::Agent, url: &Url) -> Result<String> {
    let start = Instant::now();
    let response = agent.get(url.as_str()).call().map_err(|_| {
        invalid(format!(
            "request failed for {}{}",
            url.host_str().unwrap_or_default(),
            url.path()
        ))
    })?;
    if response.status() != 200 {
        return Err(invalid(
            "official source did not return HTTP 200 (redirects are disabled)",
        ));
    }
    let mut bytes = Vec::new();
    response
        .into_reader()
        .take(SIZE_LIMIT + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| invalid("official source body could not be read"))?;
    if start.elapsed() >= TIMEOUT || u64::try_from(bytes.len()).unwrap_or(u64::MAX) > SIZE_LIMIT {
        return Err(invalid(
            "official source exceeded the response size or time limit",
        ));
    }
    String::from_utf8(bytes).map_err(|_| invalid("official source is not UTF-8"))
}
