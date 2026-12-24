//! Behavior of the web reading entry point, driven by scripted tools.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use flux_tools::{
    BrowserSource, HttpSource, ReadError, Render, SourceKind, WebReadTool, WebReader,
};
use serde_json::{Value, json};
use url::Url;
use zeroclaw_api::attribution::ToolKind;
use zeroclaw_api::tool::{Tool, ToolResult};

/// Answers by `action` for the browser, or by the key `fetch` for web_fetch,
/// and records every call.
struct Scripted {
    replies: HashMap<&'static str, Result<String, String>>,
    calls: Mutex<Vec<String>>,
}

impl Scripted {
    fn new(replies: &[(&'static str, Result<&str, &str>)]) -> Arc<Self> {
        Arc::new(Self {
            replies: replies
                .iter()
                .map(|(key, reply)| (*key, reply.map(String::from).map_err(String::from)))
                .collect(),
            calls: Mutex::new(Vec::new()),
        })
    }

    fn calls(&self) -> Vec<String> {
        self.calls.lock().unwrap().clone()
    }
}

zeroclaw_api::tool_attribution!(Scripted, ToolKind::Plugin);

#[async_trait]
impl Tool for Scripted {
    fn name(&self) -> &str {
        "scripted"
    }
    fn description(&self) -> &str {
        "scripted"
    }
    fn parameters_schema(&self) -> Value {
        json!({})
    }
    async fn execute(&self, args: Value) -> anyhow::Result<ToolResult> {
        let key = args
            .get("action")
            .and_then(Value::as_str)
            .unwrap_or("fetch");
        self.calls.lock().unwrap().push(key.to_string());
        Ok(match self.replies.get(key) {
            Some(Ok(text)) => ToolResult::ok(text.clone()),
            Some(Err(error)) => ToolResult::err(error.clone()),
            None => ToolResult::err(format!("unexpected call: {key}")),
        })
    }
}

fn browser_page(url: &str, title: &str, text: &str) -> Arc<Scripted> {
    let url = json!({ "url": url }).to_string();
    let title = json!({ "title": title }).to_string();
    let text = json!({ "text": text }).to_string();
    Scripted::new(&[
        ("open", Ok("{}")),
        ("get_url", Ok(&url)),
        ("get_title", Ok(&title)),
        ("get_text", Ok(&text)),
    ])
}

fn reader(fetch: &Arc<Scripted>, browser: Option<&Arc<Scripted>>, hosts: &[&str]) -> WebReader {
    reader_with_fallback(fetch, browser, hosts, false)
}

fn reader_with_fallback(
    fetch: &Arc<Scripted>,
    browser: Option<&Arc<Scripted>>,
    hosts: &[&str],
    escalate_on_block: bool,
) -> WebReader {
    let browser = browser.map(|tool| {
        let hosts = hosts.iter().map(|host| host.to_string()).collect();
        Arc::new(BrowserSource::new(tool.clone(), hosts)) as Arc<dyn flux_tools::PageSource>
    });
    WebReader::new(
        Arc::new(HttpSource::new(fetch.clone())),
        browser,
        Duration::from_secs(60),
    )
    .escalate_on_block(escalate_on_block)
}

fn url(raw: &str) -> Url {
    Url::parse(raw).unwrap()
}

const PAGE: &str = "https://example.com/score";

#[tokio::test]
async fn plain_page_never_opens_the_browser() {
    let fetch = Scripted::new(&[("fetch", Ok("Final score 2-1"))]);
    let browser = browser_page(PAGE, "t", "x");
    let (source, page) = reader(&fetch, Some(&browser), &["*"])
        .read(&url(PAGE), Render::Auto)
        .await
        .unwrap();
    assert_eq!(source, SourceKind::Http);
    assert_eq!(page.text, "Final score 2-1");
    assert!(browser.calls().is_empty());
}

#[tokio::test]
async fn script_only_page_falls_back_to_a_read_only_browser_session() {
    let fetch = Scripted::new(&[("fetch", Ok("Please enable JavaScript to continue"))]);
    let browser = browser_page(PAGE, "Score", "Final score 2-1");
    let (source, page) = reader(&fetch, Some(&browser), &["example.com"])
        .read(&url(PAGE), Render::Auto)
        .await
        .unwrap();
    assert_eq!(source, SourceKind::Browser);
    assert_eq!(page.text, "Final score 2-1");
    assert_eq!(
        browser.calls(),
        ["open", "get_url", "get_title", "get_text"]
    );
}

#[tokio::test]
async fn a_refused_request_is_not_retried_in_the_browser() {
    for (error, code) in [
        ("HTTP 403 Forbidden", "blocked"),
        ("HTTP 401 Unauthorized", "blocked"),
        ("HTTP 429 Too Many Requests", "rate_limited"),
        ("HTTP 500 Internal Server Error", "failed"),
    ] {
        let fetch = Scripted::new(&[("fetch", Err(error))]);
        let browser = browser_page(PAGE, "t", "x");
        let got = reader(&fetch, Some(&browser), &["*"])
            .read(&url(PAGE), Render::Auto)
            .await
            .unwrap_err();
        assert_eq!(got.code(), code, "{error}");
        assert!(browser.calls().is_empty(), "{error}");
    }
}

#[tokio::test]
async fn a_bot_check_is_a_block_in_either_source() {
    let fetch = Scripted::new(&[("fetch", Ok("Verify you are human by completing the action"))]);
    let got = reader(&fetch, None, &[])
        .read(&url(PAGE), Render::Auto)
        .await;
    assert!(matches!(got, Err(ReadError::Blocked(_))));

    let browser = browser_page(PAGE, "Just a moment...", "example.com");
    let got = reader(&fetch, Some(&browser), &["*"])
        .read(&url(PAGE), Render::Always)
        .await;
    assert!(matches!(got, Err(ReadError::Blocked(_))));
}

#[tokio::test]
async fn a_refused_plain_read_may_be_retried_in_the_browser() {
    let fetch = Scripted::new(&[("fetch", Err("HTTP 403 Forbidden"))]);
    let browser = browser_page(PAGE, "Score", "Final score 2-1");
    let (source, page) = reader_with_fallback(&fetch, Some(&browser), &["*"], true)
        .read(&url(PAGE), Render::Auto)
        .await
        .unwrap();
    assert_eq!(source, SourceKind::Browser);
    assert_eq!(page.text, "Final score 2-1");
    assert_eq!(
        browser.calls(),
        ["open", "get_url", "get_title", "get_text"]
    );
}

#[tokio::test]
async fn escalation_changes_nothing_without_a_browser_or_an_opt_in() {
    let fetch = Scripted::new(&[("fetch", Err("HTTP 403 Forbidden"))]);
    let browser = browser_page(PAGE, "t", "x");

    let got = reader_with_fallback(&fetch, Some(&browser), &["*"], false)
        .read(&url(PAGE), Render::Auto)
        .await;
    assert!(matches!(got, Err(ReadError::Blocked(_))));
    assert!(browser.calls().is_empty());

    let got = reader_with_fallback(&fetch, None, &[], true)
        .read(&url(PAGE), Render::Auto)
        .await;
    assert!(matches!(got, Err(ReadError::Blocked(_))));
}

#[tokio::test]
async fn a_rate_limit_is_never_escalated() {
    let fetch = Scripted::new(&[("fetch", Err("HTTP 429 Too Many Requests"))]);
    let browser = browser_page(PAGE, "t", "x");
    let got = reader_with_fallback(&fetch, Some(&browser), &["*"], true)
        .read(&url(PAGE), Render::Auto)
        .await;
    assert!(matches!(got, Err(ReadError::RateLimited(_))));
    assert!(browser.calls().is_empty());
}

#[tokio::test(start_paused = true)]
async fn a_host_that_refuses_the_browser_too_is_paused() {
    let fetch = Scripted::new(&[("fetch", Err("HTTP 403 Forbidden"))]);
    let browser = browser_page(PAGE, "Just a moment...", "Checking your browser");
    let reader = reader_with_fallback(&fetch, Some(&browser), &["*"], true);

    assert!(matches!(
        reader.read(&url(PAGE), Render::Auto).await,
        Err(ReadError::Blocked(_))
    ));
    assert_eq!(fetch.calls().len(), 1);
    assert_eq!(browser.calls().len(), 4);

    // The cooldown covers the host, whichever source refused it.
    let other = url("https://EXAMPLE.com/other");
    assert!(reader.read(&other, Render::Auto).await.is_err());
    assert!(reader.read(&other, Render::Always).await.is_err());
    assert_eq!(fetch.calls().len(), 1);
    assert_eq!(browser.calls().len(), 4);
}

#[tokio::test]
async fn the_tool_says_when_a_refusal_is_retried_in_the_browser() {
    let fetch = Scripted::new(&[("fetch", Ok("abc"))]);
    let plain = WebReadTool::new(reader(&fetch, None, &[]));
    assert!(!plain.description().contains("refuses a plain request"));
    let escalating = WebReadTool::new(reader_with_fallback(&fetch, None, &[], true));
    assert!(escalating.description().contains("refuses a plain request"));
}

#[tokio::test(start_paused = true)]
async fn a_host_that_needed_the_browser_skips_plain_http_next_time() {
    let fetch = Scripted::new(&[("fetch", Ok("Please enable JavaScript to continue"))]);
    let browser = browser_page(PAGE, "Score", "Final score 2-1");
    let reader = reader(&fetch, Some(&browser), &["*"]);

    assert!(reader.read(&url(PAGE), Render::Auto).await.is_ok());
    assert_eq!(fetch.calls().len(), 1);

    // The host is remembered: the next read asks the browser only.
    assert!(
        reader
            .read(&url("https://example.com/other"), Render::Auto)
            .await
            .is_ok()
    );
    assert_eq!(fetch.calls().len(), 1);
    assert_eq!(browser.calls().len(), 8);

    // Another host still starts with plain HTTP.
    let _ = reader
        .read(&url("https://example.org/"), Render::Auto)
        .await;
    assert_eq!(fetch.calls().len(), 2);

    // The memory expires with the cooldown.
    tokio::time::advance(Duration::from_secs(61)).await;
    assert!(reader.read(&url(PAGE), Render::Auto).await.is_ok());
    assert_eq!(fetch.calls().len(), 3);
}

#[tokio::test]
async fn a_refused_host_is_asked_in_the_browser_first_next_time() {
    let fetch = Scripted::new(&[("fetch", Err("HTTP 403 Forbidden"))]);
    let browser = browser_page(PAGE, "Score", "Final score 2-1");
    let reader = reader_with_fallback(&fetch, Some(&browser), &["*"], true);

    assert!(reader.read(&url(PAGE), Render::Auto).await.is_ok());
    assert!(reader.read(&url(PAGE), Render::Auto).await.is_ok());
    assert_eq!(
        fetch.calls().len(),
        1,
        "the refused host is not asked again"
    );
}

#[tokio::test]
async fn plain_http_only_reads_never_reach_the_browser_or_its_memory() {
    let fetch = Scripted::new(&[("fetch", Ok("Please enable JavaScript to continue"))]);
    let browser = browser_page(PAGE, "t", "x");
    let reader = reader(&fetch, Some(&browser), &["*"]);

    for _ in 0..2 {
        let got = reader.read(&url(PAGE), Render::Never).await;
        assert_eq!(got.unwrap_err(), ReadError::NeedsBrowser);
    }
    assert_eq!(fetch.calls().len(), 2);
    assert!(browser.calls().is_empty());
}

#[tokio::test]
async fn a_long_article_about_captchas_is_still_a_page() {
    let article = format!("How to complete the captcha. {}", "word ".repeat(1_000));
    let fetch = Scripted::new(&[("fetch", Ok(&article))]);
    assert!(
        reader(&fetch, None, &[])
            .read(&url(PAGE), Render::Auto)
            .await
            .is_ok()
    );
}

#[tokio::test(start_paused = true)]
async fn a_blocked_host_is_left_alone_until_the_cooldown_ends() {
    let fetch = Scripted::new(&[("fetch", Err("HTTP 429 Too Many Requests"))]);
    let browser = browser_page(PAGE, "t", "x");
    let reader = reader(&fetch, Some(&browser), &["*"]);

    assert!(reader.read(&url(PAGE), Render::Auto).await.is_err());
    // Neither another path on the host nor the browser gets around the pause.
    let other = url("https://EXAMPLE.com/other");
    assert!(reader.read(&other, Render::Auto).await.is_err());
    assert!(reader.read(&other, Render::Always).await.is_err());
    assert_eq!(fetch.calls().len(), 1);
    assert!(browser.calls().is_empty());

    // Another host is unaffected.
    let _ = reader
        .read(&url("https://example.org/"), Render::Auto)
        .await;
    assert_eq!(fetch.calls().len(), 2);

    tokio::time::advance(Duration::from_secs(61)).await;
    let _ = reader.read(&url(PAGE), Render::Auto).await;
    assert_eq!(fetch.calls().len(), 3);
}

#[tokio::test]
async fn browser_redirects_are_checked_before_the_text_is_read() {
    let fetch = Scripted::new(&[]);
    for landed in [
        "https://evil.test/",
        "https://notexample.com/",
        "http://127.0.0.1/admin",
        "http://[::1]/",
        "file:///etc/hosts",
    ] {
        let browser = browser_page(landed, "t", "secret");
        let got = reader(&fetch, Some(&browser), &["example.com"])
            .read(&url(PAGE), Render::Always)
            .await;
        assert!(matches!(got, Err(ReadError::Denied(_))), "{landed}");
        assert!(
            !browser.calls().contains(&"get_text".to_string()),
            "{landed}"
        );
    }
    // Local names stay off limits even when every public host is allowed.
    for landed in [
        "http://localhost/",
        "http://printer.local/",
        "http://10.0.0.1/",
    ] {
        let browser = browser_page(landed, "t", "secret");
        let got = reader(&fetch, Some(&browser), &["*"])
            .read(&url(PAGE), Render::Always)
            .await;
        assert!(matches!(got, Err(ReadError::Denied(_))), "{landed}");
    }
    let browser = browser_page("https://www.example.com/score", "t", "ok");
    let got = reader(&fetch, Some(&browser), &["example.com"])
        .read(&url(PAGE), Render::Always)
        .await;
    assert!(got.is_ok());
}

#[tokio::test]
async fn unsupported_addresses_never_reach_a_source() {
    let fetch = Scripted::new(&[("fetch", Ok("x"))]);
    let reader = reader(&fetch, None, &[]);
    for raw in [
        "file:///etc/hosts",
        "ftp://example.com/",
        "https://user:pw@example.com/",
    ] {
        let got = reader.read(&url(raw), Render::Auto).await;
        assert!(matches!(got, Err(ReadError::Denied(_))), "{raw}");
    }
    assert!(fetch.calls().is_empty());
}

#[tokio::test]
async fn tool_returns_citable_evidence_or_a_stable_error_code() {
    let fetch = Scripted::new(&[("fetch", Ok("abc"))]);
    let tool = WebReadTool::new(reader(&fetch, None, &[]));
    let result = tool.execute(json!({ "url": PAGE })).await.unwrap();
    assert!(result.success);
    let data = result.output.data().unwrap();
    assert_eq!(data["source"], "http");
    assert_eq!(data["requested_url"], PAGE);
    assert_eq!(data["final_url"], Value::Null);
    assert_eq!(
        data["sha256"],
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );

    let fetch = Scripted::new(&[("fetch", Err("HTTP 403 Forbidden"))]);
    let tool = WebReadTool::new(reader(&fetch, None, &[]));
    let result = tool.execute(json!({ "url": PAGE })).await.unwrap();
    assert!(!result.success);
    assert!(result.error.unwrap().starts_with("blocked: "));

    for args in [
        json!({}),
        json!({ "url": "nope" }),
        json!({ "url": PAGE, "render": "force" }),
    ] {
        assert!(!tool.execute(args).await.unwrap().success);
    }
}
