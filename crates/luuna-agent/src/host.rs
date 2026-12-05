//! The durable turn loop.
//!
//! A [`Host`] owns the journal and the engine. A connection authenticates with [`Host::hello`] and
//! gets a [`Session`]: its profile (chosen by the app token, never by a request field), its seal
//! key (memory only) and its event sink. Every protocol message maps to one method here; the
//! socket server ([`crate::server`]) only frames lines.
//!
//! Durability (protocol "Durability rules"):
//! 1. `submit` commits the turn and the sealed user entry before `accepted` is answered; a repeated
//!    `request_id` is a duplicate and starts nothing.
//! 2. A model call is a step: `claimed` is committed before the request, and the whole assistant
//!    message is committed (`done`) before any event about it. After a crash a `claimed` step is
//!    retried, at most twice, then the turn fails with `model_retry_exhausted`.
//! 3. A client tool call is committed `parked` (with the SHA-256 of a random park token) before
//!    `tool_call` is sent. Its result is committed before the run continues; a repeated result is a
//!    duplicate. The host never runs a tool: after a restart, parked calls are offered again in
//!    `opened.pending_tool_calls` with a fresh park token.
//! 4. After `max_tool_rounds` tool rounds the last request tells the model to answer from what it
//!    has, and offers no tool choice.
//! 5. Content is replayed to the provider exactly as stored.
//! 6. Logs carry ids, counts, stop reasons and durations only.

use crate::engine::{parse_message, AgentEngine, ModelRequest, RequestMessage};
use crate::journal::{Claim, Journal, ToolDecision, ToolResultCommit};
use crate::paths::AgentPaths;
use crate::profile::Profile;
use crate::seal::SealKey;
use crate::{AgentError, Code};
use serde::Serialize;
use serde_json::value::RawValue;
use serde_json::Value;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use tokio::sync::mpsc::UnboundedSender;
use tokio::task::JoinHandle;

/// Where a connection's lines go: complete JSON objects without the trailing newline.
pub type Sink = UnboundedSender<String>;

/// Appended (as a text block) after the results of the last allowed tool round, as Daily
/// Workspace's own loop does.
pub const LAST_ROUND_NOTE: &str = "That was the last tool round allowed for this question. Answer now from what you have, and say what you couldn't check.";

/// The effort values a request may carry.
pub const EFFORTS: &[&str] = &["low", "medium", "high", "xhigh", "max"];

/// The parameters a conversation runs with on one connection, validated against its profile.
#[derive(Debug)]
pub struct Params {
    pub system: String,
    pub tools: Vec<Box<RawValue>>,
    pub names: HashSet<String>,
    pub model: String,
    pub max_tokens: u64,
    pub effort: Option<String>,
    pub thinking: Option<Value>,
    pub max_tool_rounds: u32,
}

/// An `open` request.
#[derive(Debug, Default)]
pub struct OpenRequest {
    pub conversation_id: Option<String>,
    pub system: String,
    pub tools: Vec<Box<RawValue>>,
    pub model: String,
    pub max_output_tokens: Option<u64>,
    pub effort: Option<String>,
    pub thinking: Option<Value>,
}

/// An authenticated connection.
pub struct Session {
    id: u64,
    pub profile: Profile,
    key: Arc<SealKey>,
    sink: Sink,
    opened: HashMap<String, Arc<Params>>,
}

impl Session {
    pub fn id(&self) -> u64 {
        self.id
    }
}

/// A driver to start once the reply that announced it has been queued, so events follow it.
#[derive(Debug)]
pub struct Start {
    conversation_id: String,
    turn_id: String,
    params: Arc<Params>,
    key: Arc<SealKey>,
}

#[derive(Default)]
struct Live {
    driver: Option<JoinHandle<()>>,
    sink: Option<(u64, Sink)>,
}

struct Inner {
    paths: AgentPaths,
    journal: Mutex<Journal>,
    engine: Arc<dyn AgentEngine>,
    admin_token: Option<String>,
    live: Mutex<HashMap<String, Live>>,
    sessions: AtomicU64,
}

/// The agent host. Cheap to clone.
#[derive(Clone)]
pub struct Host {
    inner: Arc<Inner>,
}

fn json_string(text: &str) -> String {
    serde_json::to_string(text).unwrap_or_else(|_| "\"\"".into())
}

/// `value` serialized with object keys sorted, so a fingerprint does not depend on key order.
pub fn canonical(value: &Value) -> String {
    match value {
        Value::Object(map) => {
            let sorted: BTreeMap<_, _> = map.iter().collect();
            let fields: Vec<String> = sorted
                .into_iter()
                .map(|(k, v)| format!("{}:{}", json_string(k), canonical(v)))
                .collect();
            format!("{{{}}}", fields.join(","))
        }
        Value::Array(items) => {
            format!(
                "[{}]",
                items.iter().map(canonical).collect::<Vec<_>>().join(",")
            )
        }
        other => other.to_string(),
    }
}

/// The context fingerprint: SHA-256 of the canonical `{model, system, tools}`.
pub fn fingerprint(system: &str, tools: &[Value], model: &str) -> String {
    let value = serde_json::json!({"model": model, "system": system, "tools": tools});
    crate::sha256_hex(canonical(&value).as_bytes())
}

fn raw(text: String) -> Result<Box<RawValue>, AgentError> {
    RawValue::from_string(text).map_err(|_| AgentError::internal("a stored row is not JSON"))
}

/// A `tool_result` block with `content` written unchanged.
pub fn tool_result_block(call_id: &str, content: &RawValue, is_error: bool) -> Vec<u8> {
    format!(
        r#"{{"type":"tool_result","tool_use_id":{},"content":{},"is_error":{is_error}}}"#,
        json_string(call_id),
        content.get()
    )
    .into_bytes()
}

fn error_result(call_id: &str, text: &str) -> Vec<u8> {
    let content = RawValue::from_string(json_string(text)).expect("a JSON string is JSON");
    tool_result_block(call_id, &content, true)
}

/// The provider messages for a conversation's entries, content replayed exactly as stored.
/// Consecutive user-side entries (user text, tool results, the round-limit note) form one user
/// message, tool results first as they were appended.
pub fn build_messages(
    conversation_id: &str,
    entries: &[crate::journal::Entry],
    key: &SealKey,
) -> Result<Vec<RequestMessage>, AgentError> {
    let mut messages = Vec::new();
    let mut group: Vec<(String, String)> = Vec::new();
    fn flush(
        group: &mut Vec<(String, String)>,
        messages: &mut Vec<RequestMessage>,
    ) -> Result<(), AgentError> {
        if group.is_empty() {
            return Ok(());
        }
        let content = if group.len() == 1 && group[0].0 == "user" {
            group[0].1.clone()
        } else {
            let mut blocks: Vec<String> = Vec::new();
            for (kind, text) in group.iter() {
                if kind == "user" && text.starts_with('"') {
                    blocks.push(format!(r#"{{"type":"text","text":{text}}}"#));
                } else if kind == "user" {
                    let items: Vec<Box<RawValue>> = serde_json::from_str(text)
                        .map_err(|_| AgentError::internal("stored user content is not a list"))?;
                    blocks.extend(items.into_iter().map(|b| b.get().to_string()));
                } else {
                    blocks.push(text.clone());
                }
            }
            format!("[{}]", blocks.join(","))
        };
        messages.push(RequestMessage {
            role: "user",
            content: raw(content)?,
        });
        group.clear();
        Ok(())
    }
    for entry in entries {
        if entry.kind == "config" {
            continue;
        }
        let plain = key.open(conversation_id, &entry.kind, entry.seq, &entry.sealed)?;
        let text = String::from_utf8(plain)
            .map_err(|_| AgentError::internal("a stored row is not UTF-8"))?;
        if entry.kind == "assistant" {
            flush(&mut group, &mut messages)?;
            let message = raw(text)?;
            let parsed = parse_message(&message)?;
            if parsed.content.get().trim() == "[]" {
                continue;
            }
            messages.push(RequestMessage {
                role: "assistant",
                content: parsed.content,
            });
        } else {
            group.push((entry.kind.clone(), text));
        }
    }
    flush(&mut group, &mut messages)?;
    Ok(messages)
}

#[derive(Serialize)]
struct PendingCall<'a> {
    turn_id: &'a str,
    call_id: &'a str,
    name: &'a str,
    input: &'a Value,
    park_token: &'a str,
}

#[derive(Serialize)]
struct Opened<'a> {
    #[serde(rename = "type")]
    kind: &'static str,
    conversation_id: &'a str,
    state: &'a str,
    pending_tool_calls: Vec<PendingCall<'a>>,
}

#[derive(Serialize)]
struct HistoryTurn {
    turn_id: String,
    request_id: String,
    user: Option<Box<RawValue>>,
    assistant: Vec<Box<RawValue>>,
    state: String,
}

#[derive(Serialize)]
struct AssistantEvent<'a> {
    #[serde(rename = "type")]
    kind: &'static str,
    conversation_id: &'a str,
    turn_id: &'a str,
    round: i64,
    message: &'a RawValue,
    usage: &'a Value,
    stop_reason: &'a str,
}

fn to_line<T: Serialize>(value: &T) -> String {
    serde_json::to_string(value).unwrap_or_else(|_| {
        r#"{"type":"error","code":"internal","message":"cannot encode a reply"}"#.into()
    })
}

impl Host {
    /// Opens the journal under `paths` (preparing the folder and built-in profiles).
    /// `admin_token` is the runtime's `LUUNA_API_TOKEN`, which is refused on the socket.
    pub fn new(
        paths: AgentPaths,
        engine: Arc<dyn AgentEngine>,
        admin_token: Option<String>,
    ) -> Result<Host, AgentError> {
        paths.prepare().map_err(|error| {
            AgentError::internal(format!("cannot prepare {}: {error}", paths.dir.display()))
        })?;
        let journal = Journal::open(&paths.journal)?;
        Ok(Host {
            inner: Arc::new(Inner {
                paths,
                journal: Mutex::new(journal),
                engine,
                admin_token: admin_token.filter(|t| !t.is_empty()),
                live: Mutex::new(HashMap::new()),
                sessions: AtomicU64::new(1),
            }),
        })
    }

    pub fn paths(&self) -> &AgentPaths {
        &self.inner.paths
    }

    fn journal(&self) -> std::sync::MutexGuard<'_, Journal> {
        self.inner.journal.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Running and parked turns in the journal (for the startup log line).
    pub fn active_counts(&self) -> Result<(i64, i64), AgentError> {
        self.journal().active_counts()
    }

    /// `hello`: the token chooses the profile. Answers `hello_ok`.
    pub fn hello(
        &self,
        token: &str,
        protocol: u64,
        seal_key: &str,
        sink: Sink,
    ) -> Result<(Session, String), AgentError> {
        if protocol != crate::PROTOCOL_VERSION {
            return Err(AgentError::new(
                Code::ProtocolUnsupported,
                format!("this runtime speaks protocol {}", crate::PROTOCOL_VERSION),
            ));
        }
        if self.inner.admin_token.as_deref().is_some_and(|admin| {
            crate::tokens::constant_time_eq(admin.as_bytes(), token.as_bytes())
        }) {
            return Err(AgentError::new(
                Code::Unauthorized,
                "the runtime's service token is not an app token; mint one with lu agent token <profile>",
            ));
        }
        let profile = crate::tokens::verify(&self.inner.paths.tokens, token)?
            .ok_or_else(|| AgentError::new(Code::Unauthorized, "unknown app token"))?;
        let profile = Profile::load(&self.inner.paths.profiles, &profile).map_err(|e| {
            if e.code == Code::NotFound {
                AgentError::new(Code::ProfileInvalid, e.message)
            } else {
                e
            }
        })?;
        let key = SealKey::from_base64(seal_key)?;
        let reply = serde_json::json!({
            "type": "hello_ok",
            "profile": profile.name,
            "protocol": crate::PROTOCOL_VERSION,
            "limits": {"max_tool_rounds": profile.max_tool_rounds, "max_output_tokens": profile.max_output_tokens},
            "models": profile.models,
        });
        let session = Session {
            id: self.inner.sessions.fetch_add(1, Ordering::Relaxed),
            profile,
            key: Arc::new(key),
            sink,
            opened: HashMap::new(),
        };
        Ok((session, reply.to_string()))
    }

    /// Validates an `open` against the session's profile.
    fn params(
        &self,
        session: &Session,
        request: &OpenRequest,
    ) -> Result<(Arc<Params>, Vec<Value>), AgentError> {
        let profile = &session.profile;
        profile.check_model(&request.model)?;
        let max_tokens = profile.clamp_output_tokens(request.max_output_tokens)?;
        if let Some(effort) = &request.effort {
            if !EFFORTS.contains(&effort.as_str()) {
                return Err(AgentError::bad_request(
                    "effort must be low, medium, high, xhigh or max",
                ));
            }
        }
        if let Some(thinking) = &request.thinking {
            if thinking != &serde_json::json!({"type": "adaptive"}) {
                return Err(AgentError::bad_request(
                    r#"thinking must be {"type":"adaptive"} or omitted"#,
                ));
            }
        }
        let mut names = HashSet::new();
        let mut refused = Vec::new();
        let mut values = Vec::new();
        for tool in &request.tools {
            let value: Value = serde_json::from_str(tool.get())
                .map_err(|_| AgentError::bad_request("a tool is not JSON"))?;
            let name = value
                .get("name")
                .and_then(Value::as_str)
                .ok_or_else(|| AgentError::bad_request("every tool needs a string name"))?
                .to_string();
            if !value.get("input_schema").is_some_and(Value::is_object) {
                return Err(AgentError::bad_request(format!(
                    "tool {name} needs an input_schema object"
                )));
            }
            if value.get("description").is_some_and(|d| !d.is_string()) {
                return Err(AgentError::bad_request(format!(
                    "tool {name}: description must be a string"
                )));
            }
            if profile.classify(&name).is_none() {
                refused.push(name.clone());
            }
            if !names.insert(name.clone()) {
                return Err(AgentError::bad_request(format!(
                    "tool {name} is offered twice"
                )));
            }
            values.push(value);
        }
        if !refused.is_empty() {
            return Err(AgentError::new(
                Code::ToolNotAllowed,
                format!(
                    "profile {} does not allow: {}",
                    profile.name,
                    refused.join(", ")
                ),
            ));
        }
        let params = Params {
            system: request.system.clone(),
            tools: request.tools.iter().map(|t| t.to_owned()).collect(),
            names,
            model: request.model.clone(),
            max_tokens,
            effort: request.effort.clone(),
            thinking: request.thinking.clone(),
            max_tool_rounds: profile.max_tool_rounds,
        };
        Ok((Arc::new(params), values))
    }

    fn bind(&self, session: &Session, conversation_id: &str) {
        let mut live = self.inner.live.lock().unwrap_or_else(|e| e.into_inner());
        live.entry(conversation_id.to_string()).or_default().sink =
            Some((session.id, session.sink.clone()));
    }

    fn driver_alive(&self, conversation_id: &str) -> bool {
        let live = self.inner.live.lock().unwrap_or_else(|e| e.into_inner());
        live.get(conversation_id)
            .and_then(|l| l.driver.as_ref())
            .is_some_and(|d| !d.is_finished())
    }

    /// `open`: creates a conversation, or re-binds an existing one after checking its profile, seal
    /// key and context fingerprint. A turn a crash left running continues (the returned
    /// [`Start`]); parked calls are offered again with fresh park tokens.
    pub fn open(
        &self,
        session: &mut Session,
        request: OpenRequest,
    ) -> Result<(String, Option<Start>), AgentError> {
        let (params, tool_values) = self.params(session, &request)?;
        let print = fingerprint(&request.system, &tool_values, &request.model);
        let Some(id) = request.conversation_id.clone() else {
            let config = canonical(&serde_json::json!({
                "system": request.system,
                "tools": tool_values,
                "model": request.model,
                "max_output_tokens": params.max_tokens,
                "effort": request.effort,
                "thinking": request.thinking,
            }));
            let id = self.journal().create_conversation(
                &session.profile.name,
                &session.key,
                &print,
                &request.model,
                config.as_bytes(),
            )?;
            session.opened.insert(id.clone(), params);
            self.bind(session, &id);
            let reply = Opened {
                kind: "opened",
                conversation_id: &id,
                state: "idle",
                pending_tool_calls: vec![],
            };
            return Ok((to_line(&reply), None));
        };
        let conversation = self
            .journal()
            .conversation(&id)?
            .filter(|c| c.profile == session.profile.name)
            .ok_or_else(|| AgentError::not_found("no such conversation"))?;
        if conversation.seal_key_hash != session.key.hash() {
            return Err(AgentError::new(
                Code::SealKeyMismatch,
                "this conversation is sealed under another key",
            ));
        }
        if conversation.fingerprint != print {
            return Err(AgentError::new(
                Code::ContextChanged,
                "the system prompt, tools or model differ from this conversation's; start a new conversation",
            ));
        }
        session.opened.insert(id.clone(), params.clone());
        self.bind(session, &id);
        let active = self.journal().active_turn(&id)?;
        let Some(turn) = active else {
            let reply = Opened {
                kind: "opened",
                conversation_id: &id,
                state: "idle",
                pending_tool_calls: vec![],
            };
            return Ok((to_line(&reply), None));
        };
        if turn.state == "running" {
            let start = (!self.driver_alive(&id)).then(|| Start {
                conversation_id: id.clone(),
                turn_id: turn.id.clone(),
                params,
                key: session.key.clone(),
            });
            let reply = Opened {
                kind: "opened",
                conversation_id: &id,
                state: "running",
                pending_tool_calls: vec![],
            };
            return Ok((to_line(&reply), start));
        }
        // Parked: offer every unanswered call again with a fresh park token.
        let pending = self.reoffer(session, &id, &turn.id)?;
        let calls = pending
            .iter()
            .map(|(call, name, input, token)| PendingCall {
                turn_id: &turn.id,
                call_id: call,
                name,
                input,
                park_token: token,
            })
            .collect();
        let reply = Opened {
            kind: "opened",
            conversation_id: &id,
            state: "parked",
            pending_tool_calls: calls,
        };
        Ok((to_line(&reply), None))
    }

    #[allow(clippy::type_complexity)]
    fn reoffer(
        &self,
        session: &Session,
        conversation_id: &str,
        turn_id: &str,
    ) -> Result<Vec<(String, String, Value, String)>, AgentError> {
        let mut journal = self.journal();
        let parked: Vec<_> = journal
            .steps(turn_id)?
            .into_iter()
            .filter(|s| s.kind == "tool" && s.state == "parked")
            .collect();
        let mut inputs: HashMap<String, Value> = HashMap::new();
        for entry in journal.entries(conversation_id)? {
            if entry.kind == "assistant" && entry.turn_id.as_deref() == Some(turn_id) {
                let plain =
                    session
                        .key
                        .open(conversation_id, &entry.kind, entry.seq, &entry.sealed)?;
                let message =
                    raw(String::from_utf8(plain).map_err(|_| AgentError::internal("not UTF-8"))?)?;
                for tool in parse_message(&message)?.tool_uses {
                    inputs.insert(tool.id, tool.input);
                }
            }
        }
        let mut out = Vec::new();
        for step in parked {
            let call = step.call_id.clone().unwrap_or_default();
            let token = crate::hex(&crate::random_bytes::<32>()?);
            journal.repark(&step.id, &crate::sha256_hex(token.as_bytes()))?;
            let input = inputs.get(&call).cloned().unwrap_or(Value::Null);
            out.push((call, step.name.clone().unwrap_or_default(), input, token));
        }
        Ok(out)
    }

    fn opened(&self, session: &Session, conversation_id: &str) -> Result<Arc<Params>, AgentError> {
        session
            .opened
            .get(conversation_id)
            .cloned()
            .ok_or_else(|| AgentError::not_found("open the conversation on this connection first"))
    }

    /// `submit`: commits the turn and the user entry, then answers `accepted`.
    pub fn submit(
        &self,
        session: &Session,
        conversation_id: &str,
        request_id: &str,
        content: &RawValue,
    ) -> Result<(String, Option<Start>), AgentError> {
        let params = self.opened(session, conversation_id)?;
        if request_id.trim().is_empty() || request_id.len() > 200 {
            return Err(AgentError::bad_request(
                "request_id must be 1 to 200 characters",
            ));
        }
        let value: Value = serde_json::from_str(content.get())
            .map_err(|_| AgentError::bad_request("content is not JSON"))?;
        let usable = match &value {
            Value::String(text) => !text.is_empty(),
            Value::Array(blocks) => !blocks.is_empty() && blocks.iter().all(Value::is_object),
            _ => false,
        };
        if !usable {
            return Err(AgentError::bad_request(
                "content must be a non-empty string or a non-empty list of content blocks",
            ));
        }
        let (turn, duplicate) = self.journal().begin_turn(
            conversation_id,
            request_id,
            &session.key,
            content.get().as_bytes(),
        )?;
        let reply =
            serde_json::json!({"type": "accepted", "turn_id": turn.id, "duplicate": duplicate});
        let start = (!duplicate).then(|| Start {
            conversation_id: conversation_id.to_string(),
            turn_id: turn.id.clone(),
            params,
            key: session.key.clone(),
        });
        Ok((reply.to_string(), start))
    }

    /// `tool_result`: commits a client's result for a parked call. When it answers the round's
    /// last parked call, the run continues.
    pub fn tool_result(
        &self,
        session: &Session,
        conversation_id: &str,
        call_id: &str,
        park_token: &str,
        content: &RawValue,
        is_error: bool,
    ) -> Result<(String, Option<Start>), AgentError> {
        let params = self.opened(session, conversation_id)?;
        let value: Value = serde_json::from_str(content.get())
            .map_err(|_| AgentError::bad_request("content is not JSON"))?;
        if !(value.is_string()
            || value
                .as_array()
                .is_some_and(|b| b.iter().all(Value::is_object)))
        {
            return Err(AgentError::bad_request(
                "content must be a string or a list of content blocks",
            ));
        }
        let mut journal = self.journal();
        let step = journal
            .tool_step(conversation_id, call_id)?
            .ok_or_else(|| AgentError::not_found("no tool call with that call_id"))?;
        if step.state != "parked" {
            return Ok((r#"{"type":"tool_result_ok","duplicate":true}"#.into(), None));
        }
        let expected = step.park_token_hash.clone().unwrap_or_default();
        if !crate::tokens::constant_time_eq(
            crate::sha256_hex(park_token.as_bytes()).as_bytes(),
            expected.as_bytes(),
        ) {
            return Err(AgentError::bad_request(
                "park_token does not match this call; use the newest one offered",
            ));
        }
        let block = tool_result_block(call_id, content, is_error);
        let committed =
            journal.commit_tool_result(conversation_id, call_id, &session.key, &block, is_error)?;
        drop(journal);
        match committed {
            ToolResultCommit::Duplicate => {
                Ok((r#"{"type":"tool_result_ok","duplicate":true}"#.into(), None))
            }
            ToolResultCommit::Committed {
                turn_id,
                round_complete,
            } => {
                let start = round_complete.then(|| Start {
                    conversation_id: conversation_id.to_string(),
                    turn_id,
                    params,
                    key: session.key.clone(),
                });
                Ok((
                    r#"{"type":"tool_result_ok","duplicate":false}"#.into(),
                    start,
                ))
            }
        }
    }

    async fn stop_driver(&self, conversation_id: &str) {
        let handle = {
            let mut live = self.inner.live.lock().unwrap_or_else(|e| e.into_inner());
            live.get_mut(conversation_id).and_then(|l| l.driver.take())
        };
        if let Some(handle) = handle {
            handle.abort();
            let _ = handle.await;
        }
    }

    /// `cancel`: stops the running turn. Parked calls are answered with an error result (never
    /// sent to the client) so the transcript stays valid; an in-flight model call is abandoned and
    /// its step recorded `unknown`.
    pub async fn cancel(
        &self,
        session: &Session,
        conversation_id: &str,
    ) -> Result<String, AgentError> {
        self.opened(session, conversation_id)?;
        self.stop_driver(conversation_id).await;
        let mut journal = self.journal();
        if let Some(turn) = journal.active_turn(conversation_id)? {
            journal.close_parked(
                conversation_id,
                &turn.id,
                &session.key,
                |call| error_result(call, "Cancelled by the user before this tool ran."),
                "cancelled",
            )?;
            eprintln!("luuna-agent: turn {} cancelled", turn.id);
        }
        Ok(r#"{"type":"cancelled","state":"idle"}"#.into())
    }

    /// `history`: every turn with its user content and its assistant messages, byte for byte.
    pub fn history(&self, session: &Session, conversation_id: &str) -> Result<String, AgentError> {
        self.opened(session, conversation_id)?;
        let journal = self.journal();
        let turns = journal.turns(conversation_id)?;
        let entries = journal.entries(conversation_id)?;
        drop(journal);
        let mut out = Vec::new();
        for turn in turns {
            let mut user = None;
            let mut assistant = Vec::new();
            for entry in entries
                .iter()
                .filter(|e| e.turn_id.as_deref() == Some(&turn.id))
            {
                if entry.kind != "user" && entry.kind != "assistant" {
                    continue;
                }
                let plain =
                    session
                        .key
                        .open(conversation_id, &entry.kind, entry.seq, &entry.sealed)?;
                let value =
                    raw(String::from_utf8(plain).map_err(|_| AgentError::internal("not UTF-8"))?)?;
                if entry.kind == "user" {
                    user = Some(value);
                } else {
                    assistant.push(value);
                }
            }
            out.push(HistoryTurn {
                turn_id: turn.id,
                request_id: turn.request_id,
                user,
                assistant,
                state: turn.state,
            });
        }
        #[derive(Serialize)]
        struct History {
            #[serde(rename = "type")]
            kind: &'static str,
            turns: Vec<HistoryTurn>,
        }
        Ok(to_line(&History {
            kind: "history",
            turns: out,
        }))
    }

    /// `delete`: stops any run and removes every row of the conversation; the journal keeps only a
    /// content-free tombstone. Needs no seal key, so a client that lost its key can still delete.
    pub async fn delete(
        &self,
        session: &mut Session,
        conversation_id: &str,
    ) -> Result<String, AgentError> {
        let owned = self
            .journal()
            .conversation(conversation_id)?
            .is_some_and(|c| c.profile == session.profile.name);
        if !owned {
            return Err(AgentError::not_found("no such conversation"));
        }
        self.stop_driver(conversation_id).await;
        self.journal()
            .delete(conversation_id, &session.profile.name)?;
        self.inner
            .live
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(conversation_id);
        session.opened.remove(conversation_id);
        eprintln!("luuna-agent: conversation {conversation_id} deleted");
        Ok(r#"{"type":"deleted"}"#.into())
    }

    /// A connection closed: its events stop. Runs and their journal state are unaffected.
    pub fn disconnect(&self, session: &Session) {
        let mut live = self.inner.live.lock().unwrap_or_else(|e| e.into_inner());
        for entry in live.values_mut() {
            if entry.sink.as_ref().is_some_and(|(id, _)| *id == session.id) {
                entry.sink = None;
            }
        }
    }

    /// Starts a driver announced by a reply. At most one driver runs per conversation.
    pub fn start(&self, start: Start) {
        let mut live = self.inner.live.lock().unwrap_or_else(|e| e.into_inner());
        let entry = live.entry(start.conversation_id.clone()).or_default();
        if entry.driver.as_ref().is_some_and(|d| !d.is_finished()) {
            return;
        }
        let inner = self.inner.clone();
        entry.driver = Some(tokio::spawn(drive(inner, start)));
    }
}

impl Inner {
    fn emit(&self, conversation_id: &str, line: String) {
        let live = self.live.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((_, sink)) = live.get(conversation_id).and_then(|l| l.sink.as_ref()) {
            let _ = sink.send(line);
        }
    }

    fn journal(&self) -> std::sync::MutexGuard<'_, Journal> {
        self.journal.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn fail(&self, conversation_id: &str, turn_id: &str, error: &AgentError) {
        if let Err(journal_error) =
            self.journal()
                .finish_turn(turn_id, "failed", Some(error.code.as_str()))
        {
            eprintln!(
                "luuna-agent: turn {turn_id} could not be marked failed: {}",
                journal_error.code.as_str()
            );
        }
        eprintln!(
            "luuna-agent: turn {turn_id} failed: {}",
            error.code.as_str()
        );
        self.emit(
            conversation_id,
            serde_json::json!({
                "type": "turn_failed",
                "conversation_id": conversation_id,
                "turn_id": turn_id,
                "code": error.code.as_str(),
                "message": error.message,
            })
            .to_string(),
        );
    }
}

/// Model calls a turn may make in all (tool rounds, the final answer and `pause_turn` resumes).
fn max_model_calls(params: &Params) -> i64 {
    i64::from(params.max_tool_rounds) * 2 + 4
}

async fn drive(inner: Arc<Inner>, start: Start) {
    let conversation_id = start.conversation_id.clone();
    let turn_id = start.turn_id.clone();
    if let Err(error) = drive_turn(&inner, &start).await {
        inner.fail(&conversation_id, &turn_id, &error);
    }
}

async fn drive_turn(inner: &Arc<Inner>, start: &Start) -> Result<(), AgentError> {
    let Start {
        conversation_id,
        turn_id,
        params,
        key,
    } = start;
    let began = std::time::Instant::now();
    loop {
        let turn = inner
            .journal()
            .turn(turn_id)?
            .ok_or_else(|| AgentError::not_found("the turn is gone"))?;
        if turn.state != "running" {
            return Ok(());
        }
        if turn.model_rounds >= max_model_calls(params) {
            return Err(AgentError::new(
                Code::ProviderError,
                "the turn made too many model calls",
            ));
        }
        let final_round = turn.tool_rounds >= i64::from(params.max_tool_rounds);
        if final_round {
            let note = format!(
                r#"{{"type":"text","text":{}}}"#,
                json_string(LAST_ROUND_NOTE)
            );
            inner
                .journal()
                .ensure_note(conversation_id, turn_id, key, note.as_bytes())?;
        }
        let claim = inner.journal().claim_model_step(turn_id)?;
        let (step_id, round, attempts) = match claim {
            Claim::Exhausted => {
                return Err(AgentError::new(
                    Code::ModelRetryExhausted,
                    "the model call was interrupted too many times",
                ))
            }
            Claim::Step {
                id,
                round,
                attempts,
            } => (id, round, attempts),
        };
        if attempts > 1 {
            eprintln!("luuna-agent: turn {turn_id} round {round}: retrying an interrupted model call (attempt {attempts})");
        }
        inner.emit(
            conversation_id,
            serde_json::json!({"type": "turn_started", "conversation_id": conversation_id, "turn_id": turn_id, "round": round}).to_string(),
        );
        let entries = inner.journal().entries(conversation_id)?;
        let messages = build_messages(conversation_id, &entries, key)?;
        let request = ModelRequest {
            model: params.model.clone(),
            max_tokens: params.max_tokens,
            system: params.system.clone(),
            tools: params.tools.iter().map(|t| t.to_owned()).collect(),
            messages,
            effort: params.effort.clone(),
            thinking: params.thinking.clone(),
            tools_disabled: final_round,
        };
        let response = inner.engine.send(&request).await?;
        let parsed = parse_message(&response.raw)?;
        let wants_tools = parsed.stop_reason == "tool_use" && !parsed.tool_uses.is_empty();
        let mut decisions = Vec::new();
        let mut parked = Vec::new();
        for tool in &parsed.tool_uses {
            let answer = |text: &str| ToolDecision::Answer {
                call_id: tool.id.clone(),
                name: tool.name.clone(),
                block: error_result(&tool.id, text),
            };
            if !wants_tools {
                decisions.push(answer(
                    "Not run: the answer stopped before this call was complete.",
                ));
            } else if final_round {
                decisions.push(answer("Not run: the tool round limit was reached."));
            } else if !params.names.contains(&tool.name) {
                decisions.push(answer(&format!(
                    "Tool {} is not available in this conversation.",
                    tool.name
                )));
            } else {
                let token = crate::hex(&crate::random_bytes::<32>()?);
                decisions.push(ToolDecision::Park {
                    call_id: tool.id.clone(),
                    name: tool.name.clone(),
                    park_token_hash: crate::sha256_hex(token.as_bytes()),
                });
                parked.push((tool, token));
            }
        }
        let (next, failure) = if wants_tools && final_round {
            (
                "failed",
                Some(AgentError::new(
                    Code::ProviderError,
                    "the model asked for tools after the last allowed round",
                )),
            )
        } else if wants_tools && !parked.is_empty() {
            ("parked", None)
        } else if wants_tools || parsed.stop_reason == "pause_turn" {
            ("running", None)
        } else {
            ("done", None)
        };
        let turn = inner.journal().commit_model_result(
            conversation_id,
            turn_id,
            &step_id,
            key,
            response.raw.get().as_bytes(),
            &parsed.stop_reason,
            &parsed.usage,
            &decisions,
            next,
            failure.as_ref().map(|f| f.code.as_str()),
        )?;
        // Committed: now the events.
        inner.emit(
            conversation_id,
            to_line(&AssistantEvent {
                kind: "assistant_message",
                conversation_id,
                turn_id,
                round,
                message: &response.raw,
                usage: &parsed.usage,
                stop_reason: &parsed.stop_reason,
            }),
        );
        if !parsed.text.is_empty() {
            inner.emit(
                conversation_id,
                serde_json::json!({"type": "text_delta", "conversation_id": conversation_id, "turn_id": turn_id, "text": parsed.text}).to_string(),
            );
        }
        for (tool, token) in &parked {
            inner.emit(
                conversation_id,
                serde_json::json!({
                    "type": "tool_call",
                    "conversation_id": conversation_id,
                    "turn_id": turn_id,
                    "call_id": tool.id,
                    "name": tool.name,
                    "input": tool.input,
                    "park_token": token,
                })
                .to_string(),
            );
        }
        match next {
            "done" => {
                eprintln!(
                    "luuna-agent: turn {turn_id} finished ({}, {} rounds, {} ms)",
                    parsed.stop_reason,
                    turn.model_rounds,
                    began.elapsed().as_millis()
                );
                inner.emit(
                    conversation_id,
                    serde_json::json!({
                        "type": "turn_finished",
                        "conversation_id": conversation_id,
                        "turn_id": turn_id,
                        "stop_reason": parsed.stop_reason,
                        "rounds": turn.model_rounds,
                        "usage": turn.usage,
                    })
                    .to_string(),
                );
                return Ok(());
            }
            "failed" => {
                let failure = failure.expect("a failed state has its error");
                eprintln!(
                    "luuna-agent: turn {turn_id} failed: {}",
                    failure.code.as_str()
                );
                inner.emit(
                    conversation_id,
                    serde_json::json!({
                        "type": "turn_failed",
                        "conversation_id": conversation_id,
                        "turn_id": turn_id,
                        "code": failure.code.as_str(),
                        "message": failure.message,
                    })
                    .to_string(),
                );
                return Ok(());
            }
            "parked" => return Ok(()),
            _ => continue,
        }
    }
}
