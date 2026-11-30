//! API version strings for URI-path versioning.
//!
//! The served version is part of the path (`/v1/orders`, `/v2beta1/orders`).
//! The catalog stores the raw string and derives ordering from it.

use std::cmp::Ordering;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Stability {
    Alpha,
    Beta,
    Rc,
    Stable,
}

impl Stability {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Alpha => "alpha",
            Self::Beta => "beta",
            Self::Rc => "rc",
            Self::Stable => "stable",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ApiVersion {
    pub major: u32,
    pub stability: Stability,
    pub ordinal: Option<u32>,
}

impl ApiVersion {
    pub fn parse(raw: &str) -> Result<Self, String> {
        let raw = raw.trim();
        let rest = raw.strip_prefix('v').ok_or_else(|| {
            format!("`{raw}` must start with `v` (for example `v1` or `v2beta1`)")
        })?;

        let major_end = rest
            .find(|ch: char| !ch.is_ascii_digit())
            .unwrap_or(rest.len());
        let major_str = &rest[..major_end];
        if major_str.is_empty() {
            return Err(format!("`{raw}` needs a major version after `v`"));
        }
        if major_str.len() > 1 && major_str.starts_with('0') {
            return Err(format!("`{raw}` has a leading zero in its major version"));
        }
        let major: u32 = major_str
            .parse()
            .map_err(|_| format!("`{raw}` has an invalid major version"))?;

        let suffix = &rest[major_end..];
        if suffix.is_empty() {
            return Ok(Self {
                major,
                stability: Stability::Stable,
                ordinal: None,
            });
        }

        let (stability, ordinal) = parse_stability_suffix(raw, suffix)?;
        Ok(Self {
            major,
            stability,
            ordinal: Some(ordinal),
        })
    }

    pub fn canonical(self) -> String {
        match self.stability {
            Stability::Stable => format!("v{}", self.major),
            Stability::Alpha => format!("v{}alpha{}", self.major, self.ordinal.unwrap_or(1)),
            Stability::Beta => format!("v{}beta{}", self.major, self.ordinal.unwrap_or(1)),
            Stability::Rc => format!("v{}rc{}", self.major, self.ordinal.unwrap_or(1)),
        }
    }

    pub fn is_prerelease(self) -> bool {
        self.stability != Stability::Stable
    }

    /// Accept a Kubernetes-style version or a semver pre-release such as
    /// `2.0.0-beta.1`, returning the canonical URI form.
    pub fn normalize(raw: &str) -> Option<String> {
        if let Ok(version) = Self::parse(raw) {
            return Some(version.canonical());
        }

        let raw = raw.trim();
        let (base, pre) = match raw.split_once('-') {
            Some((base, pre)) => (base, Some(pre)),
            None => (raw, None),
        };
        let mut parts = base.split('.');
        let major: u32 = parts.next()?.parse().ok()?;
        // Accept `1`, `1.2`, and `1.2.3`; ignore minor/patch for the URI.
        for part in parts {
            if part.parse::<u32>().is_err() {
                return None;
            }
        }

        let Some(pre) = pre else {
            return Some(format!("v{major}"));
        };
        let mut pre_parts = pre.split('.');
        let label = pre_parts.next()?;
        let stability = match label {
            "alpha" => Stability::Alpha,
            "beta" => Stability::Beta,
            "rc" => Stability::Rc,
            _ => return None,
        };
        let ordinal: u32 = pre_parts.next()?.parse().ok()?;
        if ordinal == 0 || pre_parts.next().is_some() {
            return None;
        }
        Some(
            Self {
                major,
                stability,
                ordinal: Some(ordinal),
            }
            .canonical(),
        )
    }
}

fn parse_stability_suffix(raw: &str, suffix: &str) -> Result<(Stability, u32), String> {
    let (stability, digits) = if let Some(digits) = suffix.strip_prefix("alpha") {
        (Stability::Alpha, digits)
    } else if let Some(digits) = suffix.strip_prefix("beta") {
        (Stability::Beta, digits)
    } else if let Some(digits) = suffix.strip_prefix("rc") {
        (Stability::Rc, digits)
    } else {
        return Err(format!(
            "`{raw}` has an unknown stability suffix; use alpha, beta, or rc with an ordinal"
        ));
    };

    if digits.is_empty() || !digits.chars().all(|ch| ch.is_ascii_digit()) {
        return Err(format!(
            "`{raw}` needs a numeric ordinal after the stability"
        ));
    }
    if digits.len() > 1 && digits.starts_with('0') {
        return Err(format!("`{raw}` has a leading zero in its ordinal"));
    }
    let ordinal: u32 = digits
        .parse()
        .map_err(|_| format!("`{raw}` has an invalid ordinal"))?;
    if ordinal == 0 {
        return Err(format!("`{raw}` must use an ordinal of 1 or greater"));
    }
    Ok((stability, ordinal))
}

impl Ord for ApiVersion {
    fn cmp(&self, other: &Self) -> Ordering {
        self.major
            .cmp(&other.major)
            .then_with(|| self.stability.cmp(&other.stability))
            .then_with(|| self.ordinal.unwrap_or(0).cmp(&other.ordinal.unwrap_or(0)))
    }
}

impl PartialOrd for ApiVersion {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_stable_and_prerelease_versions() {
        assert_eq!(
            ApiVersion::parse("v1").unwrap(),
            ApiVersion {
                major: 1,
                stability: Stability::Stable,
                ordinal: None
            }
        );
        let beta = ApiVersion::parse("v2beta3").unwrap();
        assert_eq!(beta.major, 2);
        assert_eq!(beta.stability, Stability::Beta);
        assert_eq!(beta.ordinal, Some(3));
        assert!(beta.is_prerelease());
        assert_eq!(beta.canonical(), "v2beta3");
    }

    #[test]
    fn rejects_malformed_versions() {
        for raw in [
            "", "1", "v", "vX", "v1beta", "v1beta0", "v1beta01", "v01", "v1gamma1",
        ] {
            assert!(ApiVersion::parse(raw).is_err(), "{raw} should be rejected");
        }
    }

    #[test]
    fn orders_stability_then_ordinal() {
        let mut versions = ["v1", "v1alpha1", "v1beta2", "v1beta1", "v2alpha1", "v2"]
            .iter()
            .map(|raw| ApiVersion::parse(raw).unwrap())
            .collect::<Vec<_>>();
        versions.sort();
        assert_eq!(
            versions
                .iter()
                .map(|version| version.canonical())
                .collect::<Vec<_>>(),
            ["v1alpha1", "v1beta1", "v1beta2", "v1", "v2alpha1", "v2"]
        );
    }

    #[test]
    fn normalizes_semver_prereleases() {
        assert_eq!(
            ApiVersion::normalize("2.0.0-beta.1").as_deref(),
            Some("v2beta1")
        );
        assert_eq!(ApiVersion::normalize("1.4.2").as_deref(), Some("v1"));
        assert_eq!(ApiVersion::normalize("v1beta2").as_deref(), Some("v1beta2"));
        assert_eq!(ApiVersion::normalize("not-a-version"), None);
    }
}
