//! Fingerprint-browser backend for `web_read`.
//!
//! `web_read` renders a page through a [`flux_tools::BrowserSource`], which
//! speaks four read-only actions (`open`, `get_url`, `get_title`, `get_text`)
//! to a [`Tool`]. This module answers those actions from a long-lived Python
//! sidecar (`sidecar/browser_bridge.py`), which drives one of three engines:
//! Camoucat, an open-source anti-detect Firefox; Google Chrome through
//! Patchright, a Playwright build that avoids the CDP leaks plain Playwright
//! has; or CloakBrowser's patched Chromium through its own wrapper.
//!
//! The sidecar navigates and reads, and looks at the page the way a person
//! would. It never types or submits, and its only click is the checkbox of
//! Cloudflare's interactive check, when the owner allows it.
//!
//! The sidecar speaks one JSON object per line on stdin and stdout. It is
//! started on the first `open`, replaced after a transport failure, and killed
//! when the tool is dropped.

use std::process::Stdio;
use std::time::Duration;

use anyhow::Context as _;
use async_trait::async_trait;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::sync::Mutex;
use zeroclaw_api::attribution::ToolKind;
use zeroclaw_api::tool::{Tool, ToolResult};
use zeroclaw_infra::net_guard::{host_matches_allowlist, is_private_or_local_host};

/// Proxy URL for the sidecar. Environment, not argv: the URL may carry a
/// password, and a command line is readable by every process on the machine.
const ENV_PROXY: &str = "BROWSER_BRIDGE_PROXY";
/// Set to `1` to match timezone, locale, geolocation and WebRTC address to the
/// exit address.
const ENV_GEOIP: &str = "BROWSER_BRIDGE_GEOIP";
/// The OS the identity claims; unset leaves the sidecar to use this machine's.
const ENV_OS: &str = "BROWSER_BRIDGE_OS";
/// Timezone the browser reports, as an IANA name; unset keeps this machine's.
const ENV_TIMEZONE: &str = "BROWSER_BRIDGE_TIMEZONE";
/// Locale the browser reports, as a BCP 47 tag; unset keeps this machine's.
const ENV_LOCALE: &str = "BROWSER_BRIDGE_LOCALE";
/// Set to `1` to let the sidecar click through Cloudflare's interactive check.
const ENV_CHALLENGES: &str = "BROWSER_BRIDGE_CHALLENGES";
/// Which engine the sidecar drives: `camoucat`, `chrome` or `cloakbrowser`.
const ENV_ENGINE: &str = "BROWSER_BRIDGE_ENGINE";
/// Set to `1` to run the browser in a window instead of headless.
const ENV_HEADED: &str = "BROWSER_BRIDGE_HEADED";
/// Directory of a persistent browser profile.
const ENV_PROFILE_DIR: &str = "BROWSER_BRIDGE_PROFILE_DIR";
/// Chrome binary for the `chrome` engine; unset uses the installed Google Chrome.
const ENV_CHROME_BINARY: &str = "BROWSER_BRIDGE_CHROME_BINARY";
/// CloakBrowser license key, exported for that engine only.
const ENV_LICENSE_KEY: &str = "CLOAKBROWSER_LICENSE_KEY";
/// Lines that are not JSON before the first reply. Bounded, so a sidecar that
/// prints noise forever cannot stall a read.
const MAX_SKIPPED_LINES: usize = 64;

/// What the owner configured for the fingerprint browser.
pub(super) struct BrowserBridgeConfig {
    pub(super) command: Vec<String>,
    pub(super) engine: String,
    pub(super) proxy: Option<String>,
    pub(super) geoip: bool,
    pub(super) os: Option<String>,
    pub(super) timezone: Option<String>,
    pub(super) locale: Option<String>,
    pub(super) pass_challenges: bool,
    pub(super) headed: bool,
    pub(super) profile_dir: Option<String>,
    pub(super) chrome_binary: Option<String>,
    pub(super) license_key: Option<String>,
    pub(super) allowed_domains: Vec<String>,
    pub(super) allowed_private_hosts: Vec<String>,
    pub(super) timeout: Duration,
}

/// A read-only fingerprint-browser session, as the backend of a
/// [`flux_tools::BrowserSource`]. It is never registered as a tool of its own.
pub(super) struct BrowserBridgeTool {
    command: Vec<String>,
    env: Vec<(String, String)>,
    allowed_domains: Vec<String>,
    allowed_private_hosts: Vec<String>,
    timeout: Duration,
    /// Started on first use, so constructing the tool never spawns anything.
    sidecar: Mutex<Option<Sidecar>>,
}

fn trimmed(value: Option<String>) -> Option<String> {
    value
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

impl BrowserBridgeTool {
    /// Validate the configuration and prepare the sidecar's environment.
    /// Nothing is started here: a misconfiguration fails construction, a
    /// healthy one waits for the first read.
    pub(super) fn new(config: BrowserBridgeConfig) -> anyhow::Result<Self> {
        let BrowserBridgeConfig {
            command,
            engine,
            proxy,
            geoip,
            os,
            timezone,
            locale,
            pass_challenges,
            headed,
            profile_dir,
            chrome_binary,
            license_key,
            allowed_domains,
            allowed_private_hosts,
            timeout,
        } = config;
        match command.first() {
            Some(program) if !program.trim().is_empty() => {}
            _ => anyhow::bail!(
                "browser.fingerprint.command must name the sidecar program when browser.fingerprint.enabled is true"
            ),
        }
        if timeout.is_zero() {
            anyhow::bail!("browser.fingerprint.timeout_secs must be greater than zero");
        }
        let engine = engine.trim().to_ascii_lowercase();
        if !matches!(engine.as_str(), "camoucat" | "chrome" | "cloakbrowser") {
            anyhow::bail!(
                "browser.fingerprint.engine must be \"camoucat\", \"chrome\" or \"cloakbrowser\""
            );
        }
        // Headless Chrome puts "HeadlessChrome" in its own user agent, which
        // no driver setting removes; the chrome engine is only worth using in
        // a window.
        if engine == "chrome" && !headed {
            anyhow::bail!(
                "browser.fingerprint.headed must be true when engine = \"chrome\": headless Chrome announces HeadlessChrome in its user agent"
            );
        }
        let mut env = vec![(ENV_ENGINE.to_string(), engine.clone())];
        if let Some(proxy) = trimmed(proxy) {
            let parsed = reqwest::Url::parse(&proxy)
                .with_context(|| "browser.fingerprint.proxy is not a valid URL".to_string())?;
            if !matches!(parsed.scheme(), "http" | "https" | "socks5")
                || parsed.host_str().is_none()
            {
                anyhow::bail!(
                    "browser.fingerprint.proxy must be an http://, https:// or socks5:// URL with a host"
                );
            }
            env.push((ENV_PROXY.to_string(), proxy));
        }
        if geoip {
            env.push((ENV_GEOIP.to_string(), "1".to_string()));
        }
        if let Some(os) = trimmed(os) {
            if !matches!(os.as_str(), "windows" | "macos" | "linux") {
                anyhow::bail!("browser.fingerprint.os must be \"windows\", \"macos\" or \"linux\"");
            }
            env.push((ENV_OS.to_string(), os));
        }
        if let Some(timezone) = trimmed(timezone) {
            env.push((ENV_TIMEZONE.to_string(), timezone));
        }
        if let Some(locale) = trimmed(locale) {
            env.push((ENV_LOCALE.to_string(), locale));
        }
        if pass_challenges {
            env.push((ENV_CHALLENGES.to_string(), "1".to_string()));
        }
        if headed {
            env.push((ENV_HEADED.to_string(), "1".to_string()));
        }
        if let Some(profile_dir) = trimmed(profile_dir) {
            env.push((ENV_PROFILE_DIR.to_string(), profile_dir));
        }
        if let Some(chrome_binary) = trimmed(chrome_binary) {
            env.push((ENV_CHROME_BINARY.to_string(), chrome_binary));
        }
        // The key means nothing to the other engines and must not reach them.
        if engine == "cloakbrowser"
            && let Some(license_key) = trimmed(license_key)
        {
            env.push((ENV_LICENSE_KEY.to_string(), license_key));
        }
        Ok(Self {
            command,
            env,
            allowed_domains,
            allowed_private_hosts,
            timeout,
            sidecar: Mutex::new(None),
        })
    }

    /// The same rules the `browser` tool applies to the address it is asked to
    /// open, so the fingerprint browser reaches no host the allowlists and the
    /// private-host block do not admit.
    fn validate_url(&self, raw: &str) -> anyhow::Result<()> {
        let url = raw.trim();
        if url.is_empty() {
            anyhow::bail!("URL cannot be empty");
        }
        let parsed = reqwest::Url::parse(url)
            .map_err(|error| anyhow::Error::msg(format!("Invalid URL format: {error}")))?;
        if !matches!(parsed.scheme(), "http" | "https") {
            anyhow::bail!("Only http:// and https:// URLs are allowed");
        }
        if !parsed.username().is_empty() || parsed.password().is_some() {
            anyhow::bail!("URL userinfo is not allowed");
        }
        let host_str = parsed
            .host_str()
            .ok_or_else(|| anyhow::Error::msg("URL must include a host"))?;
        let host = if host_str.parse::<std::net::Ipv6Addr>().is_ok() {
            format!("[{host_str}]")
        } else {
            host_str.to_ascii_lowercase()
        };

        let private_host = is_private_or_local_host(&host);
        let private_host_allowed =
            private_host && host_matches_allowlist(&host, &self.allowed_private_hosts);
        if private_host && !private_host_allowed {
            anyhow::bail!("Blocked local/private host: {host}");
        }
        if private_host_allowed {
            return Ok(());
        }
        if !host_matches_allowlist(&host, &self.allowed_domains) {
            anyhow::bail!("Host '{host}' not in browser.allowed_domains");
        }
        Ok(())
    }

    /// Send one request to the sidecar, starting it if this is the first call.
    /// A sidecar that stops answering is killed and forgotten, so the next
    /// read starts a fresh one.
    async fn call(&self, slot: &mut Option<Sidecar>, request: Value) -> anyhow::Result<Value> {
        if slot.is_none() {
            match Sidecar::start(&self.command, &self.env) {
                Ok(sidecar) => *slot = Some(sidecar),
                Err(error) => return Err(sidecar_failure(error)),
            }
        }
        let Some(sidecar) = slot.as_mut() else {
            anyhow::bail!("the fingerprint browser sidecar was not started");
        };
        match sidecar.call(&request, self.timeout).await {
            Ok(reply) => Ok(reply),
            Err(error) => {
                sidecar.kill().await;
                *slot = None;
                Err(sidecar_failure(error))
            }
        }
    }
}

/// Record a sidecar failure as a structured event, then return the plain
/// error: the message names the program or the timeout, never a page address
/// or the proxy.
fn sidecar_failure(error: anyhow::Error) -> anyhow::Error {
    ::zeroclaw_log::record!(
        WARN,
        ::zeroclaw_log::Event::new(module_path!(), ::zeroclaw_log::Action::Note)
            .with_outcome(::zeroclaw_log::EventOutcome::Failure)
            .with_attrs(::serde_json::json!({ "error": error.to_string() })),
        "browser bridge: the fingerprint browser sidecar failed"
    );
    error
}

zeroclaw_api::tool_attribution!(BrowserBridgeTool, ToolKind::Plugin);

#[async_trait]
impl Tool for BrowserBridgeTool {
    fn name(&self) -> &str {
        "browser_bridge"
    }

    fn description(&self) -> &str {
        "Read-only fingerprint-browser session: open a page and read its address, title and text."
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "action": {
                    "type": "string",
                    "enum": ["open", "get_url", "get_title", "get_text"]
                },
                "url": { "type": "string", "description": "Address to open; `open` only" }
            },
            "required": ["action"]
        })
    }

    async fn execute(&self, args: Value) -> anyhow::Result<ToolResult> {
        let action = args
            .get("action")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let request = match action.as_str() {
            "open" => {
                let url = args.get("url").and_then(Value::as_str).unwrap_or_default();
                // Before the sidecar exists: a refused address starts no browser.
                self.validate_url(url)?;
                json!({
                    "op": "open",
                    "url": url,
                    "timeout_ms": self.timeout.as_millis() as u64,
                })
            }
            "get_url" => json!({ "op": "url" }),
            "get_title" => json!({ "op": "title" }),
            "get_text" => json!({ "op": "text" }),
            other => return Ok(ToolResult::err(format!("unsupported action `{other}`"))),
        };

        let mut slot = self.sidecar.lock().await;
        let reply = self.call(&mut slot, request).await?;
        Ok(reply_to_result(&action, &reply))
    }
}

/// Shape one sidecar reply the way [`flux_tools::BrowserSource`] reads it: the
/// field it asked for on success, and an `HTTP <code> <reason>` prefix for a
/// refusal so the reader classifies it as a block or a rate limit.
fn reply_to_result(action: &str, reply: &Value) -> ToolResult {
    if reply.get("ok").and_then(Value::as_bool) != Some(true) {
        return ToolResult::err(failure_message(reply));
    }
    let field = match action {
        "open" => return ToolResult::ok("{}"),
        "get_url" => "url",
        "get_title" => "title",
        _ => "text",
    };
    ToolResult::ok(json!({ field: reply.get(field).cloned().unwrap_or(Value::Null) }).to_string())
}

fn failure_message(reply: &Value) -> String {
    let kind = reply
        .get("kind")
        .and_then(Value::as_str)
        .unwrap_or("failed");
    let message = reply
        .get("message")
        .and_then(Value::as_str)
        .unwrap_or("the fingerprint browser gave no reason");
    match kind {
        "blocked" => http_error(
            reply.get("status").and_then(Value::as_u64).unwrap_or(403),
            message,
        ),
        "rate_limited" => http_error(
            reply.get("status").and_then(Value::as_u64).unwrap_or(429),
            message,
        ),
        other => format!("{other}: {message}"),
    }
}

fn http_error(status: u64, message: &str) -> String {
    let reason = match status {
        401 => "Unauthorized",
        403 => "Forbidden",
        429 => "Too Many Requests",
        451 => "Unavailable For Legal Reasons",
        _ => "Error",
    };
    format!("HTTP {status} {reason}: {message}")
}

/// One sidecar process, with its request and reply streams.
struct Sidecar {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
}

impl Sidecar {
    fn start(command: &[String], env: &[(String, String)]) -> anyhow::Result<Self> {
        let (program, args) = command
            .split_first()
            .ok_or_else(|| anyhow::Error::msg("browser.fingerprint.command is empty"))?;
        let mut child = Command::new(program)
            .args(args)
            .envs(env.iter().map(|(key, value)| (key.as_str(), value.as_str())))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            // The browser is chatty on stderr, an unread pipe would eventually
            // block it, and its diagnostics reach us in the reply instead.
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .with_context(|| format!("failed to start the fingerprint browser sidecar `{program}`"))?;
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| anyhow::Error::msg("the sidecar has no stdin"))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| anyhow::Error::msg("the sidecar has no stdout"))?;
        Ok(Self {
            child,
            stdin,
            stdout: BufReader::new(stdout),
        })
    }

    /// One request line, one reply line. Only a transport failure is an error
    /// here; a refusal is a reply with `"ok": false`.
    async fn call(&mut self, request: &Value, timeout: Duration) -> anyhow::Result<Value> {
        let mut line = serde_json::to_string(request)?;
        line.push('\n');
        tokio::time::timeout(timeout, async {
            self.stdin.write_all(line.as_bytes()).await?;
            self.stdin.flush().await?;
            let mut reply = String::new();
            let mut skipped = 0;
            loop {
                reply.clear();
                if self.stdout.read_line(&mut reply).await? == 0 {
                    anyhow::bail!("the fingerprint browser sidecar exited");
                }
                if let Ok(value) = serde_json::from_str::<Value>(reply.trim()) {
                    return Ok(value);
                }
                skipped += 1;
                if skipped > MAX_SKIPPED_LINES {
                    anyhow::bail!("the fingerprint browser sidecar printed no reply");
                }
            }
        })
        .await
        .map_err(|_| {
            anyhow::Error::msg(format!(
                "the fingerprint browser sidecar did not answer within {timeout:?}"
            ))
        })?
    }

    async fn kill(&mut self) {
        let _ = self.child.kill().await;
        let _ = self.child.wait().await;
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use flux_tools::{BrowserSource, PageSource, ReadError};

    use super::*;

    const PAGE: &str = "https://example.com/score";

    /// Script for the fake sidecar, and the file it counts its runs in.
    const ENV_SCRIPT: &str = "FLUX_TEST_BRIDGE_SCRIPT";
    const ENV_RUNS: &str = "FLUX_TEST_BRIDGE_RUNS";

    /// Answers scripted replies from stdin when this test binary is re-run as a
    /// sidecar, and does nothing in a normal test run.
    ///
    /// Script keys: `<op>` is the reply for that op; `exit_after` names the op
    /// after which the run stops answering, `hang` the op that never answers,
    /// both only for the run number in `only_run`.
    #[test]
    fn scripted_sidecar() {
        let Ok(script) = std::env::var(ENV_SCRIPT) else {
            return;
        };
        let script: Value = serde_json::from_str(&script).expect("the script is JSON");
        let runs = std::env::var(ENV_RUNS).ok();
        let run = runs
            .as_ref()
            .map(|path| {
                let seen = std::fs::read_to_string(path).unwrap_or_default();
                let run = seen.lines().count() + 1;
                std::fs::write(path, format!("{seen}x")).expect("count the run");
                run
            })
            .unwrap_or(1);
        let only_run = script
            .get("only_run")
            .and_then(Value::as_u64)
            .unwrap_or_default() as usize;

        for line in std::io::stdin().lines() {
            let Ok(line) = line else { break };
            let Ok(request) = serde_json::from_str::<Value>(&line) else {
                continue;
            };
            let op = request
                .get("op")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            if run == only_run {
                if script.get("hang").and_then(Value::as_str) == Some(op.as_str()) {
                    std::thread::sleep(Duration::from_secs(120));
                }
                if script.get("exit_after").and_then(Value::as_str) == Some(op.as_str()) {
                    std::process::exit(3);
                }
            }
            let reply = script.get(&op).cloned().unwrap_or_else(
                || json!({ "ok": false, "kind": "failed", "message": "unscripted op" }),
            );
            println!("{reply}");
        }
        std::process::exit(0);
    }

    fn base_config() -> BrowserBridgeConfig {
        BrowserBridgeConfig {
            command: vec!["python3".into(), "browser_bridge.py".into()],
            engine: "camoucat".into(),
            proxy: None,
            geoip: false,
            os: None,
            timezone: None,
            locale: None,
            pass_challenges: false,
            headed: false,
            profile_dir: None,
            chrome_binary: None,
            license_key: None,
            allowed_domains: vec!["*".into()],
            allowed_private_hosts: Vec::new(),
            timeout: Duration::from_secs(1),
        }
    }

    fn scripted_tool(script: Value, allowed: &[&str], timeout: Duration) -> BrowserBridgeTool {
        let runs = std::env::temp_dir().join(format!(
            "flux-bridge-runs-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_file(&runs);
        let mut tool = BrowserBridgeTool::new(BrowserBridgeConfig {
            command: vec![
                std::env::current_exe()
                    .expect("test binary path")
                    .to_string_lossy()
                    .into_owned(),
                "--exact".into(),
                // libtest names a test without the crate, so this is the
                // module path minus `zeroclaw_runtime::`.
                "tools::browser_bridge::tests::scripted_sidecar".into(),
                "--nocapture".into(),
            ],
            engine: "camoucat".into(),
            proxy: None,
            geoip: false,
            os: None,
            timezone: None,
            locale: None,
            pass_challenges: false,
            headed: false,
            profile_dir: None,
            chrome_binary: None,
            license_key: None,
            allowed_domains: allowed.iter().map(|host| host.to_string()).collect(),
            allowed_private_hosts: Vec::new(),
            timeout,
        })
        .expect("the tool builds");
        tool.env.push((ENV_SCRIPT.to_string(), script.to_string()));
        tool.env
            .push((ENV_RUNS.to_string(), runs.to_string_lossy().into_owned()));
        tool
    }

    fn source(tool: BrowserBridgeTool, allowed: &[&str]) -> BrowserSource {
        BrowserSource::new(
            Arc::new(tool),
            allowed.iter().map(|host| host.to_string()).collect(),
        )
    }

    fn url(raw: &str) -> reqwest::Url {
        reqwest::Url::parse(raw).expect("a valid address")
    }

    fn page_script() -> Value {
        json!({
            "open": { "ok": true, "url": PAGE, "status": 200 },
            "url": { "ok": true, "url": PAGE },
            "title": { "ok": true, "title": "Score" },
            "text": { "ok": true, "text": "Final score 2-1" }
        })
    }

    #[tokio::test]
    async fn reads_a_page_through_the_sidecar() {
        let page = source(
            scripted_tool(page_script(), &["*"], Duration::from_secs(20)),
            &["*"],
        )
        .read(&url(PAGE))
        .await
        .expect("a page");
        assert_eq!(
            page.final_url.as_ref().map(reqwest::Url::as_str),
            Some(PAGE)
        );
        assert_eq!(page.title.as_deref(), Some("Score"));
        assert_eq!(page.text, "Final score 2-1");
    }

    #[tokio::test]
    async fn a_refusal_reaches_the_reader_as_a_block_or_a_rate_limit() {
        for (kind, status, expected) in [
            ("blocked", 403, "blocked"),
            ("blocked", 401, "blocked"),
            ("rate_limited", 429, "rate_limited"),
            ("failed", 500, "failed"),
        ] {
            let mut script = page_script();
            script["open"] =
                json!({ "ok": false, "kind": kind, "status": status, "message": "no" });
            let got = source(
                scripted_tool(script, &["*"], Duration::from_secs(20)),
                &["*"],
            )
            .read(&url(PAGE))
            .await;
            assert_eq!(
                got.as_ref().map_err(ReadError::code),
                Err(expected),
                "{kind} {status}: {got:?}"
            );
        }
    }

    #[tokio::test]
    async fn a_redirect_off_the_allowlist_is_denied_before_the_text_is_read() {
        let mut script = page_script();
        script["open"] = json!({ "ok": true, "url": "https://evil.test/", "status": 200 });
        script["url"] = json!({ "ok": true, "url": "https://evil.test/" });
        script["text"] = json!({ "ok": false, "kind": "failed", "message": "text was read" });
        let got = source(
            scripted_tool(script, &["example.com"], Duration::from_secs(20)),
            &["example.com"],
        )
        .read(&url(PAGE))
        .await;
        assert!(
            matches!(got, Err(ReadError::Denied(_))),
            "a redirect to an unlisted host must be denied, got {got:?}"
        );
    }

    #[tokio::test]
    async fn a_refused_address_starts_no_browser() {
        let tool = scripted_tool(page_script(), &["example.com"], Duration::from_secs(20));
        for raw in [
            "http://127.0.0.1/admin",
            "http://localhost/",
            "http://printer.local/",
            "https://user:pw@example.com/",
            "file:///etc/hosts",
            "https://notexample.com/",
        ] {
            let got = tool.execute(json!({ "action": "open", "url": raw })).await;
            assert!(got.is_err(), "{raw} must be refused: {got:?}");
        }
        assert!(
            tool.sidecar.lock().await.is_none(),
            "no sidecar may be started for a refused address"
        );

        // A listed private host is the owner's explicit exception.
        let mut tool = scripted_tool(page_script(), &["example.com"], Duration::from_secs(20));
        tool.allowed_private_hosts = vec!["printer.local".into()];
        let got = tool
            .execute(json!({ "action": "open", "url": "http://printer.local/" }))
            .await;
        assert!(got.is_ok(), "{got:?}");
    }

    #[tokio::test]
    async fn a_sidecar_that_stops_answering_is_replaced() {
        let mut script = page_script();
        script["exit_after"] = json!("url");
        script["only_run"] = json!(1);
        let source = source(
            scripted_tool(script, &["*"], Duration::from_secs(20)),
            &["*"],
        );

        let first = source.read(&url(PAGE)).await;
        assert!(
            matches!(first, Err(ReadError::Failed(_))),
            "a sidecar that exits must fail the read, got {first:?}"
        );

        let second = source.read(&url(PAGE)).await.expect("a fresh sidecar");
        assert_eq!(second.text, "Final score 2-1");
    }

    #[tokio::test]
    async fn a_sidecar_that_never_answers_is_killed_and_replaced() {
        let mut script = page_script();
        script["hang"] = json!("open");
        script["only_run"] = json!(1);
        let source = source(
            scripted_tool(script, &["*"], Duration::from_millis(300)),
            &["*"],
        );

        let first = source.read(&url(PAGE)).await;
        assert!(
            matches!(first, Err(ReadError::Failed(_))),
            "a sidecar that never answers must fail the read, got {first:?}"
        );

        let second = source.read(&url(PAGE)).await.expect("a fresh sidecar");
        assert_eq!(second.text, "Final score 2-1");
    }

    #[test]
    fn a_misconfigured_backend_fails_construction() {
        let mut config = base_config();
        config.command = Vec::new();
        assert!(BrowserBridgeTool::new(config).is_err());

        let mut config = base_config();
        config.command = vec![" ".into()];
        assert!(BrowserBridgeTool::new(config).is_err());

        let mut config = base_config();
        config.engine = "firefox".into();
        assert!(BrowserBridgeTool::new(config).is_err());

        let mut config = base_config();
        config.proxy = Some("ftp://proxy.example.com".into());
        assert!(BrowserBridgeTool::new(config).is_err());

        let mut config = base_config();
        config.os = Some("solaris".into());
        assert!(BrowserBridgeTool::new(config).is_err());

        let mut config = base_config();
        config.timeout = Duration::ZERO;
        assert!(BrowserBridgeTool::new(config).is_err());

        let mut config = base_config();
        config.engine = "chrome".into();
        assert!(
            BrowserBridgeTool::new(config).is_err(),
            "headless chrome announces itself in its user agent"
        );

        assert!(BrowserBridgeTool::new(base_config()).is_ok());
    }

    #[test]
    fn the_settings_travel_in_the_environment() {
        let tool = BrowserBridgeTool::new(BrowserBridgeConfig {
            engine: "cloakbrowser".into(),
            proxy: Some("socks5://user:pass@proxy.example.com:1080".into()),
            geoip: true,
            os: Some("windows".into()),
            timezone: Some("America/New_York".into()),
            locale: Some("en-US".into()),
            pass_challenges: true,
            headed: true,
            profile_dir: Some("/tmp/flux-profile".into()),
            chrome_binary: Some("/Applications/Google Chrome.app".into()),
            license_key: Some("cb-key".into()),
            ..base_config()
        })
        .expect("the tool builds");
        assert_eq!(
            tool.env,
            vec![
                (ENV_ENGINE.to_string(), "cloakbrowser".to_string()),
                (
                    ENV_PROXY.to_string(),
                    "socks5://user:pass@proxy.example.com:1080".to_string()
                ),
                (ENV_GEOIP.to_string(), "1".to_string()),
                (ENV_OS.to_string(), "windows".to_string()),
                (ENV_TIMEZONE.to_string(), "America/New_York".to_string()),
                (ENV_LOCALE.to_string(), "en-US".to_string()),
                (ENV_CHALLENGES.to_string(), "1".to_string()),
                (ENV_HEADED.to_string(), "1".to_string()),
                (ENV_PROFILE_DIR.to_string(), "/tmp/flux-profile".to_string()),
                (
                    ENV_CHROME_BINARY.to_string(),
                    "/Applications/Google Chrome.app".to_string()
                ),
                (ENV_LICENSE_KEY.to_string(), "cb-key".to_string())
            ]
        );
        assert!(
            !tool.command.iter().any(|arg| arg.contains("pass@")),
            "the proxy must not be visible on the command line"
        );
    }

    #[test]
    fn the_license_key_reaches_only_the_cloakbrowser_engine() {
        for engine in ["camoucat", "chrome"] {
            let tool = BrowserBridgeTool::new(BrowserBridgeConfig {
                engine: engine.into(),
                headed: engine == "chrome",
                license_key: Some("cb-key".into()),
                ..base_config()
            })
            .expect("the tool builds");
            assert!(
                !tool
                    .env
                    .iter()
                    .any(|(key, value)| key == ENV_LICENSE_KEY || value == "cb-key"),
                "{engine} must not see the license key: {:?}",
                tool.env
            );
        }
    }

    /// Live checks against the real sidecar. They need the engine installed, so
    /// they are ignored by default. Cargo runs the tests from the crate
    /// directory, so the command needs an absolute path to the bridge:
    ///
    /// ```sh
    /// ZEROCLAW_TEST_BRIDGE_COMMAND="python3 $PWD/crates/zeroclaw-runtime/sidecar/browser_bridge.py" \
    ///   cargo test -p zeroclaw-runtime --features tools-external --lib -- --ignored browser_bridge
    /// ```
    fn live_config(engine: &str) -> BrowserBridgeConfig {
        let command = std::env::var("ZEROCLAW_TEST_BRIDGE_COMMAND")
            .expect("set ZEROCLAW_TEST_BRIDGE_COMMAND to the sidecar argv, space separated");
        BrowserBridgeConfig {
            command: command.split_whitespace().map(str::to_string).collect(),
            engine: engine.into(),
            timeout: Duration::from_secs(60),
            ..base_config()
        }
    }

    async fn live_page(config: BrowserBridgeConfig, address: &str) -> flux_tools::Page {
        source(
            BrowserBridgeTool::new(config).expect("the tool builds"),
            &["*"],
        )
        .read(&url(address))
        .await
        .expect("a page")
    }

    #[tokio::test]
    #[ignore = "needs a Camoucat install"]
    async fn reads_a_live_page() {
        let page = live_page(live_config("camoucat"), "https://example.com/").await;
        assert_eq!(page.title.as_deref(), Some("Example Domain"), "{page:?}");
        assert!(!page.text.trim().is_empty(), "{page:?}");
    }

    /// Live check of the challenge path against Cloudflare's own demo, whose
    /// widget passes on its own. It proves the sidecar starts with challenge
    /// handling on and reads the page behind it; clicking a real interactive
    /// check is not something a public demo page offers.
    #[tokio::test]
    #[ignore = "needs a Camoucat install"]
    async fn reads_a_live_page_with_challenge_handling_on() {
        let mut config = live_config("camoucat");
        config.pass_challenges = true;
        let page = live_page(config, "https://demo.turnstile.workers.dev/").await;
        assert!(page.text.contains("Dummy Login Demo"), "{page:?}");
    }

    #[tokio::test]
    #[ignore = "needs Patchright and Google Chrome"]
    async fn reads_a_live_page_in_chrome() {
        let mut config = live_config("chrome");
        config.headed = true;
        config.profile_dir = Some(
            std::env::temp_dir()
                .join("flux-bridge-chrome-live")
                .to_string_lossy()
                .into_owned(),
        );
        let page = live_page(config, "https://example.com/").await;
        assert_eq!(page.title.as_deref(), Some("Example Domain"), "{page:?}");
        assert!(!page.text.trim().is_empty(), "{page:?}");
    }

    #[tokio::test]
    #[ignore = "needs CloakBrowser and a license key"]
    async fn reads_a_live_page_in_cloakbrowser() {
        let mut config = live_config("cloakbrowser");
        config.license_key = std::env::var(ENV_LICENSE_KEY).ok();
        let page = live_page(config, "https://example.com/").await;
        assert_eq!(page.title.as_deref(), Some("Example Domain"), "{page:?}");
        assert!(!page.text.trim().is_empty(), "{page:?}");
    }
}
