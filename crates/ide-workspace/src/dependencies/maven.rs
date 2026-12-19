//! Maven Central lookups for POM coordinate completion: the search endpoint's
//! group and artifact suggestions, and the published version metadata of one
//! artifact. The URLs and parsers are pure; the host op fetches and caches.
use serde::Deserialize;
use std::cmp::Ordering;

/// The search endpoint's `docs` of one artifact coordinate each.
#[derive(Deserialize)]
struct SearchResponse {
    #[serde(rename = "response")]
    docs: SearchDocs,
}

#[derive(Deserialize)]
struct SearchDocs {
    docs: Vec<SearchDoc>,
}

#[derive(Deserialize)]
struct SearchDoc {
    g: String,
    a: String,
}

/// Percent-encodes a query value; repository coordinates are ASCII words with
/// `.` and `-`, so only a few characters ever get encoded.
fn encoded(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => out.push(byte as char),
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

/// A coordinate part a Central query may carry: repository ids are ASCII words
/// with `.` and `-`, never whitespace, quotes or control characters.
fn part(value: &str, max: usize) -> bool {
    !value.is_empty()
        && value.len() <= max
        && value.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | '~'))
}

/// The search endpoint querying the group ids matching a typed prefix
/// (`g:org.apache.ma*`), most recently updated first.
pub fn groups_url(prefix: &str) -> Option<String> {
    part(prefix, 100)
        .then(|| format!("https://search.maven.org/solrsearch/select?q=g:{}*&rows=40&wt=json", encoded(prefix)))
}

/// The search endpoint querying the artifacts of one group matching a typed
/// prefix (`g:"org.apache.maven" AND a:maven-c*`); an empty prefix asks the
/// group's artifacts without a wildcard.
pub fn artifacts_url(group: &str, prefix: &str) -> Option<String> {
    (part(group, 200) && (prefix.is_empty() || part(prefix, 100))).then(|| {
        let tail = if prefix.is_empty() { String::new() } else { format!("%20AND%20a:{}*", encoded(prefix)) };
        format!("https://search.maven.org/solrsearch/select?q=g:%22{}%22{tail}&rows=30&wt=json", encoded(group))
    })
}

/// Repository bases the IDE reads version metadata from.
pub const MAVEN_CENTRAL: &str = "https://repo1.maven.org/maven2";
pub const GOOGLE_MAVEN: &str = "https://dl.google.com/dl/android/maven2";
pub const GRADLE_PLUGIN_PORTAL: &str = "https://plugins.gradle.org/m2";

/// The published version metadata of one artifact under a Maven repository base.
pub fn repository_metadata_url(base: &str, group: &str, artifact: &str) -> Option<String> {
    // The group's dots are directories; an artifact id is one directory, dots and all.
    (part(group, 200) && part(artifact, 100) && artifact != "." && artifact != "..").then(|| {
        let path = group.split('.').chain([artifact]).collect::<Vec<_>>().join("/");
        format!("{}/{path}/maven-metadata.xml", base.trim_end_matches('/'))
    })
}

/// Google Maven's index of groups and, per group, its artifacts.
pub const GOOGLE_MAVEN_GROUPS_URL: &str = "https://dl.google.com/dl/android/maven2/master-index.xml";

pub fn google_artifacts_url(group: &str) -> Option<String> {
    let valid = part(group, 200) && group.split('.').all(|segment| !segment.is_empty() && part(segment, 100));
    valid.then(|| {
        let path = group.split('.').collect::<Vec<_>>().join("/");
        format!("{GOOGLE_MAVEN}/{path}/group-index.xml")
    })
}

/// The group ids listed by Google Maven's master index (self-closing elements).
pub fn parse_google_groups(text: &str) -> Vec<String> {
    self_closing_tags(text)
}

/// The artifact ids listed by one group's Google Maven index.
pub fn parse_google_artifacts(text: &str) -> Vec<String> {
    self_closing_tags(text)
}

fn self_closing_tags(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = text;
    while let Some(start) = rest.find('<') {
        rest = &rest[start + 1..];
        let Some(end) = rest.find('>') else { break };
        let tag = &rest[..end];
        rest = &rest[end + 1..];
        if tag.starts_with('/') || tag.starts_with('?') || tag.starts_with('!') {
            continue;
        }
        let trimmed = tag.trim_end();
        if !trimmed.ends_with('/') {
            continue;
        }
        let name = trimmed.trim_end_matches('/').split(|c: char| c.is_whitespace()).next().unwrap_or_default();
        if !name.is_empty()
            && name.len() <= 200
            && name.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
            && !out.iter().any(|existing| existing == name)
        {
            out.push(name.to_owned());
        }
    }
    out
}

/// The published version metadata of one artifact on Central.
pub fn metadata_url(group: &str, artifact: &str) -> Option<String> {
    repository_metadata_url(MAVEN_CENTRAL, group, artifact)
}

/// The distinct `g` values of a search response, in the response's order (score
/// descending); `None` when the document is not the shape the endpoint answers.
pub fn parse_search_groups(text: &str) -> Option<Vec<String>> {
    let docs: SearchResponse = serde_json::from_str(text).ok()?;
    let mut out = Vec::new();
    for doc in docs.docs.docs {
        if doc.g.len() <= 200 && !out.contains(&doc.g) {
            out.push(doc.g);
        }
    }
    Some(out)
}

/// The distinct `a` values of a search response, in the response's order.
pub fn parse_search_artifacts(text: &str) -> Option<Vec<String>> {
    let docs: SearchResponse = serde_json::from_str(text).ok()?;
    let mut out = Vec::new();
    for doc in docs.docs.docs {
        if doc.a.len() <= 100 && !out.contains(&doc.a) {
            out.push(doc.a);
        }
    }
    Some(out)
}

/// The `<versions>` of an artifact's `maven-metadata.xml`, newest first (the
/// document lists them oldest first). A malformed document yields none.
pub fn parse_metadata_versions(text: &str) -> Vec<String> {
    let Some((_, after)) = text.split_once("<versions>") else { return Vec::new() };
    let Some((inner, _)) = after.split_once("</versions>") else { return Vec::new() };
    let mut out = Vec::new();
    let mut rest = inner;
    while let Some((_, after)) = rest.split_once("<version>") {
        let Some((value, tail)) = after.split_once("</version>") else { break };
        let value = value.trim();
        if !value.is_empty() && value.len() <= 100 && out.last().is_none_or(|last| last != value) {
            out.push(value.to_owned());
        }
        rest = tail;
    }
    out.reverse();
    out
}

/// Maven-ish version order, best-effort: numeric runs compare numerically, letter
/// runs by their qualifier rank (alpha < beta < m < rc < snapshot < release <
/// sp, unknown ones with releases lexically); missing parts rank as zero.
pub fn compare_versions(a: &str, b: &str) -> Ordering {
    fn tokens(v: &str) -> Vec<String> {
        let mut out = Vec::new();
        for part in v.split(|c: char| !c.is_ascii_alphanumeric()).filter(|part| !part.is_empty()) {
            let mut start = 0;
            let mut previous_digit: Option<bool> = None;
            for (index, ch) in part.char_indices() {
                let digit = ch.is_ascii_digit();
                if previous_digit.is_some_and(|previous| previous != digit) {
                    if index > start {
                        out.push(part[start..index].to_ascii_lowercase());
                    }
                    start = index;
                }
                previous_digit = Some(digit);
            }
            if start < part.len() {
                out.push(part[start..].to_ascii_lowercase());
            }
        }
        out
    }
    fn rank(t: &str) -> Option<u8> {
        match t {
            "a" | "alpha" => Some(0),
            "b" | "beta" => Some(1),
            "m" | "milestone" => Some(2),
            "rc" | "cr" => Some(3),
            "snapshot" => Some(4),
            "" | "ga" | "final" => Some(5),
            "sp" => Some(6),
            _ => None,
        }
    }
    let (a, b) = (tokens(a), tokens(b));
    for i in 0..a.len().max(b.len()) {
        let x = a.get(i).map(String::as_str);
        let y = b.get(i).map(String::as_str);
        let xn = x.and_then(|s| s.parse::<u64>().ok());
        let yn = y.and_then(|s| s.parse::<u64>().ok());
        let order = match (x, y, xn, yn) {
            (None, None, _, _) => Ordering::Equal,
            (Some(_), Some(_), Some(xn), Some(yn)) => xn.cmp(&yn),
            (Some(_), Some(_), Some(_), None) => Ordering::Greater,
            (Some(_), Some(_), None, Some(_)) => Ordering::Less,
            (Some(xs), Some(ys), None, None) => {
                let xr = rank(xs).unwrap_or(5);
                let yr = rank(ys).unwrap_or(5);
                if xr != yr { xr.cmp(&yr) } else { xs.cmp(ys) }
            }
            (Some(_), None, Some(xn), _) => xn.cmp(&0),
            (None, Some(_), _, Some(yn)) => 0u64.cmp(&yn),
            (Some(xs), None, None, _) => rank(xs).unwrap_or(5).cmp(&5),
            (None, Some(ys), _, None) => 5.cmp(&rank(ys).unwrap_or(5)),
        };
        if order != Ordering::Equal {
            return order;
        }
    }
    Ordering::Equal
}

