//! Assembles flux-agent's `web_read` tool from the configured web tools.

use std::sync::Arc;
use std::time::Duration;

use flux_tools::{HttpSource, PageSource, WebReadTool, WebReader};
use zeroclaw_config::policy::SecurityPolicy;
use zeroclaw_config::schema::{BrowserConfig, Config, WebFetchConfig};
use zeroclaw_tools::web_fetch::WebFetchTool;

/// How long a site that blocked or rate limited us is left alone.
const SITE_COOLDOWN: Duration = Duration::from_secs(15 * 60);

/// Browser session used only for reading. It is separate from
/// `[browser] session_name`, which may be signed in to an account.
#[cfg(feature = "tools-external")]
const READ_SESSION: &str = "flux-web-read";

/// Rendering in a browser follows `[browser] automation_enabled`; without it
/// `web_read` works over plain HTTP only.
pub(super) fn web_read_tool(
    security: &Arc<SecurityPolicy>,
    web_fetch: &WebFetchConfig,
    browser: &BrowserConfig,
    root_config: &Config,
) -> anyhow::Result<WebReadTool> {
    let fetch = WebFetchTool::new(
        security.clone(),
        web_fetch.allowed_domains.clone(),
        web_fetch.blocked_domains.clone(),
        web_fetch.max_response_size,
        web_fetch.timeout_secs,
        web_fetch.firecrawl.clone(),
        web_fetch.allowed_private_hosts.clone(),
        root_config.security.nat64_prefixes.clone(),
    )?;
    Ok(WebReadTool::new(WebReader::new(
        Arc::new(HttpSource::new(Arc::new(fetch))),
        browser_source(security, browser)?,
        SITE_COOLDOWN,
    )))
}

#[cfg(feature = "tools-external")]
fn browser_source(
    security: &Arc<SecurityPolicy>,
    browser: &BrowserConfig,
) -> anyhow::Result<Option<Arc<dyn PageSource>>> {
    use zeroclaw_tools::browser::{BrowserTool, ComputerUseConfig};

    if !browser.automation_enabled {
        return Ok(None);
    }
    let tool = BrowserTool::new_with_backend(
        security.clone(),
        browser.allowed_domains.clone(),
        Some(READ_SESSION.into()),
        // Pinned: `computer_use` would drive the owner's desktop instead of
        // the isolated session.
        "agent_browser".into(),
        Some(false),
        true,
        browser.native_webdriver_url.clone(),
        None,
        ComputerUseConfig::default(),
        browser.timeout_secs,
        Vec::new(),
    )?;
    Ok(Some(Arc::new(flux_tools::BrowserSource::new(
        Arc::new(tool),
        browser.allowed_domains.clone(),
    ))))
}

#[cfg(not(feature = "tools-external"))]
fn browser_source(
    _security: &Arc<SecurityPolicy>,
    _browser: &BrowserConfig,
) -> anyhow::Result<Option<Arc<dyn PageSource>>> {
    Ok(None)
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeSet, HashMap};

    use tempfile::TempDir;
    use zeroclaw_api::memory_traits::Memory;
    use zeroclaw_config::schema::{HttpRequestConfig, MemoryConfig, RiskProfileConfig};

    use super::*;

    fn registered(web_fetch_enabled: bool) -> BTreeSet<String> {
        let tmp = TempDir::new().unwrap();
        let memory_config = MemoryConfig {
            backend: "markdown".into(),
            ..MemoryConfig::default()
        };
        let memory: Arc<dyn Memory> =
            Arc::from(zeroclaw_memory::create_memory(&memory_config, tmp.path(), None).unwrap());
        let web_fetch = WebFetchConfig {
            enabled: web_fetch_enabled,
            ..WebFetchConfig::default()
        };
        super::super::all_tools(
            Arc::new(Config::default()),
            &Arc::new(SecurityPolicy::default()),
            &RiskProfileConfig::default(),
            "test-agent",
            memory,
            None,
            None,
            &BrowserConfig::default(),
            &HttpRequestConfig::default(),
            &web_fetch,
            tmp.path(),
            &HashMap::new(),
            None,
            &Config {
                config_path: tmp.path().join("config.toml"),
                data_dir: tmp.path().join("workspace"),
                ..Config::default()
            },
            None,
            false,
            None,
        )
        .expect("tool registry builds")
        .tools
        .iter()
        .map(|tool| tool.name().to_string())
        .collect()
    }

    #[test]
    fn web_read_follows_the_web_fetch_switch() {
        assert!(registered(true).contains(flux_tools::web_read::NAME));
        assert!(!registered(false).contains(flux_tools::web_read::NAME));
    }

    #[test]
    fn web_read_is_not_auto_approved() {
        let approved = zeroclaw_config::schema::default_auto_approve();
        assert!(
            !approved
                .iter()
                .any(|name| name == flux_tools::web_read::NAME)
        );
    }

    /// A renamed upstream tool must not silently drop out of our tool sets.
    #[test]
    fn tool_sets_name_real_tools() {
        let registered = registered(true);
        // Registered only once the matching section is configured.
        let conditional = ["web_search_tool", "delegate"];
        for name in flux_tools::toolset::RESEARCH
            .iter()
            .chain(flux_tools::toolset::OPERATOR)
        {
            assert!(
                registered.contains(*name) || conditional.contains(name),
                "{name} is not registered; registry: {registered:?}"
            );
        }
    }
}
