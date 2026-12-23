//! Prism Shield blocking engine.
//!
//! Block-before-load at the navigation level: Prism decides every top-level
//! navigation and new-window request through [`Blocklist::decide`], upgrades
//! plain HTTP with [`https_upgrade`], and keeps live stats for the privacy
//! dashboard. The default list ships in the package — first launch works
//! offline (spec §10).
//!
//! Honest scope for the MVP: this blocks *navigations* (top-level documents
//! and window.open). Sub-resource blocking (ads inside a page) is the
//! Phase 2 content-filter work (`docs/ARCHITECTURE.md`).

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// What a blocked host is: shown on the dashboard, filterable.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Category {
    Ads,
    Trackers,
    Social,
    Fingerprinting,
    Malware,
}

impl Category {
    pub fn label(self) -> &'static str {
        match self {
            Category::Ads => "Ads",
            Category::Trackers => "Trackers",
            Category::Social => "Social widgets",
            Category::Fingerprinting => "Fingerprinting",
            Category::Malware => "Phishing / malware",
        }
    }
}

/// One blocklist entry: a host plus why it is blocked. Subdomains of the
/// host are blocked too.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlockEntry {
    pub host: String,
    pub category: Category,
}

/// Decides whether a URL may load. Exact host or subdomain match.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Blocklist {
    /// host (lowercase, no dot) -> category.
    entries: BTreeMap<String, Category>,
}

/// The verdict for one navigation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Decision {
    Allow,
    /// Blocked, with the offending host and its category.
    Block { host: String, category: Category },
}

impl Blocklist {
    pub fn new() -> Self {
        Self::default()
    }

    /// Builds from a text list. Accepted line forms:
    /// - `category host` (`ads doubleclick.net`),
    /// - `host` alone (defaults to `Trackers`),
    /// - `#`-prefixed comments and blank lines are skipped.
    pub fn parse(text: &str) -> Self {
        let mut entries = BTreeMap::new();
        for line in text.lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let (category, host) = match line.split_once(char::is_whitespace) {
                Some((word, rest)) => match word {
                    "ads" => (Category::Ads, rest),
                    "trackers" => (Category::Trackers, rest),
                    "social" => (Category::Social, rest),
                    "fingerprinting" => (Category::Fingerprinting, rest),
                    "malware" => (Category::Malware, rest),
                    _ => (Category::Trackers, line),
                },
                None => (Category::Trackers, line),
            };
            let host = host.trim().to_lowercase();
            if !host.is_empty() {
                entries.insert(host, category);
            }
        }
        Self { entries }
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Hosts blocked under `category`, for the dashboard.
    pub fn hosts_in(&self, category: Category) -> Vec<&str> {
        self.entries
            .iter()
            .filter(|(_, c)| **c == category)
            .map(|(h, _)| h.as_str())
            .collect()
    }

    /// Decides a URL. `about:blank`, the app's own `prism://` pages and
    /// anything without an http(s) host are allowed.
    pub fn decide(&self, url: &str) -> Decision {
        let Some(host) = host_of(url) else {
            return Decision::Allow;
        };
        // Walk the domain suffix chain: a.b.tracker.example matches the
        // `tracker.example` entry (and `example` would match too, so the
        // list must never contain bare TLDs).
        let mut candidate = host.as_str();
        loop {
            if let Some(category) = self.entries.get(candidate) {
                return Decision::Block {
                    host: candidate.to_string(),
                    category: *category,
                };
            }
            match candidate.split_once('.') {
                Some((_, rest)) if !rest.is_empty() => candidate = rest,
                _ => return Decision::Allow,
            }
        }
    }
}

/// Lowercased host of an http(s) URL, or `None` for other schemes.
pub fn host_of(url: &str) -> Option<String> {
    let rest = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))?;
    let end = rest
        .find(['/', '?', '#', ':'])
        .unwrap_or(rest.len());
    let host = rest[..end].trim().to_lowercase();
    if host.is_empty() {
        None
    } else {
        Some(host)
    }
}

/// HTTPS-Only mode (spec §7.1): rewrites `http://` to `https://`. Per-site
/// exceptions live in the host's settings, not here.
pub fn https_upgrade(url: &str) -> Option<String> {
    if url.starts_with("http://") {
        Some(format!("https://{}", &url["http://".len()..]))
    } else {
        None
    }
}

/// Live counters for the privacy dashboard ("the proof screen").
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ShieldStats {
    pub total_blocked: u64,
    pub per_category: BTreeMap<String, u64>,
    /// Top hosts by blocks, newest last; host -> count.
    pub per_host: BTreeMap<String, u64>,
}

impl ShieldStats {
    /// Records one block; returns `true` if the entry is new for this host.
    pub fn record(&mut self, host: &str, category: Category) -> bool {
        self.total_blocked += 1;
        *self
            .per_category
            .entry(category.label().to_string())
            .or_default() += 1;
        let fresh = !self.per_host.contains_key(host);
        *self.per_host.entry(host.to_string()).or_default() += 1;
        fresh
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LIST: &str = r#"
# Prism default list (excerpt; the shipped list is in assets/)
trackers google-analytics.com
trackers googletagmanager.com
ads doubleclick.net
ads googlesyndication.com
social platform.twitter.com
fingerprinting fingerprintjs.com
malware known-phishing.example
"#;

    #[test]
    fn parses_and_blocks_domains_and_subdomains() {
        let list = Blocklist::parse(LIST);
        assert_eq!(list.len(), 7);
        assert_eq!(list.hosts_in(Category::Ads).len(), 2);
        assert_eq!(
            list.decide("https://www.google-analytics.com/collect"),
            Decision::Block {
                host: "google-analytics.com".into(),
                category: Category::Trackers
            }
        );
        assert_eq!(
            list.decide("https://a.b.doubleclick.net/x"),
            Decision::Block {
                host: "doubleclick.net".into(),
                category: Category::Ads
            }
        );
        assert_eq!(list.decide("https://example.org/"), Decision::Allow);
    }

    #[test]
    fn non_http_schemes_pass() {
        let list = Blocklist::parse(LIST);
        assert_eq!(list.decide("about:blank"), Decision::Allow);
        assert_eq!(list.decide("prism://localhost/newtab"), Decision::Allow);
        assert_eq!(list.decide("file:///tmp/x"), Decision::Allow);
    }

    #[test]
    fn https_only_upgrade() {
        assert_eq!(
            https_upgrade("http://example.org/page"),
            Some("https://example.org/page".into())
        );
        assert_eq!(https_upgrade("https://example.org/"), None);
        assert_eq!(https_upgrade("prism://localhost/newtab"), None);
    }

    #[test]
    fn host_extraction() {
        assert_eq!(host_of("https://Example.COM:8080/path?q=1"), Some("example.com".into()));
        assert_eq!(host_of("http://example.org#frag"), Some("example.org".into()));
        assert_eq!(host_of("about:blank"), None);
    }

    #[test]
    fn stats_count_and_roll_up() {
        let mut stats = ShieldStats::default();
        assert!(stats.record("doubleclick.net", Category::Ads));
        assert!(!stats.record("doubleclick.net", Category::Ads));
        stats.record("google-analytics.com", Category::Trackers);
        assert_eq!(stats.total_blocked, 3);
        assert_eq!(stats.per_category.get("Ads"), Some(&2));
        assert_eq!(stats.per_host.get("doubleclick.net"), Some(&2));
    }
}
