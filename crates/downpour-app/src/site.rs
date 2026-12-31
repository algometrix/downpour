//! The site an address belongs to.

use serde::{Deserialize, Serialize};
use url::Url;

/// A site's name, such as `bbc.co.uk` for `news.bbc.co.uk`, so a site's
/// numbered servers (`fs1.files.example`, `fs2.files.example`) are one site.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Site(String);

impl Site {
    /// The public suffix list knows where a site's name starts: `bbc.co.uk`,
    /// not `co.uk`. IP addresses and names it does not know stay as they
    /// are. `None` for an empty host.
    pub fn of_host(host: &str) -> Option<Site> {
        if host.is_empty() {
            return None;
        }
        if host.parse::<std::net::IpAddr>().is_ok() || host.starts_with('[') {
            return Some(Site(host.to_owned()));
        }
        let host = host.trim_end_matches('.').to_ascii_lowercase();
        let name = psl::domain_str(&host).map(str::to_owned);
        Some(Site(name.unwrap_or(host)))
    }

    pub fn of_url(url: &Url) -> Option<Site> {
        Site::of_host(url.host_str()?)
    }

    pub fn name(&self) -> &str {
        &self.0
    }
}
