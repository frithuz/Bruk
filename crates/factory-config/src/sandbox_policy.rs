//! How a project's workspace-write steps and chats answer an agent's sandbox when it asks for more
//! than the sandbox gives (BRUK-89): to reach a host on the network (Claude's sandbox asks per
//! host), or to run a command outside the sandbox altogether (a Codex escalation, which runs with
//! no sandbox at all once approved).
//!
//! The host's permission policy (`factory_modules::policy`) reads this only for workspace-write
//! sessions: read-only ones refuse both without asking anyone, and full access allows everything.
//! Whatever it says, an answer only ever allows the one request: Bruk never picks an agent's
//! "allow always" option, and never offers one.

use std::{net::Ipv6Addr, time::Duration};

use serde::{Deserialize, Serialize};
use thiserror::Error;

/// What happens to a request the policy doesn't allow outright.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SandboxRequestAnswer {
    /// Refused without asking.
    #[default]
    Deny,
    /// Someone is asked to allow it once: in the Inbox for a workflow run, in the chat for a chat.
    /// Nobody answering in time refuses it.
    Ask,
}

impl SandboxRequestAnswer {
    pub const ALL: &'static [Self] = &[Self::Deny, Self::Ask];

    pub fn label(self) -> &'static str {
        match self {
            Self::Deny => "Deny",
            Self::Ask => "Ask me",
        }
    }
}

/// How long a question waits for an answer unless the project says otherwise.
pub const DEFAULT_PROMPT_TIMEOUT_MINUTES: u32 = 10;
/// The waits Project Settings steps through, in minutes: the shortest and longest a project can
/// set, and the ones between.
pub const PROMPT_TIMEOUT_STEPS: &[u32] = &[1, 2, 5, 10, 15, 30, 60, 120];
/// The shortest and longest wait a project can set.
pub const PROMPT_TIMEOUT_MINUTES_RANGE: (u32, u32) = (1, 120);

/// A project's network and sandbox-escape policy for workspace-write sessions.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SandboxNetworkPolicy {
    /// A host the agent's sandbox asks to reach that isn't one of [`Self::trusted_hosts`].
    pub network_requests: SandboxRequestAnswer,
    /// Hosts reached without asking: a name (`registry.npmjs.org`), or every name under one
    /// (`*.githubusercontent.com`, which doesn't cover `githubusercontent.com` itself). Only
    /// requests that name their host (Claude's) can match.
    pub trusted_hosts: Vec<String>,
    /// A command the agent asks to run outside its sandbox.
    pub sandbox_escapes: SandboxRequestAnswer,
    /// How long a question waits before it's denied.
    pub prompt_timeout_minutes: u32,
}

impl Default for SandboxNetworkPolicy {
    fn default() -> Self {
        Self {
            network_requests: SandboxRequestAnswer::Deny,
            trusted_hosts: Vec::new(),
            sandbox_escapes: SandboxRequestAnswer::Deny,
            prompt_timeout_minutes: DEFAULT_PROMPT_TIMEOUT_MINUTES,
        }
    }
}

/// Why a trusted host wasn't added.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum TrustedHostError {
    #[error("type a host name, like registry.npmjs.org or *.example.com")]
    Empty,
    #[error(
        "\u{201c}{0}\u{201d} isn't a host name: use a name like registry.npmjs.org or *.example.com, without a scheme, path or port"
    )]
    Invalid(String),
    #[error("{0} is trusted already")]
    Duplicate(String),
}

impl SandboxNetworkPolicy {
    /// Whether `host`, as an agent names it (maybe with a port, a trailing dot or capitals), is
    /// one of the trusted hosts.
    pub fn trusts_host(&self, host: &str) -> bool {
        let Some(host) = normalize_host(host) else {
            return false;
        };
        self.trusted_hosts
            .iter()
            .any(|entry| host_matches(entry, &host))
    }

    /// Adds a trusted host, as typed, and returns it as it's kept (lowercase, without a trailing
    /// dot).
    pub fn add_trusted_host(&mut self, entry: &str) -> Result<String, TrustedHostError> {
        let entry = normalize_entry(entry)?;
        if self.trusted_hosts.contains(&entry) {
            return Err(TrustedHostError::Duplicate(entry));
        }
        self.trusted_hosts.push(entry.clone());
        Ok(entry)
    }

    /// Removes a trusted host; false when it isn't one.
    pub fn remove_trusted_host(&mut self, entry: &str) -> bool {
        let before = self.trusted_hosts.len();
        self.trusted_hosts.retain(|host| host != entry);
        self.trusted_hosts.len() != before
    }

    /// How long a question waits for an answer.
    pub fn prompt_timeout(&self) -> Duration {
        let (min, max) = PROMPT_TIMEOUT_MINUTES_RANGE;
        Duration::from_secs(u64::from(self.prompt_timeout_minutes.clamp(min, max)) * 60)
    }

    /// Moves the wait to the next longer (`longer`) or shorter one of [`PROMPT_TIMEOUT_STEPS`],
    /// staying put at either end.
    pub fn step_prompt_timeout(&mut self, longer: bool) {
        let current = self.prompt_timeout_minutes;
        let next = if longer {
            PROMPT_TIMEOUT_STEPS.iter().copied().find(|&m| m > current)
        } else {
            PROMPT_TIMEOUT_STEPS
                .iter()
                .rev()
                .copied()
                .find(|&m| m < current)
        };
        if let Some(next) = next {
            self.prompt_timeout_minutes = next;
        }
    }

    /// Whether some request could be put to someone.
    pub fn asks(&self) -> bool {
        self.network_requests == SandboxRequestAnswer::Ask
            || self.sandbox_escapes == SandboxRequestAnswer::Ask
    }
}

/// A host as an agent names it, the way trusted hosts are compared: lowercase, without
/// surrounding space, a trailing dot, an IPv6 address's brackets or a port. `None` when nothing
/// is left.
pub fn normalize_host(host: &str) -> Option<String> {
    let host = host.trim().to_ascii_lowercase();
    let host = if let Some(rest) = host.strip_prefix('[') {
        // `[::1]` or `[::1]:8080`
        rest.split_once(']')
            .map_or(rest, |(inside, _)| inside)
            .to_owned()
    } else {
        match host.rsplit_once(':') {
            // One colon followed by digits is a port; more colons make an IPv6 address.
            Some((name, port))
                if !name.contains(':')
                    && !port.is_empty()
                    && port.bytes().all(|b| b.is_ascii_digit()) =>
            {
                name.to_owned()
            }
            _ => host,
        }
    };
    let host = host.trim_end_matches('.');
    (!host.is_empty()).then(|| host.to_owned())
}

/// A trusted host as typed, checked and normalized.
fn normalize_entry(entry: &str) -> Result<String, TrustedHostError> {
    let trimmed = entry.trim();
    if trimmed.is_empty() {
        return Err(TrustedHostError::Empty);
    }
    let invalid = || TrustedHostError::Invalid(trimmed.to_owned());
    let lower = trimmed.to_ascii_lowercase();
    let lower = lower.trim_end_matches('.');
    if lower.contains(':') {
        let address = lower.trim_start_matches('[').trim_end_matches(']');
        return address
            .parse::<Ipv6Addr>()
            .map(|_| address.to_owned())
            .map_err(|_| invalid());
    }
    let (wildcard, name) = match lower.strip_prefix("*.") {
        Some(name) => (true, name),
        None => (false, lower),
    };
    let labels: Vec<&str> = name.split('.').collect();
    let valid_label = |label: &&str| {
        !label.is_empty()
            && label.len() <= 63
            && !label.starts_with('-')
            && !label.ends_with('-')
            && label
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    };
    // A wildcard needs a domain with a dot in it, so `*.com` can't trust a whole top-level domain.
    if name.is_empty() || !labels.iter().all(valid_label) || (wildcard && labels.len() < 2) {
        return Err(invalid());
    }
    Ok(if wildcard {
        format!("*.{name}")
    } else {
        name.to_owned()
    })
}

/// Whether the normalized `host` matches the trusted `entry`.
fn host_matches(entry: &str, host: &str) -> bool {
    match entry.strip_prefix("*.") {
        Some(domain) => host
            .strip_suffix(domain)
            .is_some_and(|sub| sub.len() > 1 && sub.ends_with('.')),
        None => entry == host,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn policy(hosts: &[&str]) -> SandboxNetworkPolicy {
        let mut policy = SandboxNetworkPolicy::default();
        for host in hosts {
            policy.add_trusted_host(host).unwrap();
        }
        policy
    }

    #[test]
    fn the_default_denies_everything_and_trusts_no_host() {
        let policy = SandboxNetworkPolicy::default();
        assert_eq!(policy.network_requests, SandboxRequestAnswer::Deny);
        assert_eq!(policy.sandbox_escapes, SandboxRequestAnswer::Deny);
        assert!(policy.trusted_hosts.is_empty());
        assert!(!policy.asks());
        assert!(!policy.trusts_host("registry.npmjs.org"));
        assert_eq!(policy.prompt_timeout(), Duration::from_secs(600));
    }

    #[test]
    fn trusted_hosts_match_names_and_subdomains_only() {
        let policy = policy(&["Registry.NPMJS.org.", "*.githubusercontent.com", "10.0.0.5"]);
        assert_eq!(
            policy.trusted_hosts,
            ["registry.npmjs.org", "*.githubusercontent.com", "10.0.0.5"]
        );
        for host in [
            "registry.npmjs.org",
            "REGISTRY.npmjs.org",
            "registry.npmjs.org.",
            "registry.npmjs.org:443",
            " registry.npmjs.org ",
            "raw.githubusercontent.com",
            "a.b.githubusercontent.com:8443",
            "10.0.0.5:22",
        ] {
            assert!(policy.trusts_host(host), "{host}");
        }
        for host in [
            "npmjs.org",
            "evil-registry.npmjs.org",
            "registry.npmjs.org.evil.com",
            "githubusercontent.com",
            "evilgithubusercontent.com",
            "10.0.0.50",
            "",
            " ",
        ] {
            assert!(!policy.trusts_host(host), "{host}");
        }
    }

    #[test]
    fn ipv6_hosts_match_with_or_without_brackets_and_ports() {
        let policy = policy(&["[::1]"]);
        assert_eq!(policy.trusted_hosts, ["::1"]);
        assert!(policy.trusts_host("::1"));
        assert!(policy.trusts_host("[::1]:8080"));
        assert!(!policy.trusts_host("::2"));
        assert_eq!(normalize_host("[fe80::1]").as_deref(), Some("fe80::1"));
    }

    #[test]
    fn entries_that_arent_host_names_are_refused() {
        let mut policy = SandboxNetworkPolicy::default();
        for entry in [
            "https://example.com",
            "example.com/path",
            "example.com:443",
            "*",
            "*.com",
            "exa mple.com",
            "-example.com",
            "*.*.example.com",
            "example..com",
        ] {
            assert!(
                matches!(
                    policy.add_trusted_host(entry),
                    Err(TrustedHostError::Invalid(_))
                ),
                "{entry}"
            );
        }
        assert_eq!(policy.add_trusted_host("  "), Err(TrustedHostError::Empty));
        policy.add_trusted_host("example.com").unwrap();
        assert_eq!(
            policy.add_trusted_host("EXAMPLE.com"),
            Err(TrustedHostError::Duplicate("example.com".to_owned()))
        );
        assert!(policy.remove_trusted_host("example.com"));
        assert!(!policy.remove_trusted_host("example.com"));
    }

    #[test]
    fn the_wait_steps_through_its_presets_and_stays_in_range() {
        let mut policy = SandboxNetworkPolicy::default();
        policy.step_prompt_timeout(true);
        assert_eq!(policy.prompt_timeout_minutes, 15);
        for _ in 0..10 {
            policy.step_prompt_timeout(true);
        }
        assert_eq!(policy.prompt_timeout_minutes, 120);
        for _ in 0..10 {
            policy.step_prompt_timeout(false);
        }
        assert_eq!(policy.prompt_timeout_minutes, 1);
        // A wait saved between the presets steps to the next one either way.
        policy.prompt_timeout_minutes = 7;
        policy.step_prompt_timeout(false);
        assert_eq!(policy.prompt_timeout_minutes, 5);
        policy.prompt_timeout_minutes = 0;
        assert_eq!(policy.prompt_timeout(), Duration::from_secs(60));
        policy.prompt_timeout_minutes = 1_000;
        assert_eq!(policy.prompt_timeout(), Duration::from_secs(7_200));
    }

    #[test]
    fn policies_saved_without_some_fields_load_with_their_defaults() {
        let policy: SandboxNetworkPolicy =
            serde_json::from_value(serde_json::json!({ "network_requests": "ask" })).unwrap();
        assert_eq!(policy.network_requests, SandboxRequestAnswer::Ask);
        assert_eq!(policy.sandbox_escapes, SandboxRequestAnswer::Deny);
        assert_eq!(
            policy.prompt_timeout_minutes,
            DEFAULT_PROMPT_TIMEOUT_MINUTES
        );
        assert!(policy.asks());
    }
}
