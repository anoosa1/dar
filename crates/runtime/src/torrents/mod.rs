//! Torrents: an embedded BitTorrent engine (librqbit) that downloads into private staging and
//! commits finished files into Files. See `docs/torrents.md`.
//!
//! - `bencode`: strict `.torrent` parsing and the columnar manifest;
//! - `storage`: the engine's staging storage and the zero-copy commit into blobs;
//! - `engine`: per-account sessions, the commit pipeline, live telemetry and the lifecycle;
//! - `http`: `/api/v1/torrents*` and `WS /api/v1/torrents/live`.

pub mod bencode;
pub mod engine;
pub mod http;
pub mod storage;

use std::net::IpAddr;
use std::time::Duration;

pub use engine::TorrentsRuntime;

/// The largest file committed into Files (as Files, WebDAV and nginx allow).
pub const MAX_FILE_BYTES: u64 = 128 * 1024 * 1024 * 1024;
const MAX_TRACKERS_KEPT: usize = 50;

/// The engine's host configuration (`DAR_TORRENTS_*`).
#[derive(Clone, Debug, PartialEq)]
pub struct TorrentsConfig {
    /// Off: no networking at all; the API still lists torrents.
    pub enable: bool,
    /// Incoming peer port; 0 lets the system choose (tests run in parallel).
    pub listen_port: u16,
    pub bind_address: Option<IpAddr>,
    pub bind_interface: Option<String>,
    pub enable_dht: bool,
    /// Trackers on loopback or private networks (tests, LAN trackers).
    pub allow_private_trackers: bool,
    /// Torrents downloading at once across the instance; more wait their turn.
    pub max_active: usize,
    /// Per-account ceilings in KiB/s (0: none).
    pub global_down_kib: u64,
    pub global_up_kib: u64,
}

impl Default for TorrentsConfig {
    fn default() -> Self {
        Self {
            enable: true,
            listen_port: 51413,
            bind_address: None,
            bind_interface: None,
            enable_dht: true,
            allow_private_trackers: false,
            max_active: 4,
            global_down_kib: 0,
            global_up_kib: 0,
        }
    }
}

fn truthy(value: &str) -> Option<bool> {
    match value.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => Some(true),
        "0" | "false" | "no" | "off" => Some(false),
        _ => None,
    }
}

impl TorrentsConfig {
    /// From a variable lookup (the environment in production).
    pub fn from_lookup(get: impl Fn(&str) -> Option<String>) -> Result<Self, String> {
        let d = Self::default();
        let get = |name: &str| get(name).filter(|v| !v.trim().is_empty());
        let flag = |name: &str, fallback: bool| -> Result<bool, String> {
            match get(name) {
                None => Ok(fallback),
                Some(v) => truthy(&v).ok_or_else(|| format!("{name} must be true or false.")),
            }
        };
        let number = |name: &str, fallback: u64, max: u64| -> Result<u64, String> {
            match get(name) {
                None => Ok(fallback),
                Some(v) => v
                    .trim()
                    .parse::<u64>()
                    .ok()
                    .filter(|n| *n <= max)
                    .ok_or_else(|| format!("{name} must be a whole number up to {max}.")),
            }
        };
        let bind_interface = get("DAR_TORRENTS_BIND_INTERFACE").map(|s| s.trim().to_owned());
        if bind_interface.as_deref().is_some_and(|i| {
            i.len() > 15
                || !i
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-_.@".contains(&b))
        }) {
            return Err("DAR_TORRENTS_BIND_INTERFACE must be a network interface name.".into());
        }
        Ok(Self {
            enable: flag("DAR_TORRENTS_ENABLE", d.enable)?,
            listen_port: number("DAR_TORRENTS_LISTEN_PORT", d.listen_port.into(), 65_535)? as u16,
            bind_address: match get("DAR_TORRENTS_BIND_ADDRESS") {
                None => None,
                Some(v) => {
                    Some(v.trim().parse::<IpAddr>().map_err(|_| {
                        "DAR_TORRENTS_BIND_ADDRESS must be an IP address.".to_owned()
                    })?)
                }
            },
            bind_interface,
            enable_dht: flag("DAR_TORRENTS_ENABLE_DHT", d.enable_dht)?,
            allow_private_trackers: flag(
                "DAR_TORRENTS_ALLOW_PRIVATE_TRACKERS",
                d.allow_private_trackers,
            )?,
            max_active: number("DAR_TORRENTS_MAX_ACTIVE", d.max_active as u64, 1000)?.max(1)
                as usize,
            global_down_kib: number("DAR_TORRENTS_GLOBAL_DOWN_KIB", 0, 10_000_000)?,
            global_up_kib: number("DAR_TORRENTS_GLOBAL_UP_KIB", 0, 10_000_000)?,
        })
    }

    pub fn from_env() -> Result<Self, String> {
        Self::from_lookup(|name| std::env::var(name).ok())
    }
}

// ---------- File index sets (as `crates/module/src/torrents.rs` defines them) ----------

/// The selected flags of a spec over `count` files: "all", "none"/"", or comma-separated
/// indices and inclusive ranges within `[0, count)`. None when malformed.
pub fn spec_flags(spec: &str, count: usize) -> Option<Vec<bool>> {
    if count > bencode::MAX_FILES || spec.len() > 200_000 {
        return None;
    }
    match spec.trim() {
        "all" => return Some(vec![true; count]),
        "none" | "" => return Some(vec![false; count]),
        _ => {}
    }
    let mut flags = vec![false; count];
    let index = |s: &str| -> Option<usize> {
        let s = s.trim();
        if s.is_empty() || s.len() > 10 || !s.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        s.parse::<usize>().ok().filter(|i| *i < count)
    };
    for token in spec.trim().split(',') {
        let (start, end) = match token.split_once('-') {
            Some((a, b)) => (index(a)?, index(b)?),
            None => {
                let i = index(token)?;
                (i, i)
            }
        };
        if start > end {
            return None;
        }
        flags[start..=end].iter_mut().for_each(|f| *f = true);
    }
    Some(flags)
}

/// The canonical spec of a set.
pub fn flags_spec(flags: &[bool]) -> String {
    if flags.iter().all(|f| !f) {
        return "none".into();
    }
    if flags.iter().all(|f| *f) {
        return "all".into();
    }
    let mut parts = Vec::new();
    let mut i = 0;
    while i < flags.len() {
        if !flags[i] {
            i += 1;
            continue;
        }
        let start = i;
        while i + 1 < flags.len() && flags[i + 1] {
            i += 1;
        }
        parts.push(if start == i {
            start.to_string()
        } else {
            format!("{start}-{i}")
        });
        i += 1;
    }
    parts.join(",")
}

// ---------- Trackers ----------

/// Whether a tracker may be contacted: HTTP(S) or UDP, and (unless private networks are
/// allowed) every address its host resolves to is public.
pub async fn tracker_allowed(raw: &str, allow_private: bool) -> bool {
    let Ok(url) = url::Url::parse(raw) else {
        return false;
    };
    if !matches!(url.scheme(), "http" | "https" | "udp") {
        return false;
    }
    let Some(host) = url.host() else {
        return false;
    };
    if allow_private {
        return true;
    }
    let port = url.port_or_known_default().unwrap_or(80);
    let addresses: Vec<IpAddr> = match host {
        url::Host::Ipv4(ip) => vec![IpAddr::V4(ip)],
        url::Host::Ipv6(ip) => vec![IpAddr::V6(ip)],
        url::Host::Domain(name) => {
            match tokio::time::timeout(
                Duration::from_secs(5),
                tokio::net::lookup_host((name.to_owned(), port)),
            )
            .await
            {
                Ok(Ok(found)) => found.map(|a| a.ip()).collect(),
                _ => Vec::new(),
            }
        }
    };
    !addresses.is_empty() && addresses.into_iter().all(crate::net::public_address)
}

/// The trackers that pass [`tracker_allowed`], in order, at most 50.
pub async fn allowed_trackers(trackers: &[String], allow_private: bool) -> Vec<String> {
    let mut checks = Vec::new();
    for t in trackers.iter().take(MAX_TRACKERS_KEPT * 2) {
        let t = t.clone();
        checks.push(async move {
            let ok = tracker_allowed(&t, allow_private).await;
            (t, ok)
        });
    }
    futures_util::future::join_all(checks)
        .await
        .into_iter()
        .filter_map(|(t, ok)| ok.then_some(t))
        .take(MAX_TRACKERS_KEPT)
        .collect()
}

/// A magnet link for a v1 info hash, its name and the given trackers.
pub fn magnet_link(info_hash: &str, name: Option<&str>, trackers: &[String]) -> String {
    let enc = |s: &str| url::form_urlencoded::byte_serialize(s.as_bytes()).collect::<String>();
    let mut out = format!("magnet:?xt=urn:btih:{info_hash}");
    if let Some(name) = name.filter(|n| !n.is_empty()) {
        out.push_str("&dn=");
        out.push_str(&enc(name));
    }
    for t in trackers {
        out.push_str("&tr=");
        out.push_str(&enc(t));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    #[test]
    fn config_from_variables() {
        let none = TorrentsConfig::from_lookup(|_| None).unwrap();
        assert_eq!(none, TorrentsConfig::default());
        let vars: HashMap<&str, &str> = HashMap::from([
            ("DAR_TORRENTS_ENABLE", "false"),
            ("DAR_TORRENTS_LISTEN_PORT", "0"),
            ("DAR_TORRENTS_BIND_ADDRESS", "127.0.0.1"),
            ("DAR_TORRENTS_BIND_INTERFACE", "wg0"),
            ("DAR_TORRENTS_ENABLE_DHT", "0"),
            ("DAR_TORRENTS_ALLOW_PRIVATE_TRACKERS", "1"),
            ("DAR_TORRENTS_MAX_ACTIVE", "2"),
            ("DAR_TORRENTS_GLOBAL_DOWN_KIB", "1024"),
        ]);
        let c = TorrentsConfig::from_lookup(|n| vars.get(n).map(|v| v.to_string())).unwrap();
        assert!(!c.enable && !c.enable_dht && c.allow_private_trackers);
        assert_eq!(c.listen_port, 0);
        assert_eq!(c.bind_address, Some("127.0.0.1".parse().unwrap()));
        assert_eq!(c.bind_interface.as_deref(), Some("wg0"));
        assert_eq!(
            (c.max_active, c.global_down_kib, c.global_up_kib),
            (2, 1024, 0)
        );
        for (k, v) in [
            ("DAR_TORRENTS_LISTEN_PORT", "70000"),
            ("DAR_TORRENTS_ENABLE", "maybe"),
            ("DAR_TORRENTS_BIND_ADDRESS", "example.com"),
            ("DAR_TORRENTS_BIND_INTERFACE", "eth0; rm"),
        ] {
            assert!(
                TorrentsConfig::from_lookup(|n| (n == k).then(|| v.to_owned())).is_err(),
                "{k}={v}"
            );
        }
    }

    #[test]
    fn specs_match_the_module() {
        assert_eq!(spec_flags("all", 3).unwrap(), vec![true; 3]);
        assert_eq!(spec_flags("", 2).unwrap(), vec![false; 2]);
        assert_eq!(
            spec_flags("1,3-4", 6).unwrap(),
            vec![false, true, false, true, true, false]
        );
        assert_eq!(
            flags_spec(&spec_flags("20-400,15,0-11", 500).unwrap()),
            "0-11,15,20-400"
        );
        assert_eq!(flags_spec(&[]), "none");
        for bad in ["5-3", "-1", "1,,2", "a", "10", "ALL"] {
            assert!(spec_flags(bad, 10).is_none(), "{bad}");
        }
    }

    #[tokio::test]
    async fn private_trackers_are_refused() {
        for blocked in [
            "http://127.0.0.1:6969/announce",
            "udp://10.0.0.1:80",
            "http://[::1]/announce",
            "http://169.254.169.254/latest",
            "http://localhost:1/announce",
            "ftp://8.8.8.8/x",
            "not a url",
        ] {
            assert!(!tracker_allowed(blocked, false).await, "{blocked}");
        }
        assert!(tracker_allowed("http://8.8.8.8/announce", false).await);
        assert!(tracker_allowed("http://127.0.0.1:6969/announce", true).await);
        assert_eq!(
            allowed_trackers(
                &["http://127.0.0.1/a".into(), "udp://1.1.1.1:6969".into()],
                false
            )
            .await,
            vec!["udp://1.1.1.1:6969".to_owned()]
        );
    }

    #[test]
    fn magnets_are_built_encoded() {
        assert_eq!(
            magnet_link("ab", Some("a b&c"), &["udp://t:1/x?y=1".into()]),
            "magnet:?xt=urn:btih:ab&dn=a+b%26c&tr=udp%3A%2F%2Ft%3A1%2Fx%3Fy%3D1"
        );
    }
}
