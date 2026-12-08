//! The Messages engines (Anthropic and OpenRouter, A13) against a fake HTTP provider on loopback
//! (no real network): request shape, retries, byte-exact replay through the whole loop, and
//! OpenRouter's replay without thinking blocks.
mod support;

use luuna_agent::engine::{
    AgentEngine, AnthropicEngine, MessagesEngine, ModelRequest, Provider as Kind, RequestMessage,
    RetryPolicy,
};
use luuna_agent::host::Host;
use luuna_agent::Code;
use serde_json::value::RawValue;
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use support::*;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// One canned answer: status, extra headers, body.
type Canned = (u16, Vec<(&'static str, &'static str)>, String);

#[derive(Clone, Default)]
struct Provider {
    answers: Arc<Mutex<VecDeque<Canned>>>,
    /// Each request's header block (lowercased) and body.
    requests: Arc<Mutex<Vec<(String, String)>>>,
}

impl Provider {
    async fn start(answers: Vec<Canned>) -> (Provider, String) {
        Self::start_raw(answers, None).await
    }

    /// An optional wire response allows incomplete bodies and post-request disconnects.
    async fn start_raw(answers: Vec<Canned>, raw: Option<&'static str>) -> (Provider, String) {
        let provider = Provider {
            answers: Arc::new(Mutex::new(answers.into())),
            ..Provider::default()
        };
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/v1/messages", listener.local_addr().unwrap());
        let serving = provider.clone();
        tokio::spawn(async move {
            loop {
                let (mut stream, _) = listener.accept().await.unwrap();
                let provider = serving.clone();
                tokio::spawn(async move {
                    let mut data = Vec::new();
                    let mut buffer = [0u8; 8192];
                    let (head, body) = loop {
                        let n = stream.read(&mut buffer).await.unwrap();
                        if n == 0 {
                            return;
                        }
                        data.extend_from_slice(&buffer[..n]);
                        if let Some(at) = data.windows(4).position(|w| w == b"\r\n\r\n") {
                            let head = String::from_utf8_lossy(&data[..at]).to_lowercase();
                            let length = head
                                .lines()
                                .find_map(|l| l.strip_prefix("content-length:"))
                                .map(|v| v.trim().parse::<usize>().unwrap())
                                .unwrap_or(0);
                            while data.len() < at + 4 + length {
                                let n = stream.read(&mut buffer).await.unwrap();
                                data.extend_from_slice(&buffer[..n]);
                            }
                            break (
                                head,
                                String::from_utf8(data[at + 4..at + 4 + length].to_vec()).unwrap(),
                            );
                        }
                    };
                    provider.requests.lock().unwrap().push((head, body));
                    if let Some(response) = raw {
                        let _ = stream.write_all(response.as_bytes()).await;
                        let _ = stream.shutdown().await;
                        return;
                    }
                    let (status, headers, body) = provider
                        .answers
                        .lock()
                        .unwrap()
                        .pop_front()
                        .unwrap_or((500, vec![], "{}".into()));
                    let mut response = format!(
                        "HTTP/1.1 {status} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n",
                        body.len()
                    );
                    for (name, value) in headers {
                        response.push_str(&format!("{name}: {value}\r\n"));
                    }
                    response.push_str("\r\n");
                    response.push_str(&body);
                    let _ = stream.write_all(response.as_bytes()).await;
                    let _ = stream.shutdown().await;
                });
            }
        });
        (provider, url)
    }
}

fn fast() -> RetryPolicy {
    RetryPolicy {
        max_retries: 2,
        base_delay: Duration::from_millis(1),
        max_delay: Duration::from_millis(5),
        max_retry_after: Duration::from_secs(60),
    }
}

fn engine(url: &str, key: Option<&str>) -> AnthropicEngine {
    AnthropicEngine::new(url, key.map(String::from), fast(), Duration::from_secs(10)).unwrap()
}

fn request() -> ModelRequest {
    ModelRequest {
        model: "claude-sonnet-5-5".into(),
        max_tokens: 100,
        system: "sys".into(),
        tools: vec![],
        messages: vec![RequestMessage {
            role: "user",
            content: RawValue::from_string("\"hi\"".into()).unwrap(),
        }],
        effort: None,
        thinking: None,
        tools_disabled: false,
    }
}

#[tokio::test]
async fn sends_the_messages_api_request_with_the_key_and_version() {
    let (provider, url) = Provider::start(vec![(200, vec![], text_reply("hello"))]).await;
    let response = engine(&url, Some("sk-test-not-real"))
        .send(&request())
        .await
        .unwrap();
    assert_eq!(response.raw.get(), text_reply("hello"));
    let requests = provider.requests.lock().unwrap();
    let (head, body) = &requests[0];
    assert!(head.starts_with("post /v1/messages"));
    assert!(head.contains("x-api-key: sk-test-not-real"));
    assert!(head.contains("anthropic-version: 2023-06-01"));
    assert_eq!(
        body,
        r#"{"model":"claude-sonnet-5-5","max_tokens":100,"system":"sys","messages":[{"role":"user","content":"hi"}]}"#
    );
}

#[tokio::test]
async fn retries_overload_then_succeeds() {
    let (provider, url) = Provider::start(vec![
        (
            529,
            vec![],
            r#"{"type":"error","error":{"message":"SECRETECHO"}}"#.into(),
        ),
        (503, vec![("retry-after", "0")], "{}".into()),
        (200, vec![], text_reply("ok")),
    ])
    .await;
    engine(&url, Some("k")).send(&request()).await.unwrap();
    assert_eq!(provider.requests.lock().unwrap().len(), 3);
}

#[tokio::test]
async fn gives_up_after_two_retries_without_echoing_the_body() {
    let (provider, url) = Provider::start(vec![
        (500, vec![], "{\"echo\":\"SECRETECHO\"}".into()),
        (500, vec![], "{}".into()),
        (500, vec![], "{}".into()),
        (200, vec![], text_reply("too late")),
    ])
    .await;
    let error = engine(&url, Some("k")).send(&request()).await.unwrap_err();
    assert_eq!(error.code, Code::ModelRetryExhausted);
    assert!(!error.message.contains("SECRETECHO"));
    assert_eq!(provider.requests.lock().unwrap().len(), 3);
}

#[tokio::test]
async fn a_429_without_retry_after_is_final_and_400_is_not_retried() {
    let (provider, url) = Provider::start(vec![(429, vec![], "{}".into())]).await;
    let error = engine(&url, Some("k")).send(&request()).await.unwrap_err();
    assert_eq!(error.code, Code::ProviderError);
    assert_eq!(provider.requests.lock().unwrap().len(), 1);

    let (provider, url) = Provider::start(vec![
        (429, vec![("retry-after", "0")], "{}".into()),
        (200, vec![], text_reply("ok")),
    ])
    .await;
    engine(&url, Some("k")).send(&request()).await.unwrap();
    assert_eq!(provider.requests.lock().unwrap().len(), 2);

    let (provider, url) = Provider::start(vec![(400, vec![], "{}".into())]).await;
    assert_eq!(
        engine(&url, Some("k"))
            .send(&request())
            .await
            .unwrap_err()
            .code,
        Code::ProviderError
    );
    assert_eq!(provider.requests.lock().unwrap().len(), 1);

    let (provider, url) =
        Provider::start(vec![(500, vec![("x-should-retry", "false")], "{}".into())]).await;
    assert_eq!(
        engine(&url, Some("k"))
            .send(&request())
            .await
            .unwrap_err()
            .code,
        Code::ProviderError
    );
    assert_eq!(provider.requests.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn a_cut_off_response_body_is_final() {
    let (provider, url) = Provider::start_raw(
        vec![],
        Some("HTTP/1.1 200 OK\r\ncontent-length: 1000\r\nconnection: close\r\n\r\n{"),
    )
    .await;
    let error = engine(&url, Some("k")).send(&request()).await.unwrap_err();
    assert_eq!(error.code, Code::ProviderError, "{error}");
    assert!(error.message.contains("cut off"), "{error}");
    assert_eq!(provider.requests.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn a_disconnect_after_receiving_the_request_is_final() {
    let (provider, url) = Provider::start_raw(vec![], Some("")).await;
    let error = engine(&url, Some("k")).send(&request()).await.unwrap_err();
    assert_eq!(error.code, Code::ProviderError, "{error}");
    assert_eq!(error.message, "the Anthropic request failed");
    assert_eq!(provider.requests.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn retry_true_cannot_promote_final_statuses_or_a_429_without_usable_advice() {
    for (status, advice) in [(400, None), (429, None), (429, Some("invalid"))] {
        let mut headers = vec![("x-should-retry", "true")];
        if let Some(advice) = advice {
            headers.push(("retry-after", advice));
        }
        let (provider, url) = Provider::start(vec![(status, headers, "{}".into())]).await;
        let error = engine(&url, Some("k")).send(&request()).await.unwrap_err();
        assert_eq!(error.code, Code::ProviderError, "{error}");
        assert_eq!(provider.requests.lock().unwrap().len(), 1);
    }
}

#[tokio::test]
async fn retry_advice_above_the_cap_is_final_without_waiting() {
    for header in [("retry-after", "61"), ("retry-after-ms", "61000")] {
        let (provider, url) = Provider::start(vec![(429, vec![header], "{}".into())]).await;
        let error = tokio::time::timeout(
            Duration::from_secs(1),
            engine(&url, Some("k")).send(&request()),
        )
        .await
        .expect("advice above the cap must not cause a sleep")
        .unwrap_err();
        assert_eq!(error.code, Code::ProviderError, "{error}");
        assert_eq!(provider.requests.lock().unwrap().len(), 1);
    }
}

#[tokio::test]
async fn a_missing_key_fails_without_a_request() {
    let (provider, url) = Provider::start(vec![]).await;
    let error = engine(&url, None).send(&request()).await.unwrap_err();
    assert_eq!(error.code, Code::ProviderError);
    assert!(error.message.contains("lu auth set ANTHROPIC_API_KEY"));
    assert!(error.message.contains("restart the runtime"));
    assert!(provider.requests.lock().unwrap().is_empty());
}

#[tokio::test]
async fn thinking_bytes_reach_the_provider_unchanged_through_the_loop() {
    let content = r#"[{"type":"thinking","thinking":"hmm — ok","signature":"Eq\/ZmFrZQ=="},  {"type":"tool_use","id":"toolu_9","name":"search","input":{"q":"x"}}]"#;
    let first = format!(
        r#"{{"id":"msg_1","type":"message","role":"assistant","model":"claude-sonnet-5-5","content":{content},"stop_reason":"tool_use","stop_sequence":null,"usage":{{"input_tokens":5,"output_tokens":6}}}}"#
    );
    let (provider, url) = Provider::start(vec![
        (200, vec![], first),
        (200, vec![], text_reply("answer")),
    ])
    .await;
    let fixture = Fixture::new("test-app");
    let host = Host::new(
        fixture.paths.clone(),
        Arc::new(engine(&url, Some("k"))),
        None,
    )
    .unwrap();
    let (mut session, mut events) = hello(&host, &fixture.token, &KEY);
    let mut request = open_request(None, &["search"]);
    request.thinking = Some(serde_json::json!({"type": "adaptive"}));
    request.effort = Some("high".into());
    let (reply, _) = host.open(&mut session, request).unwrap();
    let id = serde_json::from_str::<serde_json::Value>(&reply).unwrap()["conversation_id"]
        .as_str()
        .unwrap()
        .to_string();
    submit(&host, &session, &id, "r1", "q");
    let call = until(&mut events, "tool_call").await.pop().unwrap();
    tool_result(
        &host,
        &session,
        &id,
        "toolu_9",
        call["park_token"].as_str().unwrap(),
        "found",
    )
    .unwrap();
    until(&mut events, "turn_finished").await;
    let requests = provider.requests.lock().unwrap();
    let second = &requests[1].1;
    assert!(
        second.contains(&format!(r#"{{"role":"assistant","content":{content}}}"#)),
        "{second}"
    );
    assert!(second.contains(r#""thinking":{"type":"adaptive"}"#));
    assert!(second.contains(r#""output_config":{"effort":"high"}"#));
    assert!(second.contains(
        r#"{"type":"tool_result","tool_use_id":"toolu_9","content":"found","is_error":false}"#
    ));
}

#[tokio::test]
async fn a_timeout_is_final_and_never_retried() {
    // A provider that reads the request and never answers.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/v1/messages", listener.local_addr().unwrap());
    let accepted = Arc::new(Mutex::new(0usize));
    let counter = accepted.clone();
    tokio::spawn(async move {
        let mut held = Vec::new();
        loop {
            let (stream, _) = listener.accept().await.unwrap();
            *counter.lock().unwrap() += 1;
            held.push(stream);
        }
    });
    let engine =
        AnthropicEngine::new(&url, Some("k".into()), fast(), Duration::from_millis(200)).unwrap();
    let error = engine.send(&request()).await.unwrap_err();
    assert_eq!(error.code, Code::ProviderError, "{error}");
    assert!(error.message.contains("timed out"), "{error}");
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(
        *accepted.lock().unwrap(),
        1,
        "a timed-out request is not sent again"
    );
}

fn openrouter(url: &str, key: Option<&str>) -> MessagesEngine {
    MessagesEngine::for_provider(
        Kind::OpenRouter,
        url,
        key.map(String::from),
        fast(),
        Duration::from_secs(10),
    )
    .unwrap()
}

/// A profile that allows both providers, with a token for it.
const BOTH: &str = r#"profile = "both-app"
providers = ["anthropic", "openrouter"]
models = ["claude-sonnet-5-5", "deepseek/deepseek-v4-flash"]
max_tool_rounds = 2
max_output_tokens = 1000
[[tools]]
name = "search"
kind = "read"
"#;

fn both_token(fixture: &Fixture) -> String {
    std::fs::write(fixture.paths.profiles.join("both-app.toml"), BOTH).unwrap();
    luuna_agent::tokens::mint(&fixture.paths.tokens, "both-app").unwrap()
}

#[tokio::test]
async fn openrouter_sends_a_bearer_key_and_no_claude_controls() {
    let (provider, url) = Provider::start(vec![(200, vec![], text_reply("hello"))]).await;
    let mut request = request();
    request.model = "deepseek/deepseek-v4-flash".into();
    request.effort = Some("high".into());
    request.thinking = Some(serde_json::json!({"type": "adaptive"}));
    let engine = openrouter(&url, Some("sk-or-test-not-real"));
    assert_eq!(engine.provider(), "openrouter");
    engine.send(&request).await.unwrap();
    let requests = provider.requests.lock().unwrap();
    let (head, body) = &requests[0];
    assert!(
        head.contains("authorization: bearer sk-or-test-not-real"),
        "{head}"
    );
    assert!(!head.contains("x-api-key"));
    assert!(!head.contains("anthropic-version"));
    assert_eq!(
        body,
        r#"{"model":"deepseek/deepseek-v4-flash","max_tokens":100,"system":"sys","messages":[{"role":"user","content":"hi"}],"provider":{"data_collection":"deny"}}"#
    );
}

#[tokio::test]
async fn a_missing_openrouter_key_names_its_variable() {
    let (provider, url) = Provider::start(vec![]).await;
    let error = openrouter(&url, None).send(&request()).await.unwrap_err();
    assert_eq!(error.code, Code::ProviderError);
    assert!(error.message.contains("OPENROUTER_API_KEY"), "{error}");
    assert!(error.message.contains("OpenRouter"), "{error}");
    assert!(provider.requests.lock().unwrap().is_empty());
}

#[tokio::test]
async fn openrouter_replays_everything_but_thinking_through_the_loop() {
    // A model that returns a thinking block without a signature: replaying it would be refused.
    let content = r#"[{"type":"thinking","thinking":"unsigned"},{"type":"text","text":"Let me look."},  {"type":"tool_use","id":"call_9","name":"search","input":{"q":"x"}}]"#;
    let first = format!(
        r#"{{"id":"gen-1","type":"message","role":"assistant","model":"deepseek/deepseek-v4-flash","content":{content},"stop_reason":"tool_use","usage":{{"input_tokens":5,"output_tokens":6}}}}"#
    );
    let (anthropic, anthropic_url) = Provider::start(vec![]).await;
    let (provider, url) = Provider::start(vec![
        (200, vec![], first),
        (200, vec![], text_reply("answer")),
    ])
    .await;
    let fixture = Fixture::new("test-app");
    let token = both_token(&fixture);
    let host = Host::with_engines(
        fixture.paths.clone(),
        vec![
            Arc::new(engine(&anthropic_url, Some("k"))),
            Arc::new(openrouter(&url, Some("k"))),
        ],
        None,
    )
    .unwrap();
    let (mut session, mut events) = hello(&host, &token, &KEY);
    let mut request = open_request(None, &["search"]);
    request.model = "deepseek/deepseek-v4-flash".into();
    request.provider = Some("openrouter".into());
    request.thinking = Some(serde_json::json!({"type": "adaptive"}));
    let (reply, _) = host.open(&mut session, request).unwrap();
    let id = serde_json::from_str::<serde_json::Value>(&reply).unwrap()["conversation_id"]
        .as_str()
        .unwrap()
        .to_string();
    submit(&host, &session, &id, "r1", "q");
    let call = until(&mut events, "tool_call").await.pop().unwrap();
    tool_result(
        &host,
        &session,
        &id,
        "call_9",
        call["park_token"].as_str().unwrap(),
        "found",
    )
    .unwrap();
    until(&mut events, "turn_finished").await;
    assert!(
        anthropic.requests.lock().unwrap().is_empty(),
        "only OpenRouter is called"
    );
    let requests = provider.requests.lock().unwrap();
    let second = &requests[1].1;
    assert!(
        second.contains(
            r#"{"role":"assistant","content":[{"type":"text","text":"Let me look."},{"type":"tool_use","id":"call_9","name":"search","input":{"q":"x"}}]}"#
        ),
        "{second}"
    );
    assert!(!second.contains("unsigned"), "{second}");
    assert!(!second.contains(r#""thinking""#), "{second}");
    assert!(second.contains(
        r#"{"type":"tool_result","tool_use_id":"call_9","content":"found","is_error":false}"#
    ));
}

#[tokio::test]
async fn a_provider_must_be_allowed_and_match_the_model() {
    let fixture = Fixture::new("test-app");
    let host = fixture.host(FakeEngine::new(vec![]));
    // test-app allows Anthropic only.
    let (mut session, _events) = hello(&host, &fixture.token, &KEY);
    let mut request = open_request(None, &[]);
    request.provider = Some("openrouter".into());
    let error = host.open(&mut session, request).unwrap_err();
    assert_eq!(error.code, Code::BadRequest);
    assert!(error.message.contains("openrouter"), "{error}");
    let mut request = open_request(None, &[]);
    request.provider = Some("nobody".into());
    assert_eq!(
        host.open(&mut session, request).unwrap_err().code,
        Code::BadRequest
    );

    let token = both_token(&fixture);
    let (mut session, _events) = hello(&host, &token, &KEY);
    let mut request = open_request(None, &[]);
    request.provider = Some("openrouter".into());
    let error = host.open(&mut session, request).unwrap_err();
    assert_eq!(
        error.code,
        Code::BadRequest,
        "an Anthropic id on OpenRouter"
    );
    let mut request = open_request(None, &[]);
    request.model = "deepseek/deepseek-v4-flash".into();
    let error = host.open(&mut session, request).unwrap_err();
    assert_eq!(
        error.code,
        Code::BadRequest,
        "an OpenRouter slug without the provider"
    );
    let mut request = open_request(None, &[]);
    request.model = "deepseek/deepseek-v4-flash".into();
    request.provider = Some("openrouter".into());
    host.open(&mut session, request).unwrap();
}

#[tokio::test]
async fn a_missing_key_turn_names_the_remedy_without_a_request() {
    let (provider, url) = Provider::start(vec![]).await;
    let fixture = Fixture::new("test-app");
    let host = Host::with_engines(
        fixture.paths.clone(),
        vec![Arc::new(engine(&url, None))],
        None,
    )
    .unwrap();
    let (mut session, mut events) = hello(&host, &fixture.token, &KEY);
    let (reply, _) = host.open(&mut session, open_request(None, &[])).unwrap();
    let id = serde_json::from_str::<serde_json::Value>(&reply).unwrap()["conversation_id"]
        .as_str()
        .unwrap()
        .to_string();
    submit(&host, &session, &id, "r1", "q");
    let failed = until(&mut events, "turn_failed").await.pop().unwrap();
    assert_eq!(failed["code"], "provider_error", "{failed}");
    assert!(failed.to_string().contains("lu auth set ANTHROPIC_API_KEY"));
    assert!(failed.to_string().contains("restart the runtime"));
    assert!(provider.requests.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_turn_on_a_provider_without_an_engine_fails_cleanly() {
    let fixture = Fixture::new("test-app");
    let token = both_token(&fixture);
    // Only an Anthropic engine (FakeEngine serves "anthropic").
    let host = fixture.host(FakeEngine::new(vec![]));
    let (mut session, mut events) = hello(&host, &token, &KEY);
    let mut request = open_request(None, &[]);
    request.model = "deepseek/deepseek-v4-flash".into();
    request.provider = Some("openrouter".into());
    let (reply, _) = host.open(&mut session, request).unwrap();
    let id = serde_json::from_str::<serde_json::Value>(&reply).unwrap()["conversation_id"]
        .as_str()
        .unwrap()
        .to_string();
    submit(&host, &session, &id, "r1", "q");
    let failed = until(&mut events, "turn_failed").await.pop().unwrap();
    assert_eq!(failed["code"], "provider_error", "{failed}");
}
