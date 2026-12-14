//! Scope matching. Entries are case-insensitive globs over the host, or over
//! `host/path` when the entry contains a `/` (e.g. `*.example.com`, `api.x.com/v2/*`).

use crate::{Error, Result, Scope};

fn glob(pattern: &str, value: &str) -> bool {
    glob_match::glob_match(&pattern.to_ascii_lowercase(), &value.to_ascii_lowercase())
}

fn term_matches(term: &str, host: &str, path: &str) -> bool {
    let term = term.trim();
    let term = term
        .strip_prefix("https://")
        .or_else(|| term.strip_prefix("http://"))
        .unwrap_or(term);
    match term.split_once('/') {
        Some((h, p)) => glob(h, host) && glob(&format!("/{p}"), path),
        None => glob(term, host),
    }
}

/// In scope when some allowlist entry matches (or the allowlist is empty) and no denylist entry does.
pub fn matches(scope: &Scope, host: &str, path: &str) -> bool {
    let allowed =
        scope.allowlist.is_empty() || scope.allowlist.iter().any(|t| term_matches(t, host, path));
    allowed && !scope.denylist.iter().any(|t| term_matches(t, host, path))
}

/// Terms that are not valid globs.
pub fn invalid_terms(scope: &Scope) -> Vec<String> {
    scope
        .allowlist
        .iter()
        .chain(&scope.denylist)
        .filter(|t| {
            let t = t.trim();
            t.is_empty()
                || t.contains(char::is_whitespace)
                || t.matches('[').count() != t.matches(']').count()
                || t.matches('{').count() != t.matches('}').count()
        })
        .cloned()
        .collect()
}

pub fn validate(scope: &Scope) -> Result<()> {
    let bad = invalid_terms(scope);
    if bad.is_empty() {
        Ok(())
    } else {
        Err(Error::Invalid(format!(
            "invalid glob terms: {}",
            bad.join(", ")
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn globs() {
        let s = Scope {
            name: "t".into(),
            allowlist: vec!["*.Example.com".into(), "api.x.com/v2/*".into()],
            denylist: vec!["admin.example.com".into()],
        };
        assert!(matches(&s, "a.example.com", "/"));
        assert!(!matches(&s, "example.org", "/"));
        assert!(!matches(&s, "admin.example.com", "/"));
        assert!(matches(&s, "api.x.com", "/v2/users"));
        assert!(!matches(&s, "api.x.com", "/v1/users"));
        assert!(matches(&Scope::default(), "anything", "/"));
        assert_eq!(
            invalid_terms(&Scope {
                allowlist: vec!["a b".into(), "[x".into(), "ok".into()],
                ..Default::default()
            })
            .len(),
            2
        );
    }
}
