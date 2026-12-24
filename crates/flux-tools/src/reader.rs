//! Source selection and stop rules.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use tokio::time::Instant;
use url::Url;

use crate::page::{Page, PageSource, ReadError, SourceKind};

/// Whether a read may use the browser.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Render {
    /// Plain HTTP first; the browser only if the page needs scripts.
    #[default]
    Auto,
    /// Plain HTTP only.
    Never,
    /// Straight to the browser.
    Always,
}

/// Reads pages through the cheapest source that works.
///
/// A site that refuses us is left alone: the reader does not retry through the
/// browser, and it refuses further reads of that host until `cooldown` passes.
/// The owner can allow one browser attempt after a refusal with
/// [`WebReader::escalate_on_block`].
///
/// A host whose plain-HTTP read did not work is remembered for `cooldown`: its
/// next reads go straight to the browser, so a site that guards itself is not
/// asked again with a request that looks like a script.
pub struct WebReader {
    http: Arc<dyn PageSource>,
    browser: Option<Arc<dyn PageSource>>,
    cooldown: Duration,
    escalate_on_block: bool,
    paused: Mutex<HashMap<String, (Instant, ReadError)>>,
    browser_first: Mutex<HashMap<String, Instant>>,
}

impl WebReader {
    pub fn new(
        http: Arc<dyn PageSource>,
        browser: Option<Arc<dyn PageSource>>,
        cooldown: Duration,
    ) -> Self {
        Self {
            http,
            browser,
            cooldown,
            escalate_on_block: false,
            paused: Mutex::new(HashMap::new()),
            browser_first: Mutex::new(HashMap::new()),
        }
    }

    /// Let a plain-HTTP read the site refused fall through to the browser.
    ///
    /// Off by default: a refusal ends the read. A rate limit is never
    /// escalated, and a host that refuses the browser too is paused like any
    /// other block.
    pub fn escalate_on_block(mut self, enabled: bool) -> Self {
        self.escalate_on_block = enabled;
        self
    }

    /// Whether a refused plain-HTTP read may be retried in the browser.
    pub fn escalates_on_block(&self) -> bool {
        self.escalate_on_block
    }

    pub async fn read(&self, url: &Url, render: Render) -> Result<(SourceKind, Page), ReadError> {
        let host = match (url.scheme(), url.host_str()) {
            ("http" | "https", Some(host)) => host.to_ascii_lowercase(),
            _ => return Err(ReadError::Denied("only http and https addresses".into())),
        };
        if !url.username().is_empty() || url.password().is_some() {
            return Err(ReadError::Denied("the address contains credentials".into()));
        }
        self.check_pause(&host)?;

        let browser_first =
            render == Render::Auto && self.browser.is_some() && self.prefers_browser(&host);
        let outcome = self.read_unpaused(url, render, browser_first).await;
        match &outcome {
            Ok((SourceKind::Http, _)) | Err(_) => {}
            Ok(_) => self.remember_browser(&host),
        }
        if let Err(error @ (ReadError::Blocked(_) | ReadError::RateLimited(_))) = &outcome {
            self.paused
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .insert(host, (Instant::now() + self.cooldown, error.clone()));
        }
        outcome
    }

    async fn read_unpaused(
        &self,
        url: &Url,
        render: Render,
        browser_first: bool,
    ) -> Result<(SourceKind, Page), ReadError> {
        if render != Render::Always && !browser_first {
            match self.http.read(url).await {
                Ok(page) => return Ok((self.http.kind(), page)),
                Err(ReadError::NeedsBrowser) if render == Render::Auto => {}
                Err(ReadError::Blocked(why))
                    if render == Render::Auto && self.escalate_on_block =>
                {
                    let Some(browser) = self.browser.as_ref() else {
                        return Err(ReadError::Blocked(why));
                    };
                    return Ok((browser.kind(), browser.read(url).await?));
                }
                Err(error) => return Err(error),
            }
        }
        let browser = self.browser.as_ref().ok_or(ReadError::NeedsBrowser)?;
        Ok((browser.kind(), browser.read(url).await?))
    }

    fn prefers_browser(&self, host: &str) -> bool {
        let mut hosts = self
            .browser_first
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let now = Instant::now();
        hosts.retain(|_, until| *until > now);
        hosts.contains_key(host)
    }

    fn remember_browser(&self, host: &str) {
        self.browser_first
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(host.to_string(), Instant::now() + self.cooldown);
    }

    fn check_pause(&self, host: &str) -> Result<(), ReadError> {
        let mut paused = self.paused.lock().unwrap_or_else(PoisonError::into_inner);
        let now = Instant::now();
        paused.retain(|_, (until, _)| *until > now);
        match paused.get(host) {
            Some((_, error)) => Err(error.clone()),
            None => Ok(()),
        }
    }
}
