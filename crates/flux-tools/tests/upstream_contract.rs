//! Runs the real `web_fetch` against a local server. `HttpSource` depends on
//! how that tool words a refused request, so an upstream change must fail here.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::Arc;

use flux_tools::{HttpSource, PageSource, ReadError};
use url::Url;
use zeroclaw_config::policy::SecurityPolicy;
use zeroclaw_config::schema::FirecrawlConfig;
use zeroclaw_tools::web_fetch::WebFetchTool;

fn serve(status: &'static str, body: &'static str) -> Url {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    std::thread::spawn(move || {
        while let Ok((mut stream, _)) = listener.accept() {
            let mut request = [0_u8; 4096];
            let _ = stream.read(&mut request);
            let response = format!(
                "HTTP/1.1 {status}\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(response.as_bytes());
        }
    });
    Url::parse(&format!("http://{address}/")).unwrap()
}

fn source() -> HttpSource {
    let tool = WebFetchTool::new(
        Arc::new(SecurityPolicy::default()),
        vec!["*".into()],
        vec![],
        100_000,
        5,
        FirecrawlConfig::default(),
        vec!["127.0.0.1".into()],
        vec![],
    )
    .unwrap();
    HttpSource::new(Arc::new(tool))
}

#[tokio::test]
async fn real_web_fetch_outcomes_are_classified() {
    let page = source()
        .read(&serve("200 OK", "<p>Final score <b>2-1</b></p>"))
        .await
        .unwrap();
    assert!(page.text.contains("2-1"), "{}", page.text);

    let blocked = source().read(&serve("403 Forbidden", "no")).await;
    assert!(matches!(blocked, Err(ReadError::Blocked(_))), "{blocked:?}");

    let limited = source().read(&serve("429 Too Many Requests", "no")).await;
    assert!(
        matches!(limited, Err(ReadError::RateLimited(_))),
        "{limited:?}"
    );

    let empty = source().read(&serve("200 OK", "<div id=root></div>")).await;
    assert_eq!(empty, Err(ReadError::NeedsBrowser));
}
