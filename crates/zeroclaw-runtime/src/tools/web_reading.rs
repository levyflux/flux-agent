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

/// Rendering in a browser follows `[browser] automation_enabled`; without it,
/// or `[browser.fingerprint] enabled` for the fingerprint browser, `web_read`
/// works over plain HTTP only.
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
    let (browser, escalate_on_block) = browser_source(security, browser)?;
    Ok(WebReadTool::new(
        WebReader::new(
            Arc::new(HttpSource::new(Arc::new(fetch))),
            browser,
            SITE_COOLDOWN,
        )
        .escalate_on_block(escalate_on_block),
    ))
}

#[cfg(feature = "tools-external")]
fn browser_source(
    security: &Arc<SecurityPolicy>,
    browser: &BrowserConfig,
) -> anyhow::Result<(Option<Arc<dyn PageSource>>, bool)> {
    use zeroclaw_tools::browser::{BrowserTool, ComputerUseConfig};

    if browser.fingerprint.enabled {
        let tool = super::browser_bridge::BrowserBridgeTool::new(
            super::browser_bridge::BrowserBridgeConfig {
                command: browser.fingerprint.command.clone(),
                engine: browser.fingerprint.engine.clone(),
                proxy: browser.fingerprint.proxy.clone(),
                geoip: browser.fingerprint.geoip,
                os: browser.fingerprint.os.clone(),
                timezone: browser.fingerprint.timezone.clone(),
                locale: browser.fingerprint.locale.clone(),
                pass_challenges: browser.fingerprint.pass_challenges,
                headed: browser.fingerprint.headed,
                profile_dir: browser.fingerprint.profile_dir.clone(),
                chrome_binary: browser.fingerprint.chrome_binary.clone(),
                license_key: browser.fingerprint.license_key.clone(),
                allowed_domains: browser.allowed_domains.clone(),
                allowed_private_hosts: browser.allowed_private_hosts.clone(),
                timeout: Duration::from_secs(browser.fingerprint.timeout_secs),
            },
        )?;
        return Ok((
            Some(Arc::new(flux_tools::BrowserSource::new(
                Arc::new(tool),
                browser.allowed_domains.clone(),
            ))),
            browser.fingerprint.escalate_on_block,
        ));
    }

    if !browser.automation_enabled {
        return Ok((None, false));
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
    Ok((
        Some(Arc::new(flux_tools::BrowserSource::new(
            Arc::new(tool),
            browser.allowed_domains.clone(),
        ))),
        false,
    ))
}

#[cfg(not(feature = "tools-external"))]
fn browser_source(
    _security: &Arc<SecurityPolicy>,
    browser: &BrowserConfig,
) -> anyhow::Result<(Option<Arc<dyn PageSource>>, bool)> {
    if browser.fingerprint.enabled {
        anyhow::bail!("browser.fingerprint.enabled needs a build with the tools-external feature");
    }
    Ok((None, false))
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeSet, HashMap};

    use tempfile::TempDir;
    use zeroclaw_api::memory_traits::Memory;
    use zeroclaw_config::schema::{
        BrowserFingerprintConfig, HttpRequestConfig, MemoryConfig, RiskProfileConfig,
    };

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

    fn web_read(browser: &BrowserConfig) -> anyhow::Result<WebReadTool> {
        super::web_read_tool(
            &Arc::new(SecurityPolicy::default()),
            &WebFetchConfig::default(),
            browser,
            &Config::default(),
        )
    }

    #[test]
    fn the_fingerprint_browser_needs_a_command() {
        let browser = BrowserConfig {
            fingerprint: BrowserFingerprintConfig {
                enabled: true,
                ..BrowserFingerprintConfig::default()
            },
            ..BrowserConfig::default()
        };
        let Err(error) = web_read(&browser) else {
            panic!("an enabled backend without a command must fail");
        };
        let message = error.to_string();
        assert!(message.contains("browser.fingerprint"), "{message}");
        // Without the feature the build itself is the reason; with it, the
        // missing command is.
        #[cfg(feature = "tools-external")]
        assert!(message.contains("browser.fingerprint.command"), "{message}");
    }

    #[cfg(feature = "tools-external")]
    #[test]
    fn the_fingerprint_browser_is_built_without_starting_it() {
        let browser = BrowserConfig {
            fingerprint: BrowserFingerprintConfig {
                enabled: true,
                command: vec!["/nonexistent/browser-bridge".into()],
                ..BrowserFingerprintConfig::default()
            },
            ..BrowserConfig::default()
        };
        assert!(web_read(&browser).is_ok());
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
