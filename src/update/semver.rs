//! Minimal SemVer 2.0.0 parser and comparator (replaces the `semver` crate).

use std::cmp::Ordering;
use std::fmt;

#[derive(Debug, Clone, Eq, PartialEq)]
enum PreId {
    Numeric(u64),
    Alpha(String),
}

impl Ord for PreId {
    fn cmp(&self, other: &Self) -> Ordering {
        match (self, other) {
            (PreId::Numeric(a), PreId::Numeric(b)) => a.cmp(b),
            // SemVer 2.0.0 §11.4.3: numeric identifiers always have lower precedence than non-numeric.
            (PreId::Numeric(_), PreId::Alpha(_)) => Ordering::Less,
            (PreId::Alpha(_), PreId::Numeric(_)) => Ordering::Greater,
            (PreId::Alpha(a), PreId::Alpha(b)) => a.cmp(b),
        }
    }
}

impl PartialOrd for PreId {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// A parsed Semantic Versioning 2.0.0 version (`MAJOR.MINOR.PATCH[-PRE][+BUILD]`).
/// Build metadata is parsed and validated but ignored for equality and ordering.
#[derive(Debug, Clone)]
pub(crate) struct Version {
    pub major: u64,
    pub minor: u64,
    pub patch: u64,
    pre: Vec<PreId>,
}

impl Version {
    pub(crate) fn parse(input: &str) -> Result<Self, String> {
        let (without_build, build) = match input.split_once('+') {
            Some((left, b)) => (left, Some(b)),
            None => (input, None),
        };
        if let Some(b) = build {
            validate_build_metadata(b)?;
        }

        let (core, pre_str) = match without_build.split_once('-') {
            Some((c, p)) => (c, Some(p)),
            None => (without_build, None),
        };

        let mut nums = core.split('.');
        let major = parse_core_num(nums.next().ok_or("missing major version")?)?;
        let minor = parse_core_num(nums.next().ok_or("missing minor version")?)?;
        let patch = parse_core_num(nums.next().ok_or("missing patch version")?)?;
        if nums.next().is_some() {
            return Err("too many numeric version components".to_string());
        }

        let mut pre = Vec::new();
        if let Some(p) = pre_str {
            if p.is_empty() {
                return Err("empty pre-release".to_string());
            }
            for part in p.split('.') {
                if part.is_empty() {
                    return Err("empty pre-release identifier".to_string());
                }
                if !part.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
                    return Err(format!("invalid pre-release identifier '{part}'"));
                }
                if part.bytes().all(|b| b.is_ascii_digit()) {
                    if part.len() > 1 && part.starts_with('0') {
                        return Err(format!("leading zero in numeric pre-release '{part}'"));
                    }
                    let n = part
                        .parse::<u64>()
                        .map_err(|_| format!("pre-release integer overflow '{part}'"))?;
                    pre.push(PreId::Numeric(n));
                } else {
                    pre.push(PreId::Alpha(part.to_string()));
                }
            }
        }

        Ok(Self {
            major,
            minor,
            patch,
            pre,
        })
    }
}

fn parse_core_num(part: &str) -> Result<u64, String> {
    if part.is_empty() || !part.bytes().all(|b| b.is_ascii_digit()) {
        return Err(format!("invalid numeric component '{part}'"));
    }
    if part.len() > 1 && part.starts_with('0') {
        return Err(format!("leading zero in version component '{part}'"));
    }
    part.parse::<u64>()
        .map_err(|_| format!("version component overflow '{part}'"))
}

fn validate_build_metadata(b: &str) -> Result<(), String> {
    if b.is_empty() {
        return Err("empty build metadata".to_string());
    }
    for part in b.split('.') {
        if part.is_empty() || !part.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-') {
            return Err(format!("invalid build metadata '{part}'"));
        }
    }
    Ok(())
}

impl PartialEq for Version {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other) == Ordering::Equal
    }
}

impl Eq for Version {}

impl Ord for Version {
    fn cmp(&self, other: &Self) -> Ordering {
        (self.major, self.minor, self.patch)
            .cmp(&(other.major, other.minor, other.patch))
            .then_with(|| match (self.pre.is_empty(), other.pre.is_empty()) {
                (true, true) => Ordering::Equal,
                // Release > pre-release.
                (true, false) => Ordering::Greater,
                (false, true) => Ordering::Less,
                (false, false) => self.pre.cmp(&other.pre),
            })
    }
}

impl PartialOrd for Version {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)?;
        if !self.pre.is_empty() {
            f.write_str("-")?;
            for (i, id) in self.pre.iter().enumerate() {
                if i > 0 {
                    f.write_str(".")?;
                }
                match id {
                    PreId::Numeric(n) => write!(f, "{n}")?,
                    PreId::Alpha(s) => f.write_str(s)?,
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::Version;

    #[test]
    fn semver_precedence_and_validation() {
        let ordered = [
            "0.1.0",
            "1.0.0-alpha",
            "1.0.0-alpha.1",
            "1.0.0-alpha.beta",
            "1.0.0-beta",
            "1.0.0-beta.2",
            "1.0.0-beta.11",
            "1.0.0-rc.1",
            "1.0.0",
            "1.0.1",
            "1.2.0",
            "2.0.0",
        ];
        for pair in ordered.windows(2) {
            let a = Version::parse(pair[0]).unwrap();
            let b = Version::parse(pair[1]).unwrap();
            assert!(a < b, "expected {} < {}", pair[0], pair[1]);
        }
        assert_eq!(
            Version::parse("1.2.3+build.1").unwrap(),
            Version::parse("1.2.3+build.2").unwrap()
        );
        assert!(Version::parse("1.2").is_err());
        assert!(Version::parse("01.2.3").is_err());
        assert!(Version::parse("1.2.3-").is_err());
        assert!(Version::parse("1.2.3+").is_err());
    }
}
