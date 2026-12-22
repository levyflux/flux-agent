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
pub struct WebReader {
    http: Arc<dyn PageSource>,
    browser: Option<Arc<dyn PageSource>>,
    cooldown: Duration,
    paused: Mutex<HashMap<String, (Instant, ReadError)>>,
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
            paused: Mutex::new(HashMap::new()),
        }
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

        let outcome = self.read_unpaused(url, render).await;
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
    ) -> Result<(SourceKind, Page), ReadError> {
        if render != Render::Always {
            match self.http.read(url).await {
                Ok(page) => return Ok((self.http.kind(), page)),
                Err(ReadError::NeedsBrowser) if render == Render::Auto => {}
                Err(error) => return Err(error),
            }
        }
        let browser = self.browser.as_ref().ok_or(ReadError::NeedsBrowser)?;
        Ok((browser.kind(), browser.read(url).await?))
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
