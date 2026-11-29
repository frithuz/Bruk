//! Release versions: `22.11.0`, `v26.13.1`, `12.0.0-rc.1`.

use std::{cmp::Ordering, fmt};

/// A `major.minor.patch` version, with an optional pre-release part, ordered as semver orders
/// them (a pre-release comes before its release). Build metadata (`+...`) is ignored.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct Version {
    pub(crate) major: u64,
    pub(crate) minor: u64,
    pub(crate) patch: u64,
    /// What follows `-` (`"rc.1"`); empty for a release.
    pub(crate) pre: String,
}

impl Version {
    /// Reads `"22.11.0"`, `"v26.13.1"` (as Node.js writes it) or `"12.0.0-rc.1"`.
    pub(crate) fn parse(text: &str) -> Option<Self> {
        let text = text.trim();
        let text = text.strip_prefix(['v', 'V']).unwrap_or(text);
        let text = text.split('+').next().unwrap_or_default();
        let (core, pre) = match text.split_once('-') {
            Some((_, "")) => return None,
            Some((core, pre)) => (core, pre),
            None => (text, ""),
        };
        let mut parts = core.split('.');
        let mut number = || {
            parts
                .next()
                .filter(|part| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit()))
                .and_then(|part| part.parse().ok())
        };
        let (major, minor, patch) = (number()?, number()?, number()?);
        if parts.next().is_some()
            || !pre
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-'))
        {
            return None;
        }
        Some(Self {
            major,
            minor,
            patch,
            pre: pre.to_owned(),
        })
    }

    pub(crate) fn is_release(&self) -> bool {
        self.pre.is_empty()
    }
}

impl Ord for Version {
    fn cmp(&self, other: &Self) -> Ordering {
        (self.major, self.minor, self.patch)
            .cmp(&(other.major, other.minor, other.patch))
            .then_with(|| match (self.pre.is_empty(), other.pre.is_empty()) {
                (true, true) => Ordering::Equal,
                (true, false) => Ordering::Greater,
                (false, true) => Ordering::Less,
                (false, false) => compare_pre(&self.pre, &other.pre),
            })
    }
}

impl PartialOrd for Version {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// Semver's pre-release order: identifier by identifier, numbers numerically and before words.
fn compare_pre(a: &str, b: &str) -> Ordering {
    let mut left = a.split('.');
    let mut right = b.split('.');
    loop {
        match (left.next(), right.next()) {
            (None, None) => return Ordering::Equal,
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(x), Some(y)) => {
                let order = match (x.parse::<u64>(), y.parse::<u64>()) {
                    (Ok(x), Ok(y)) => x.cmp(&y),
                    (Ok(_), Err(_)) => Ordering::Less,
                    (Err(_), Ok(_)) => Ordering::Greater,
                    (Err(_), Err(_)) => x.cmp(y),
                };
                if order != Ordering::Equal {
                    return order;
                }
            }
        }
    }
}

impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)?;
        if !self.pre.is_empty() {
            write!(f, "-{}", self.pre)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(text: &str) -> Version {
        Version::parse(text).unwrap()
    }

    #[test]
    fn reads_the_ways_node_and_npm_write_versions() {
        assert_eq!(v("v26.13.1").to_string(), "26.13.1");
        assert_eq!(v(" 22.11.0\n").major, 22);
        assert_eq!(v("12.0.0-rc.1").pre, "rc.1");
        assert_eq!(v("1.2.3+build.5").to_string(), "1.2.3");
        for bad in [
            "",
            "22",
            "22.1",
            "22.1.0.4",
            "v",
            "a.b.c",
            "1.2.3-",
            "1.2.3-r c",
            "-1.2.3",
        ] {
            assert!(Version::parse(bad).is_none(), "{bad:?}");
        }
    }

    #[test]
    fn orders_as_semver_does() {
        let mut versions = [
            "12.24.0",
            "12.3.0",
            "12.0.0",
            "12.0.0-rc.1",
            "12.0.0-rc.10",
            "12.0.0-rc.2",
            "12.0.0-alpha",
            "11.9.9",
        ]
        .map(v);
        versions.sort();
        let sorted: Vec<String> = versions.iter().map(ToString::to_string).collect();
        assert_eq!(
            sorted,
            [
                "11.9.9",
                "12.0.0-alpha",
                "12.0.0-rc.1",
                "12.0.0-rc.2",
                "12.0.0-rc.10",
                "12.0.0",
                "12.3.0",
                "12.24.0"
            ]
        );
        assert!(v("12.0.0").is_release());
        assert!(!v("12.0.0-rc.1").is_release());
    }
}
