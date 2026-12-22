//! What a page source returns, and why a read stops.

use async_trait::async_trait;
use serde::Serialize;
use url::Url;

/// Which backend produced a page.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SourceKind {
    Http,
    Browser,
}

/// Readable content of one page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Page {
    /// Address after redirects, when the source can report it.
    pub final_url: Option<Url>,
    pub title: Option<String>,
    pub text: String,
}

/// Why a read produced no page. The reader branches on the variant, so a
/// source must not report a block as a plain [`ReadError::Failed`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReadError {
    /// The site refused the request (401, 403, 451) or served a bot check.
    Blocked(String),
    /// The site asked us to slow down (429).
    RateLimited(String),
    /// The page has no readable content without running scripts.
    NeedsBrowser,
    /// Local policy does not permit this address.
    Denied(String),
    /// Anything else: network errors, timeouts, server errors.
    Failed(String),
}

impl ReadError {
    /// Stable identifier for callers and logs.
    pub fn code(&self) -> &'static str {
        match self {
            Self::Blocked(_) => "blocked",
            Self::RateLimited(_) => "rate_limited",
            Self::NeedsBrowser => "needs_browser",
            Self::Denied(_) => "denied",
            Self::Failed(_) => "failed",
        }
    }
}

impl std::fmt::Display for ReadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Blocked(why) => write!(f, "blocked by the site: {why}"),
            Self::RateLimited(why) => write!(f, "rate limited by the site: {why}"),
            Self::NeedsBrowser => write!(f, "the page needs a browser to render"),
            Self::Denied(why) => write!(f, "not allowed by local policy: {why}"),
            Self::Failed(why) => write!(f, "{why}"),
        }
    }
}

/// A way to load one page for reading. Implementations never write to the
/// site: no form input, no clicks.
#[async_trait]
pub trait PageSource: Send + Sync {
    fn kind(&self) -> SourceKind;
    async fn read(&self, url: &Url) -> Result<Page, ReadError>;
}
