//! Shared test helpers: a scripted fake engine, a host on a temporary data folder, and event reads.
#![allow(dead_code)]

use base64::Engine as _;
use luuna_agent::engine::{AgentEngine, BoxFuture, ModelRequest, ModelResponse};
use luuna_agent::host::{Host, OpenRequest, Session, Sink};
use luuna_agent::paths::AgentPaths;
use luuna_agent::AgentError;
use serde_json::value::RawValue;
use serde_json::Value;
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::mpsc::UnboundedReceiver;

/// What the fake engine does for one call.
pub enum Script {
    /// Answer with this exact response body.
    Body(String),
    /// Simulate a crash in the middle of the HTTP request: the driver task dies here.
    Crash,
    /// Never answer.
    Hang,
    /// Fail with this error.
    Fail(AgentError),
    /// Wait until the gate is opened, then answer with this body.
    Gate(Arc<tokio::sync::Notify>, String),
}

/// A recorded request: its Messages API body and whether tools were disabled.
#[derive(Clone, Debug)]
pub struct Seen {
    pub body: String,
    pub tools_disabled: bool,
}

#[derive(Default)]
pub struct FakeEngine {
    pub script: Mutex<VecDeque<Script>>,
    pub seen: Mutex<Vec<Seen>>,
}

impl FakeEngine {
    pub fn new(script: Vec<Script>) -> Arc<FakeEngine> {
        Arc::new(FakeEngine {
            script: Mutex::new(script.into()),
            seen: Mutex::new(Vec::new()),
        })
    }
    pub fn calls(&self) -> usize {
        self.seen.lock().unwrap().len()
    }
    pub fn push(&self, script: Script) {
        self.script.lock().unwrap().push_back(script);
    }
}

impl AgentEngine for FakeEngine {
    fn provider(&self) -> &'static str {
        "anthropic"
    }
    fn send<'a>(
        &'a self,
        request: &'a ModelRequest,
    ) -> BoxFuture<'a, Result<ModelResponse, AgentError>> {
        Box::pin(async move {
            self.seen.lock().unwrap().push(Seen {
                body: String::from_utf8(request.anthropic_body().unwrap()).unwrap(),
                tools_disabled: request.tools_disabled,
            });
            let next = self.script.lock().unwrap().pop_front();
            match next {
                Some(Script::Body(body)) => Ok(ModelResponse {
                    raw: RawValue::from_string(body).unwrap(),
                }),
                Some(Script::Crash) => panic!("simulated crash during the model request"),
                Some(Script::Hang) | None => std::future::pending().await,
                Some(Script::Fail(error)) => Err(error),
                Some(Script::Gate(gate, body)) => {
                    gate.notified().await;
                    Ok(ModelResponse {
                        raw: RawValue::from_string(body).unwrap(),
                    })
                }
            }
        })
    }
}

/// An assistant message that ends the turn with `text`.
pub fn text_reply(text: &str) -> String {
    format!(
        r#"{{"id":"msg_t","type":"message","role":"assistant","model":"claude-sonnet-5-5","content":[{{"type":"text","text":{}}}],"stop_reason":"end_turn","usage":{{"input_tokens":10,"output_tokens":5}}}}"#,
        serde_json::to_string(text).unwrap()
    )
}

/// An assistant message that calls tools: (id, name, input JSON).
pub fn tool_reply(calls: &[(&str, &str, &str)]) -> String {
    let blocks: Vec<String> = calls
        .iter()
        .map(|(id, name, input)| {
            format!(r#"{{"type":"tool_use","id":"{id}","name":"{name}","input":{input}}}"#)
        })
        .collect();
    format!(
        r#"{{"id":"msg_u","type":"message","role":"assistant","model":"claude-sonnet-5-5","content":[{}],"stop_reason":"tool_use","usage":{{"input_tokens":7,"output_tokens":3}}}}"#,
        blocks.join(",")
    )
}

/// An assistant message with `text` that stopped for `stop_reason`.
pub fn stopped_reply(text: &str, stop_reason: &str) -> String {
    text_reply(text).replace(
        r#""stop_reason":"end_turn""#,
        &format!(r#""stop_reason":"{stop_reason}""#),
    )
}

pub const KEY: [u8; 32] = [42u8; 32];
pub const OTHER_KEY: [u8; 32] = [43u8; 32];

pub fn key_b64(key: &[u8; 32]) -> String {
    base64::engine::general_purpose::STANDARD.encode(key)
}

/// A data folder with a prepared agent folder, an optional extra profile, and a token for
/// `profile`.
pub struct Fixture {
    pub dir: tempfile::TempDir,
    pub paths: AgentPaths,
    pub token: String,
}

pub const TEST_PROFILE: &str = r#"profile = "test-app"
providers = ["anthropic"]
models = ["claude-sonnet-5-5"]
max_tool_rounds = 2
max_output_tokens = 1000
[[tools]]
name = "*"
kind = "read"
[[tools.overrides]]
names = ["write_note"]
kind = "write"
"#;

impl Fixture {
    pub fn new(profile: &str) -> Fixture {
        let dir = tempfile::tempdir().unwrap();
        let paths = AgentPaths::new(dir.path());
        paths.prepare().unwrap();
        std::fs::write(paths.profiles.join("test-app.toml"), TEST_PROFILE).unwrap();
        let token = luuna_agent::tokens::mint(&paths.tokens, profile).unwrap();
        Fixture { dir, paths, token }
    }

    pub fn host(&self, engine: Arc<FakeEngine>) -> Host {
        Host::new(self.paths.clone(), engine, Some(ADMIN.into())).unwrap()
    }

    /// Every byte of the journal on disk: the database, its WAL and shared memory files.
    pub fn journal_bytes(&self) -> Vec<u8> {
        let mut out = Vec::new();
        for suffix in ["", "-wal", "-shm"] {
            let path = format!("{}{suffix}", self.paths.journal.display());
            if let Ok(bytes) = std::fs::read(path) {
                out.extend(bytes);
            }
        }
        out
    }
}

pub const ADMIN: &str = "admin-token-admin-token-admin-token-0001";

pub fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.windows(needle.len()).any(|w| w == needle)
}

pub fn hello(host: &Host, token: &str, key: &[u8; 32]) -> (Session, UnboundedReceiver<String>) {
    let (sink, events): (Sink, _) = tokio::sync::mpsc::unbounded_channel();
    let (session, _) = host.hello(token, 1, &key_b64(key), sink).unwrap();
    (session, events)
}

pub fn tool(name: &str) -> Box<RawValue> {
    RawValue::from_string(format!(
        r#"{{"name":"{name}","description":"d","input_schema":{{"type":"object"}}}}"#
    ))
    .unwrap()
}

pub fn open_request(id: Option<&str>, tools: &[&str]) -> OpenRequest {
    OpenRequest {
        conversation_id: id.map(String::from),
        system: "You help. SYSTEMCANARY".into(),
        tools: tools.iter().map(|t| tool(t)).collect(),
        model: "claude-sonnet-5-5".into(),
        max_output_tokens: None,
        effort: None,
        thinking: None,
        max_tool_rounds: None,
        provider: None,
    }
}

pub fn open(host: &Host, session: &mut Session, id: Option<&str>, tools: &[&str]) -> Value {
    let (reply, start) = host.open(session, open_request(id, tools)).unwrap();
    if let Some(start) = start {
        host.start(start);
    }
    serde_json::from_str(&reply).unwrap()
}

pub fn content(text: &str) -> Box<RawValue> {
    RawValue::from_string(serde_json::to_string(text).unwrap()).unwrap()
}

pub fn submit(
    host: &Host,
    session: &Session,
    conversation: &str,
    request_id: &str,
    text: &str,
) -> Value {
    let (reply, start) = host
        .submit(session, conversation, request_id, &content(text))
        .unwrap();
    if let Some(start) = start {
        host.start(start);
    }
    serde_json::from_str(&reply).unwrap()
}

pub fn tool_result(
    host: &Host,
    session: &Session,
    conversation: &str,
    call: &str,
    park_token: &str,
    text: &str,
) -> Result<Value, AgentError> {
    let (reply, start) = host.tool_result(
        session,
        conversation,
        call,
        park_token,
        &content(text),
        false,
    )?;
    if let Some(start) = start {
        host.start(start);
    }
    Ok(serde_json::from_str(&reply).unwrap())
}

/// Reads events until one of `kind` arrives (5 s limit); returns every event read.
pub async fn until(events: &mut UnboundedReceiver<String>, kind: &str) -> Vec<Value> {
    let mut seen = Vec::new();
    loop {
        let line = tokio::time::timeout(Duration::from_secs(5), events.recv())
            .await
            .unwrap_or_else(|_| panic!("no {kind} event; saw {seen:?}"))
            .expect("the sink closed");
        let value: Value = serde_json::from_str(&line).unwrap();
        let done = value["type"] == kind;
        seen.push(value);
        if done {
            return seen;
        }
    }
}

/// Waits until `check` holds (5 s limit).
pub async fn eventually(mut check: impl FnMut() -> bool) {
    for _ in 0..500 {
        if check() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("the condition never held");
}

/// A direct read of the journal (a second SQLite connection, as an inspector would use).
pub fn query(paths: &AgentPaths, sql: &str) -> Vec<Vec<String>> {
    let conn = rusqlite_open(paths);
    let mut statement = conn.prepare(sql).unwrap();
    let columns = statement.column_count();
    statement
        .query_map([], |row| {
            Ok((0..columns)
                .map(|i| {
                    row.get::<_, rusqlite::types::Value>(i)
                        .map(|v| match v {
                            rusqlite::types::Value::Null => "NULL".into(),
                            rusqlite::types::Value::Integer(i) => i.to_string(),
                            rusqlite::types::Value::Text(t) => t,
                            other => format!("{other:?}"),
                        })
                        .unwrap()
                })
                .collect())
        })
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
}

fn rusqlite_open(paths: &AgentPaths) -> rusqlite::Connection {
    rusqlite::Connection::open(&paths.journal).unwrap()
}
