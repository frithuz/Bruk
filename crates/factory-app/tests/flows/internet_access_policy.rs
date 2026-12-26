//! Bruk's Internet Access Policy, `assets/InternetAccessPolicy.plist`, which packaging copies into
//! `Bruk.app/Contents/Resources` for Little Snitch to show: it has to name every host Bruk itself
//! reaches (each built-in module's network capability and the updater's), say why and what denying
//! it costs, and name no host that nothing reaches any more.
//!
//! The file is an XML property list in a fixed shape, so a small scan reads it; `plutil -lint`
//! (`scripts/add-internet-access-policy.sh`) checks it's a valid property list.

use std::collections::BTreeSet;

use factory_module_api::Capability;

const POLICY: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../assets/InternetAccessPolicy.plist"
));

/// The words every entry's `DenyConsequences` starts with, as Little Snitch's guidelines ask.
const DENY_PREFIX: &str = "If you deny these connections";

/// One of the policy's `Connections`.
#[derive(Debug, Default)]
struct Connection {
    hosts: Vec<String>,
    port: Option<String>,
    protocol: Option<String>,
    purpose: Option<String>,
    deny_consequences: Option<String>,
}

/// A value in the policy: a string, an array of strings, or anything else (`<false/>`).
enum Value {
    String(String),
    Strings(Vec<String>),
    Other,
}

fn unescape(text: &str) -> String {
    text.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&apos;", "'")
        .replace("&quot;", "\"")
        .replace("&amp;", "&")
}

/// The text between `open` and the next `close` in `text`, and what follows `close`.
fn between<'a>(text: &'a str, open: &str, close: &str) -> Option<(&'a str, &'a str)> {
    let start = text.find(open)? + open.len();
    let len = text[start..].find(close)?;
    Some((
        &text[start..start + len],
        &text[start + len + close.len()..],
    ))
}

/// The value that starts `text`, and what follows it.
fn value(text: &str) -> (Value, &str) {
    let text = text.trim_start();
    if text.starts_with("<string>") {
        let (inner, rest) = between(text, "<string>", "</string>").expect("an unclosed <string>");
        (Value::String(unescape(inner)), rest)
    } else if text.starts_with("<array>") {
        let (mut inner, rest) = between(text, "<array>", "</array>").expect("an unclosed <array>");
        let mut strings = Vec::new();
        while let Some((string, after)) = between(inner, "<string>", "</string>") {
            strings.push(unescape(string));
            inner = after;
        }
        (Value::Strings(strings), rest)
    } else {
        let end = text.find('>').map_or(text.len(), |at| at + 1);
        (Value::Other, &text[end..])
    }
}

fn string(value: Value, key: &str) -> String {
    match value {
        Value::String(text) => text,
        _ => panic!("the policy's {key} isn't a string"),
    }
}

fn connections() -> Vec<Connection> {
    let (_, rest) = between(POLICY, "<key>Connections</key>", "<array>")
        .expect("the policy has no Connections array");
    let (array, _) = rest
        .rsplit_once("</array>")
        .expect("the Connections array isn't closed");
    let mut connections = Vec::new();
    let mut remaining = array;
    while let Some(start) = remaining.find("<dict>") {
        let body = &remaining[start + "<dict>".len()..];
        let end = body.find("</dict>").expect("an unclosed <dict>");
        let mut entry = Connection::default();
        let mut fields = &body[..end];
        while let Some((key, after)) = between(fields, "<key>", "</key>") {
            let (parsed, rest) = value(after);
            match key {
                "Host" => {
                    entry.hosts = match parsed {
                        Value::String(host) => vec![host],
                        Value::Strings(hosts) => hosts,
                        Value::Other => panic!("a Host is neither a string nor an array"),
                    }
                }
                "Port" => entry.port = Some(string(parsed, key)),
                "NetworkProtocol" => entry.protocol = Some(string(parsed, key)),
                "Purpose" => entry.purpose = Some(string(parsed, key)),
                "DenyConsequences" => entry.deny_consequences = Some(string(parsed, key)),
                _ => {}
            }
            fields = rest;
        }
        connections.push(entry);
        remaining = &body[end + "</dict>".len()..];
    }
    connections
}

/// The hosts Bruk reaches itself, lowercased, and whether a built-in module may reach any host.
fn reached_hosts() -> (BTreeSet<String>, bool) {
    let mut hosts = BTreeSet::new();
    let mut any_host = false;
    for module in factory_modules::builtin_modules() {
        for capability in module.manifest().capabilities {
            if let Capability::Network { hosts: named } = capability {
                any_host |= named.is_empty();
                hosts.extend(named.iter().map(|host| host.to_ascii_lowercase()));
            }
        }
    }
    hosts.extend(
        factory_updater::NETWORK_HOSTS
            .iter()
            .map(|host| host.to_ascii_lowercase()),
    );
    (hosts, any_host)
}

/// Whether the policy host `pattern` covers `host`: the same host, or a domain pattern
/// (`*.example.com`, `=*.example.com`) that `host` is in.
fn covers(pattern: &str, host: &str) -> bool {
    match pattern
        .strip_prefix("=*.")
        .or_else(|| pattern.strip_prefix("*."))
    {
        Some(domain) => host == domain || host.ends_with(&format!(".{domain}")),
        None => pattern == host,
    }
}

fn policy_hosts(connections: &[Connection]) -> Vec<&str> {
    connections
        .iter()
        .flat_map(|entry| entry.hosts.iter().map(String::as_str))
        .collect()
}

#[test]
fn the_policy_describes_bruk() {
    for key in ["DeveloperName", "Website", "ApplicationDescription"] {
        let (_, after) = between(POLICY, &format!("<key>{key}</key>"), "")
            .unwrap_or_else(|| panic!("the policy has no {key}"));
        let text = string(value(after).0, key);
        assert!(!text.trim().is_empty(), "the policy's {key} is empty");
    }
}

#[test]
fn the_policy_names_every_host_bruk_reaches() {
    let connections = connections();
    let named = policy_hosts(&connections);
    let (reached, any_host) = reached_hosts();
    assert!(!reached.is_empty());

    let missing: Vec<&String> = reached
        .iter()
        .filter(|host| !named.iter().any(|pattern| covers(pattern, host)))
        .collect();
    assert!(
        missing.is_empty(),
        "assets/InternetAccessPolicy.plist names no entry for {missing:?}"
    );
    if any_host {
        assert!(
            named.contains(&"*"),
            "a built-in module may reach any host, so the policy needs a `*` entry"
        );
    }
}

#[test]
fn the_policy_names_no_host_bruk_no_longer_reaches() {
    let connections = connections();
    let (reached, _) = reached_hosts();
    let stale: Vec<&str> = policy_hosts(&connections)
        .into_iter()
        .filter(|&pattern| pattern != "*")
        .filter(|pattern| !reached.iter().any(|host| covers(pattern, host)))
        .collect();
    assert!(
        stale.is_empty(),
        "assets/InternetAccessPolicy.plist names {stale:?}, which nothing in Bruk reaches"
    );
}

#[test]
fn every_entry_says_why_and_what_denying_it_costs() {
    let connections = connections();
    assert!(!connections.is_empty());
    for entry in &connections {
        assert!(!entry.hosts.is_empty(), "an entry names no Host: {entry:?}");
        assert!(
            entry
                .purpose
                .as_deref()
                .is_some_and(|purpose| !purpose.trim().is_empty()),
            "an entry has no Purpose: {entry:?}"
        );
        assert!(
            entry
                .deny_consequences
                .as_deref()
                .is_some_and(|text| text.starts_with(DENY_PREFIX)),
            "an entry's DenyConsequences doesn't start with {DENY_PREFIX:?}: {entry:?}"
        );
        assert_eq!(entry.port.as_deref(), Some("443"), "{entry:?}");
        assert_eq!(entry.protocol.as_deref(), Some("TCP"), "{entry:?}");
    }
}

#[test]
fn every_host_is_a_bare_lowercase_name() {
    for host in policy_hosts(&connections()) {
        assert_eq!(host, host.to_ascii_lowercase(), "{host} isn't lowercase");
        assert!(
            !host.contains("://") && !host.contains(':') && !host.contains('/'),
            "{host} has a scheme, a port or a path"
        );
        assert!(!host.trim().is_empty() && host.trim() == host, "{host:?}");
    }
}

#[test]
fn domain_patterns_cover_the_domain_and_its_hosts() {
    assert!(covers("github.com", "github.com"));
    assert!(!covers("github.com", "api.github.com"));
    assert!(covers("*.github.com", "api.github.com"));
    assert!(covers("=*.github.com", "github.com"));
    assert!(!covers("*.github.com", "notgithub.com"));
}
