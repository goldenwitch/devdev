//! Host identification for repository forges.
//!
//! A `RepoHostId` pairs a forge family ([`RepoHostKind`]) with the
//! base URL of a specific instance. It is the routing key used by the
//! daemon's host registry to dispatch agent tool calls and watch-repo
//! event polling to the correct adapter implementation.
//!
//! Classification rules, in order:
//! 1. A host that was explicitly registered (see
//!    [`RepoHostId::resolve_browse_host`]) resolves to its registered
//!    id. Explicit configuration always wins over the rules below.
//! 2. `github.com` → [`RepoHostKind::GitHub`] with API base
//!    `https://api.github.com`.
//! 3. `*.ghe.com` (GitHub Enterprise Cloud with data residency) →
//!    [`RepoHostKind::GitHub`] with API base `https://api.<host>`.
//! 4. `dev.azure.com` and `*.visualstudio.com` →
//!    [`RepoHostKind::AzureDevOps`].
//! 5. Anything else → unclassified. A GitHub Enterprise Server
//!    install on its own domain (`code.acme.internal`) is only known
//!    once it is registered; a hostname that merely starts with
//!    `ghe.` or `github.` is not treated as GitHub.

use serde::{Deserialize, Serialize};

/// Family of repository forge.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RepoHostKind {
    /// GitHub.com or a GitHub Enterprise Server instance. Both speak
    /// the same REST surface; only the API base URL differs.
    GitHub,
    /// Azure DevOps Services (`dev.azure.com`) or a legacy
    /// Visual Studio Team Services host.
    AzureDevOps,
}

/// Stable identifier for a forge instance: a kind + the canonical
/// API base URL. Used as a `HashMap` key in the daemon registry and
/// embedded in ledger entries / `PrRef` values.
///
/// Constructed via [`RepoHostId::github_com`], [`RepoHostId::ghe`],
/// [`RepoHostId::ghe_com`] or [`RepoHostId::azure_devops`]; or via
/// [`RepoHostId::resolve_browse_host`] / [`RepoHostId::from_browse_host`]
/// for URL-driven dispatch.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct RepoHostId {
    pub kind: RepoHostKind,
    /// API base URL **without** trailing slash, e.g.
    /// `https://api.github.com` or `https://ghe.example.com/api/v3` or
    /// `https://dev.azure.com`.
    pub api_base: String,
    /// Browse-URL host, e.g. `github.com`, `ghe.example.com`,
    /// `dev.azure.com`. Used for ledger keys and human display.
    pub host: String,
}

impl RepoHostId {
    /// `https://api.github.com` against `github.com`.
    pub fn github_com() -> Self {
        Self {
            kind: RepoHostKind::GitHub,
            api_base: "https://api.github.com".to_string(),
            host: "github.com".to_string(),
        }
    }

    /// GitHub Enterprise Server instance hosted at `host` (e.g.
    /// `ghe.example.com`). API base is `https://<host>/api/v3`.
    pub fn ghe(host: impl Into<String>) -> Self {
        let host = host.into();
        let api_base = format!("https://{host}/api/v3");
        Self {
            kind: RepoHostKind::GitHub,
            api_base,
            host,
        }
    }

    /// Azure DevOps Services. The API base is the same for every org
    /// (`https://dev.azure.com`); per-org routing happens in the URL
    /// path, not the host.
    pub fn azure_devops() -> Self {
        Self {
            kind: RepoHostKind::AzureDevOps,
            api_base: "https://dev.azure.com".to_string(),
            host: "dev.azure.com".to_string(),
        }
    }

    /// Stable string key suitable for use in the idempotency ledger
    /// or any other deduplication store. Format: `<kind>:<host>`.
    pub fn ledger_key(&self) -> String {
        let kind = match self.kind {
            RepoHostKind::GitHub => "github",
            RepoHostKind::AzureDevOps => "ado",
        };
        format!("{kind}:{}", self.host)
    }

    /// GitHub Enterprise Cloud with data residency, hosted at
    /// `<subdomain>.ghe.com`. API base is `https://api.<host>`.
    pub fn ghe_com(host: impl Into<String>) -> Self {
        let host = host.into();
        let api_base = format!("https://api.{host}");
        Self {
            kind: RepoHostKind::GitHub,
            api_base,
            host,
        }
    }

    /// Classification of a *browse* URL host (the `host` portion of a
    /// URL like `https://github.com/owner/repo`) by well-known
    /// hostname patterns only.
    ///
    /// Returns `None` when the host doesn't match a known pattern,
    /// including self-hosted GitHub Enterprise Server installs. Use
    /// [`RepoHostId::resolve_browse_host`] to let explicitly
    /// registered hosts take part.
    pub fn classify_host(host: &str) -> Option<RepoHostKind> {
        let host = host.to_ascii_lowercase();
        if host == "github.com" || host == "www.github.com" || is_ghe_com(&host) {
            return Some(RepoHostKind::GitHub);
        }
        if host == "dev.azure.com" || host.ends_with(".visualstudio.com") {
            return Some(RepoHostKind::AzureDevOps);
        }
        None
    }

    /// Build a [`RepoHostId`] from a browse-URL host string using the
    /// well-known patterns of [`RepoHostId::classify_host`]. Returns
    /// `None` when classification fails.
    pub fn from_browse_host(host: &str) -> Option<Self> {
        match Self::classify_host(host)? {
            RepoHostKind::GitHub => {
                if host.eq_ignore_ascii_case("github.com")
                    || host.eq_ignore_ascii_case("www.github.com")
                {
                    Some(Self::github_com())
                } else {
                    Some(Self::ghe_com(host.to_ascii_lowercase()))
                }
            }
            RepoHostKind::AzureDevOps => Some(Self::azure_devops()),
        }
    }

    /// Resolve a browse-URL host, consulting `registered` before any
    /// hostname pattern: if a registered id's `host` matches
    /// (case-insensitively), that id is returned as-is. Otherwise
    /// falls back to [`RepoHostId::from_browse_host`].
    pub fn resolve_browse_host<'a>(
        host: &str,
        registered: impl IntoIterator<Item = &'a RepoHostId>,
    ) -> Option<Self> {
        registered
            .into_iter()
            .find(|id| id.host.eq_ignore_ascii_case(host))
            .cloned()
            .or_else(|| Self::from_browse_host(host))
    }
}

/// `<subdomain>.ghe.com`, the GitHub Enterprise Cloud data-residency
/// domain. Expects a lower-cased host.
fn is_ghe_com(host: &str) -> bool {
    host.strip_suffix(".ghe.com")
        .is_some_and(|sub| !sub.is_empty() && !sub.contains('.'))
}

impl std::fmt::Display for RepoHostId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.ledger_key())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classify_github_com() {
        assert_eq!(
            RepoHostId::classify_host("github.com"),
            Some(RepoHostKind::GitHub)
        );
        assert_eq!(
            RepoHostId::classify_host("GitHub.com"),
            Some(RepoHostKind::GitHub)
        );
    }

    #[test]
    fn classify_ghe_com_data_residency() {
        assert_eq!(
            RepoHostId::classify_host("acme.ghe.com"),
            Some(RepoHostKind::GitHub)
        );
        assert_eq!(
            RepoHostId::classify_host("Acme.GHE.com"),
            Some(RepoHostKind::GitHub)
        );
        // Only a single subdomain label under ghe.com.
        assert_eq!(RepoHostId::classify_host("ghe.com"), None);
        assert_eq!(RepoHostId::classify_host("a.b.ghe.com"), None);
        assert_eq!(RepoHostId::classify_host("acme.ghe.com.evil.io"), None);
    }

    #[test]
    fn ghe_and_github_prefixes_are_not_classified() {
        for host in [
            "ghe.example.com",
            "ghe.attacker.com",
            "github.example.com",
            "github.acme.io",
            "code.acme.internal",
            "acme.github.io",
        ] {
            assert_eq!(RepoHostId::classify_host(host), None, "{host}");
            assert_eq!(RepoHostId::from_browse_host(host), None, "{host}");
        }
    }

    #[test]
    fn ghe_com_api_base_uses_api_subdomain() {
        assert_eq!(
            RepoHostId::from_browse_host("acme.ghe.com"),
            Some(RepoHostId::ghe_com("acme.ghe.com"))
        );
        assert_eq!(
            RepoHostId::ghe_com("acme.ghe.com").api_base,
            "https://api.acme.ghe.com"
        );
    }

    #[test]
    fn registered_host_wins_over_patterns() {
        let corp = RepoHostId::ghe("code.acme.internal");
        let registered = [RepoHostId::github_com(), corp.clone()];
        assert_eq!(
            RepoHostId::resolve_browse_host("code.acme.internal", &registered),
            Some(corp.clone())
        );
        assert_eq!(
            RepoHostId::resolve_browse_host("Code.Acme.Internal", &registered),
            Some(corp)
        );
        // Unregistered look-alikes stay unclassified.
        assert_eq!(
            RepoHostId::resolve_browse_host("ghe.attacker.com", &registered),
            None
        );
        // Patterns still apply when nothing is registered for the host.
        assert_eq!(
            RepoHostId::resolve_browse_host("dev.azure.com", &registered),
            Some(RepoHostId::azure_devops())
        );
        assert_eq!(
            RepoHostId::resolve_browse_host("acme.ghe.com", []),
            Some(RepoHostId::ghe_com("acme.ghe.com"))
        );
    }

    #[test]
    fn registration_overrides_a_pattern_match() {
        // An explicit entry for a *.ghe.com host keeps its own api_base.
        let custom = RepoHostId {
            kind: RepoHostKind::GitHub,
            api_base: "https://proxy.acme.io/api/v3".into(),
            host: "acme.ghe.com".into(),
        };
        assert_eq!(
            RepoHostId::resolve_browse_host("acme.ghe.com", [&custom]),
            Some(custom.clone())
        );
    }

    #[test]
    fn classify_ado() {
        assert_eq!(
            RepoHostId::classify_host("dev.azure.com"),
            Some(RepoHostKind::AzureDevOps)
        );
        assert_eq!(
            RepoHostId::classify_host("contoso.visualstudio.com"),
            Some(RepoHostKind::AzureDevOps)
        );
    }

    #[test]
    fn classify_unknown() {
        assert_eq!(RepoHostId::classify_host("gitlab.com"), None);
        assert_eq!(RepoHostId::classify_host("bitbucket.org"), None);
    }

    #[test]
    fn ghe_api_base_path() {
        let id = RepoHostId::ghe("ghe.example.com");
        assert_eq!(id.api_base, "https://ghe.example.com/api/v3");
        assert_eq!(id.host, "ghe.example.com");
    }

    #[test]
    fn ledger_key_format() {
        assert_eq!(RepoHostId::github_com().ledger_key(), "github:github.com");
        assert_eq!(
            RepoHostId::ghe("ghe.acme.io").ledger_key(),
            "github:ghe.acme.io"
        );
        assert_eq!(
            RepoHostId::azure_devops().ledger_key(),
            "ado:dev.azure.com"
        );
    }

    #[test]
    fn from_browse_host_routes_correctly() {
        assert_eq!(
            RepoHostId::from_browse_host("github.com"),
            Some(RepoHostId::github_com())
        );
        assert_eq!(
            RepoHostId::from_browse_host("acme.ghe.com"),
            Some(RepoHostId::ghe_com("acme.ghe.com"))
        );
        assert_eq!(
            RepoHostId::from_browse_host("dev.azure.com"),
            Some(RepoHostId::azure_devops())
        );
        assert_eq!(RepoHostId::from_browse_host("gitlab.com"), None);
    }
}
