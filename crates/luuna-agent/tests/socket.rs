//! End to end over a real Unix socket: framing, authentication, a full tool round, and refusal of
//! a peer the verifier rejects.
#![cfg(unix)]
mod support;

use luuna_agent::server::{self, CallerVerifier, SameUser};
use serde_json::{json, Value};
use std::sync::Arc;
use std::time::Duration;
use support::*;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::unix::{OwnedReadHalf, OwnedWriteHalf};
use tokio::net::UnixStream;

struct Client {
    lines: tokio::io::Lines<BufReader<OwnedReadHalf>>,
    writer: OwnedWriteHalf,
}

impl Client {
    async fn connect(path: &std::path::Path) -> Client {
        let stream = UnixStream::connect(path).await.unwrap();
        let (reader, writer) = stream.into_split();
        Client {
            lines: BufReader::new(reader).lines(),
            writer,
        }
    }
    async fn send(&mut self, value: Value) {
        self.send_raw(&value.to_string()).await;
    }
    async fn send_raw(&mut self, line: &str) {
        self.writer.write_all(line.as_bytes()).await.unwrap();
        self.writer.write_all(b"\n").await.unwrap();
    }
    async fn next(&mut self) -> Value {
        let line = tokio::time::timeout(Duration::from_secs(5), self.lines.next_line())
            .await
            .expect("no line")
            .unwrap()
            .expect("closed");
        serde_json::from_str(&line).unwrap()
    }
    /// Reads until the reply to `id`, returning it and every event before it.
    async fn reply(&mut self, id: &str) -> (Value, Vec<Value>) {
        let mut events = Vec::new();
        loop {
            let value = self.next().await;
            if value["reply_to"] == id {
                return (value, events);
            }
            events.push(value);
        }
    }
    async fn until(&mut self, kind: &str) -> Vec<Value> {
        let mut seen = Vec::new();
        loop {
            let value = self.next().await;
            let done = value["type"] == kind;
            seen.push(value);
            if done {
                return seen;
            }
        }
    }
}

async fn serve(fixture: &Fixture, engine: Arc<FakeEngine>, verifier: Arc<dyn CallerVerifier>) {
    let listener = server::bind(&fixture.paths.socket).unwrap();
    let host = fixture.host(engine);
    tokio::spawn(server::serve(listener, host, verifier));
}

#[tokio::test]
async fn a_full_conversation_over_the_socket() {
    let fixture = Fixture::new("test-app");
    let engine = FakeEngine::new(vec![
        Script::Body(tool_reply(&[("toolu_1", "search", r#"{"q":"x"}"#)])),
        Script::Body(text_reply("the answer")),
    ]);
    serve(&fixture, engine.clone(), Arc::new(SameUser::default())).await;
    use std::os::unix::fs::PermissionsExt;
    let mode = std::fs::metadata(&fixture.paths.socket)
        .unwrap()
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(mode, 0o600);
    let mode = std::fs::metadata(&fixture.paths.dir)
        .unwrap()
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(mode, 0o700);

    let mut client = Client::connect(&fixture.paths.socket).await;
    // Nothing but hello before hello.
    client
        .send(json!({"id": "0", "type": "open", "model": "claude-sonnet-5-5"}))
        .await;
    let (reply, _) = client.reply("0").await;
    assert_eq!(reply["code"], "unauthorized");
    client.send(json!({"id": "a", "type": "hello", "token": ADMIN, "protocol": 1, "seal_key": key_b64(&KEY), "client": {"name": "test", "version": "1"}})).await;
    assert_eq!(client.reply("a").await.0["code"], "unauthorized");
    client.send(json!({"id": "1", "type": "hello", "token": fixture.token, "protocol": 1, "seal_key": key_b64(&KEY), "client": {"name": "test", "version": "1"}, "future_field": true})).await;
    let (hello, _) = client.reply("1").await;
    assert_eq!(hello["type"], "hello_ok");
    assert_eq!(hello["profile"], "test-app");
    assert_eq!(hello["models"], json!(["claude-sonnet-5-5"]));
    assert_eq!(hello["providers"], json!(["anthropic"]));
    client.send(json!({"id": "2", "type": "frobnicate"})).await;
    assert_eq!(client.reply("2").await.0["code"], "unknown_type");
    client.send_raw("not json").await;
    assert_eq!(client.next().await["code"], "bad_request");

    client.send(json!({"id": "3", "type": "open", "system": "sys", "tools": [{"name": "search", "description": "d", "input_schema": {"type": "object"}}], "model": "claude-sonnet-5-5", "thinking": {"type": "adaptive"}})).await;
    let (opened, _) = client.reply("3").await;
    assert_eq!(opened["type"], "opened");
    assert_eq!(opened["state"], "idle");
    assert_eq!(opened["pending_tool_calls"], json!([]));
    let conversation = opened["conversation_id"].as_str().unwrap().to_string();
    assert_eq!(uuid_version(&conversation), 7);

    client.send(json!({"id": "4", "type": "submit", "conversation_id": conversation, "request_id": "req-1", "content": [{"type": "text", "text": "find x"}]})).await;
    let (accepted, before) = client.reply("4").await;
    assert!(before.is_empty(), "no event comes before accepted");
    assert_eq!(accepted["type"], "accepted");
    assert_eq!(accepted["duplicate"], false);
    let events = client.until("tool_call").await;
    let kinds: Vec<_> = events
        .iter()
        .map(|e| e["type"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(kinds, ["turn_started", "assistant_message", "tool_call"]);
    assert!(events
        .iter()
        .all(|e| e.get("reply_to").is_none() && e["conversation_id"] == conversation.as_str()));
    let call = events.last().unwrap();
    assert_eq!(call["input"], json!({"q": "x"}));

    client.send(json!({"id": "5", "type": "submit", "conversation_id": conversation, "request_id": "req-2", "content": "other"})).await;
    assert_eq!(client.reply("5").await.0["code"], "busy");

    client.send(json!({"id": "6", "type": "tool_result", "conversation_id": conversation, "call_id": "toolu_1", "park_token": call["park_token"], "content": [{"type": "text", "text": "x is 4"}], "is_error": false})).await;
    let (ok, _) = client.reply("6").await;
    assert_eq!(
        ok,
        json!({"reply_to": "6", "type": "tool_result_ok", "duplicate": false})
    );
    let events = client.until("turn_finished").await;
    let text = events.iter().find(|e| e["type"] == "text_delta").unwrap();
    assert_eq!(text["text"], "the answer");
    assert_eq!(events.last().unwrap()["usage"]["output_tokens"], 8);

    client
        .send(json!({"id": "7", "type": "history", "conversation_id": conversation}))
        .await;
    let (history, _) = client.reply("7").await;
    assert_eq!(history["turns"][0]["user"][0]["text"], "find x");
    assert_eq!(
        history["turns"][0]["assistant"].as_array().unwrap().len(),
        2
    );

    // A line over 4 MiB is refused and the connection keeps working.
    let huge = format!(
        r#"{{"id":"8","type":"history","pad":"{}"}}"#,
        "x".repeat(server::MAX_LINE_BYTES)
    );
    client.send_raw(&huge).await;
    assert_eq!(client.next().await["code"], "bad_request");
    client
        .send(json!({"id": "9", "type": "delete", "conversation_id": conversation}))
        .await;
    assert_eq!(client.reply("9").await.0["type"], "deleted");
    client
        .send(json!({"id": "10", "type": "delete_all", "keep": []}))
        .await;
    let (deleted, _) = client.reply("10").await;
    assert_eq!(deleted["type"], "deleted");
    assert_eq!(
        deleted["count"], 0,
        "the deleted conversation is already gone"
    );
}

#[tokio::test]
async fn reconnecting_offers_parked_calls_again() {
    let fixture = Fixture::new("test-app");
    let engine = FakeEngine::new(vec![
        Script::Body(tool_reply(&[("toolu_1", "search", "{}")])),
        Script::Body(text_reply("done")),
    ]);
    serve(&fixture, engine.clone(), Arc::new(SameUser::default())).await;
    let hello = json!({"id": "h", "type": "hello", "token": fixture.token, "protocol": 1, "seal_key": key_b64(&KEY), "client": {"name": "t", "version": "1"}});
    let open = |id: Option<&str>| {
        let mut m = json!({"id": "o", "type": "open", "system": "s", "tools": [{"name": "search", "input_schema": {"type": "object"}}], "model": "claude-sonnet-5-5"});
        if let Some(id) = id {
            m["conversation_id"] = json!(id);
        }
        m
    };
    let conversation;
    {
        let mut client = Client::connect(&fixture.paths.socket).await;
        client.send(hello.clone()).await;
        client.reply("h").await;
        client.send(open(None)).await;
        conversation = client.reply("o").await.0["conversation_id"]
            .as_str()
            .unwrap()
            .to_string();
        client.send(json!({"id": "s", "type": "submit", "conversation_id": conversation, "request_id": "r", "content": "q"})).await;
        client.until("tool_call").await;
        // The app quits without answering.
    }
    let mut client = Client::connect(&fixture.paths.socket).await;
    client.send(hello).await;
    client.reply("h").await;
    client.send(open(Some(&conversation))).await;
    let (opened, _) = client.reply("o").await;
    assert_eq!(opened["state"], "parked");
    let pending = &opened["pending_tool_calls"][0];
    assert_eq!(pending["call_id"], "toolu_1");
    client.send(json!({"id": "t", "type": "tool_result", "conversation_id": conversation, "call_id": "toolu_1", "park_token": pending["park_token"], "content": "r"})).await;
    client.reply("t").await;
    client.until("turn_finished").await;
    assert_eq!(engine.calls(), 2);
}

struct Nobody;
impl CallerVerifier for Nobody {
    fn verify(&self, _stream: &UnixStream) -> Result<(), String> {
        Err("test refuses everyone".into())
    }
}

#[tokio::test]
async fn a_peer_the_verifier_refuses_is_disconnected() {
    let fixture = Fixture::new("test-app");
    serve(&fixture, FakeEngine::new(vec![]), Arc::new(Nobody)).await;
    let mut client = Client::connect(&fixture.paths.socket).await;
    assert_eq!(client.next().await["code"], "unauthorized");
    let next = tokio::time::timeout(Duration::from_secs(5), client.lines.next_line())
        .await
        .unwrap()
        .unwrap();
    assert!(next.is_none(), "the connection is closed");
}

#[tokio::test]
async fn another_uid_is_refused() {
    let fixture = Fixture::new("test-app");
    let other = SameUser {
        uid: SameUser::default().uid.wrapping_add(1),
    };
    serve(&fixture, FakeEngine::new(vec![]), Arc::new(other)).await;
    let mut client = Client::connect(&fixture.paths.socket).await;
    assert_eq!(client.next().await["code"], "unauthorized");
}

#[tokio::test]
async fn a_live_socket_is_not_taken_over_and_a_stale_one_is_replaced() {
    let fixture = Fixture::new("test-app");
    let listener = server::bind(&fixture.paths.socket).unwrap();
    assert!(server::bind(&fixture.paths.socket).is_err());
    drop(listener);
    // The file is left behind, as after a crash; nothing answers on it.
    assert!(fixture.paths.socket.exists());
    server::bind(&fixture.paths.socket).unwrap();
}

fn uuid_version(id: &str) -> u32 {
    id.chars().nth(14).unwrap().to_digit(16).unwrap()
}

#[tokio::test]
async fn the_amendment_fields_travel_over_the_socket() {
    let fixture = Fixture::new("test-app");
    let engine = FakeEngine::new(vec![Script::Body(tool_reply(&[(
        "toolu_1", "search", "{}",
    )]))]);
    serve(&fixture, engine.clone(), Arc::new(SameUser::default())).await;
    let mut client = Client::connect(&fixture.paths.socket).await;
    client.send(json!({"id": "h", "type": "hello", "token": fixture.token, "protocol": 1, "seal_key": key_b64(&KEY), "client": {"name": "t", "version": "1"}})).await;
    client.reply("h").await;
    // A7: a tool with a `type` is refused.
    client.send(json!({"id": "x", "type": "open", "tools": [{"type": "web_search_20250305", "name": "web_search", "input_schema": {"type": "object"}}], "model": "claude-sonnet-5-5"})).await;
    assert_eq!(client.reply("x").await.0["code"], "bad_request");
    // A13: open.provider is read; test-app allows Anthropic only.
    client.send(json!({"id": "p", "type": "open", "tools": [], "model": "claude-sonnet-5-5", "provider": "openrouter"})).await;
    assert_eq!(client.reply("p").await.0["code"], "bad_request");
    // A1: open.max_tool_rounds is stored.
    client.send(json!({"id": "o", "type": "open", "tools": [{"name": "search", "input_schema": {"type": "object"}}], "model": "claude-sonnet-5-5", "max_tool_rounds": 1})).await;
    let conversation = client.reply("o").await.0["conversation_id"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(
        query(&fixture.paths, "SELECT max_tool_rounds FROM conversations")[0][0],
        "1"
    );
    client.send(json!({"id": "s", "type": "submit", "conversation_id": conversation, "request_id": "r", "content": "q"})).await;
    client.until("tool_call").await;
    // A4: cancel {keep_partial:true}.
    client.send(json!({"id": "c", "type": "cancel", "conversation_id": conversation, "keep_partial": true})).await;
    let (cancelled, _) = client.reply("c").await;
    assert_eq!(cancelled["type"], "cancelled");
    assert_eq!(cancelled["state"], "idle");
    assert_eq!(cancelled["turn_state"], "cancelled_partial");
    client
        .send(json!({"id": "y", "type": "history", "conversation_id": conversation}))
        .await;
    assert_eq!(
        client.reply("y").await.0["turns"][0]["state"],
        "cancelled_partial"
    );
}
