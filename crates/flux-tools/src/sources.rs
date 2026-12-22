//! Page sources backed by the upstream `web_fetch` and `browser` tools.

use std::sync::Arc;

use async_trait::async_trait;
use serde_json::{Value, json};
use tokio::sync::Mutex;
use url::{Host, Url};
use zeroclaw_api::tool::Tool;

use crate::page::{Page, PageSource, ReadError, SourceKind};

/// Bot-check pages are short. A long article that merely mentions a captcha
/// must not be mistaken for one.
const CHALLENGE_MAX_CHARS: usize = 2_000;

const CHALLENGE_MARKERS: &[&str] = &[
    "verify you are human",
    "verify that you are human",
    "checking your browser",
    "checking if the site connection is secure",
    "complete the captcha",
    "unusual traffic from your",
    "attention required! | cloudflare",
];

const SCRIPT_MARKERS: &[&str] = &[
    "enable javascript",
    "javascript is required",
    "requires javascript",
    "javascript is disabled",
];

fn short_page_contains(text: &str, markers: &[&str]) -> bool {
    if text.chars().count() > CHALLENGE_MAX_CHARS {
        return false;
    }
    let lower = text.to_lowercase();
    markers.iter().any(|marker| lower.contains(marker))
}

/// Reject a page that is really a bot check, whichever source loaded it.
fn reject_challenge(title: Option<&str>, text: &str) -> Result<(), ReadError> {
    let title_is_challenge = title.is_some_and(|title| {
        let title = title.trim().to_lowercase();
        title.starts_with("just a moment") || title.starts_with("attention required")
    });
    if title_is_challenge || short_page_contains(text, CHALLENGE_MARKERS) {
        return Err(ReadError::Blocked("the site served a bot check".into()));
    }
    Ok(())
}

/// Classify a tool error. `web_fetch` reports a refused request as
/// `HTTP <code> <reason>`; `tests/upstream_contract.rs` pins that format.
fn classify_error(error: Option<String>) -> ReadError {
    let error = error.unwrap_or_else(|| "the tool gave no reason".into());
    let status = error
        .strip_prefix("HTTP ")
        .and_then(|rest| rest.split_whitespace().next())
        .and_then(|code| code.parse::<u16>().ok());
    match status {
        Some(401 | 403 | 451) => ReadError::Blocked(error),
        Some(429) => ReadError::RateLimited(error),
        _ => ReadError::Failed(error),
    }
}

/// Plain HTTP reads through `web_fetch`, which validates and pins every
/// redirect hop itself.
pub struct HttpSource {
    fetch: Arc<dyn Tool>,
}

impl HttpSource {
    pub fn new(fetch: Arc<dyn Tool>) -> Self {
        Self { fetch }
    }
}

#[async_trait]
impl PageSource for HttpSource {
    fn kind(&self) -> SourceKind {
        SourceKind::Http
    }

    async fn read(&self, url: &Url) -> Result<Page, ReadError> {
        let result = self
            .fetch
            .execute(json!({ "url": url.as_str() }))
            .await
            .map_err(|error| ReadError::Failed(error.to_string()))?;
        if !result.success {
            return Err(classify_error(result.error));
        }
        let text = result.output.as_str().trim().to_string();
        reject_challenge(None, &text)?;
        if text.is_empty() || short_page_contains(&text, SCRIPT_MARKERS) {
            return Err(ReadError::NeedsBrowser);
        }
        Ok(Page {
            final_url: None,
            title: None,
            text,
        })
    }
}

/// Rendered reads through the `browser` tool.
///
/// Only `open`, `get_url`, `get_title` and `get_text` are ever sent. Give this
/// source a browser session of its own: it must not share one that is signed
/// in to an account.
pub struct BrowserSource {
    browser: Arc<dyn Tool>,
    allowed_hosts: Vec<String>,
    /// The session holds one current page, so a whole read is one critical
    /// section. Without this, two reads could return each other's text.
    session: Mutex<()>,
}

impl BrowserSource {
    /// `allowed_hosts` takes the same entries as `[browser] allowed_domains`:
    /// a host, which also covers its subdomains, or `*`.
    pub fn new(browser: Arc<dyn Tool>, allowed_hosts: Vec<String>) -> Self {
        Self {
            browser,
            allowed_hosts,
            session: Mutex::new(()),
        }
    }

    async fn call(&self, args: Value) -> Result<Value, ReadError> {
        let result = self
            .browser
            .execute(args)
            .await
            .map_err(|error| ReadError::Failed(error.to_string()))?;
        if !result.success {
            return Err(classify_error(result.error));
        }
        let text = result.output.as_str();
        Ok(serde_json::from_str(text).unwrap_or_else(|_| Value::String(text.to_string())))
    }

    async fn call_text(&self, args: Value, field: &str) -> Result<String, ReadError> {
        let value = self.call(args).await?;
        [field, "output"]
            .iter()
            .find_map(|key| value.get(key).and_then(Value::as_str))
            .or_else(|| value.as_str())
            .map(|text| text.trim().to_string())
            .ok_or_else(|| ReadError::Failed(format!("the browser returned no `{field}`")))
    }

    /// The browser follows redirects on its own, and the upstream tool only
    /// checks the address it was asked to open. Check where it ended up.
    fn check_final_url(&self, requested: &Url, landed: &Url) -> Result<(), ReadError> {
        if !matches!(landed.scheme(), "http" | "https") {
            return Err(ReadError::Denied(format!(
                "redirected to a {} address",
                landed.scheme()
            )));
        }
        if requested.host() == landed.host() {
            return Ok(());
        }
        let Some(Host::Domain(host)) = landed.host() else {
            return Err(ReadError::Denied("redirected to a bare IP address".into()));
        };
        let host = host.trim_end_matches('.').to_ascii_lowercase();
        let local = host == "localhost"
            || [".localhost", ".local", ".internal"]
                .iter()
                .any(|suffix| host.ends_with(suffix));
        let listed = self.allowed_hosts.iter().any(|entry| {
            let entry = entry.trim().trim_start_matches("*.").to_ascii_lowercase();
            entry == "*"
                || (!entry.is_empty() && (host == entry || host.ends_with(&format!(".{entry}"))))
        });
        if local || !listed {
            return Err(ReadError::Denied(format!("redirected to {host}")));
        }
        Ok(())
    }
}

#[async_trait]
impl PageSource for BrowserSource {
    fn kind(&self) -> SourceKind {
        SourceKind::Browser
    }

    async fn read(&self, url: &Url) -> Result<Page, ReadError> {
        let _session = self.session.lock().await;

        self.call(json!({ "action": "open", "url": url.as_str() }))
            .await?;

        let landed = self
            .call_text(json!({ "action": "get_url" }), "url")
            .await?;
        let landed = Url::parse(&landed)
            .map_err(|_| ReadError::Failed("the browser reported an invalid address".into()))?;
        self.check_final_url(url, &landed)?;

        let title = self
            .call_text(json!({ "action": "get_title" }), "title")
            .await?;
        let text = self
            .call_text(json!({ "action": "get_text", "selector": "body" }), "text")
            .await?;
        reject_challenge(Some(&title), &text)?;
        if text.is_empty() {
            return Err(ReadError::Failed("the rendered page is empty".into()));
        }
        Ok(Page {
            final_url: Some(landed),
            title: (!title.is_empty()).then_some(title),
            text,
        })
    }
}
