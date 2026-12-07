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

use crate::engine::{parse_message, AgentEngine, ModelRequest, Provider, RequestMessage};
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
    /// The provider whose engine runs the model (A13).
    pub provider: Provider,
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
    /// Narrows the profile's tool-round limit (A1); clamped to `1..=profile.max_tool_rounds`.
    pub max_tool_rounds: Option<u64>,
    /// `anthropic` (the default) or `openrouter` (A13); the profile must list it.
    pub provider: Option<String>,
}

/// The content block types a `submit` may carry (A7).
pub const USER_BLOCK_TYPES: &[&str] = &["text", "image", "document"];
/// The content block types a `tool_result` may carry (A7).
pub const TOOL_RESULT_BLOCK_TYPES: &[&str] = &["text", "image"];
/// The fields a tool definition may have at `open` (A7). Any other (such as `type`, which could
/// select a provider-run server tool) is refused.
pub const TOOL_FIELDS: &[&str] = &["name", "description", "input_schema"];

/// The stop reasons that end a turn with code `stopped` (A3): the message is committed and sent,
/// and the turn is excluded from replay.
pub const STOPPED_REASONS: &[&str] = &["refusal", "max_tokens", "model_context_window_exceeded"];

/// Checks content against the allowed block types: a string, or a list of objects whose `type` is
/// one of `allowed`. `non_empty` refuses `""` and `[]`.
fn check_content(content: &RawValue, allowed: &[&str], non_empty: bool) -> Result<(), AgentError> {
    let value: Value = serde_json::from_str(content.get())
        .map_err(|_| AgentError::bad_request("content is not JSON"))?;
    match &value {
        Value::String(text) if non_empty && text.is_empty() => {
            Err(AgentError::bad_request("content must not be empty"))
        }
        Value::String(_) => Ok(()),
        Value::Array(blocks) if non_empty && blocks.is_empty() => {
            Err(AgentError::bad_request("content must not be empty"))
        }
        Value::Array(blocks) => {
            for block in blocks {
                let kind = block.get("type").and_then(Value::as_str);
                if !kind.is_some_and(|k| allowed.contains(&k)) {
                    return Err(AgentError::bad_request(format!(
                        "every content block must be an object of type {}",
                        allowed.join(", ")
                    )));
                }
            }
            Ok(())
        }
        _ => Err(AgentError::bad_request(
            "content must be a string or a list of content blocks",
        )),
    }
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

/// The longest line a client must accept (A10); a `history` reply is kept under it.
pub const MAX_REPLY_BYTES: usize = 64 * 1024 * 1024;

/// A driver to start once the reply that announced it has been queued, so events follow it.
#[derive(Debug)]
pub struct Start {
    conversation_id: String,
    turn_id: String,
    params: Arc<Params>,
    key: Arc<SealKey>,
    /// The conversation's binding when `params` were read. Every `open` binds again (even on
    /// the same connection), and then this driver stops after its in-flight step so the driver
    /// queued behind it continues with the limits that `open` gave.
    binding: u64,
}

#[derive(Default)]
struct Live {
    driver: Option<JoinHandle<()>>,
    sink: Option<(u64, Sink)>,
    /// Counts `open`s of the conversation; see [`Start::binding`].
    binding: u64,
}

struct Inner {
    paths: AgentPaths,
    journal: Mutex<Journal>,
    /// One engine per provider, found by [`AgentEngine::provider`].
    engines: Vec<Arc<dyn AgentEngine>>,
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
/// message, tool results first as they were appended. Entries of the turns in `excluded` (failed
/// and cancelled turns, A3) are left out.
pub fn build_messages(
    conversation_id: &str,
    entries: &[crate::journal::Entry],
    excluded: &HashSet<String>,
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
        if entry.kind == "config"
            || entry
                .turn_id
                .as_ref()
                .is_some_and(|turn| excluded.contains(turn))
        {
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
        Self::with_engines(paths, vec![engine], admin_token)
    }

    /// As [`Host::new`], with one engine per provider (A13).
    pub fn with_engines(
        paths: AgentPaths,
        engines: Vec<Arc<dyn AgentEngine>>,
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
                engines,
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
            "providers": profile.providers,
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
    /// `stored_rounds` is the conversation's recorded `max_tool_rounds`, used when the request
    /// carries none.
    fn params(
        &self,
        session: &Session,
        request: &OpenRequest,
        stored_rounds: Option<i64>,
    ) -> Result<(Arc<Params>, Vec<Value>), AgentError> {
        let profile = &session.profile;
        let inferred = if request.model.contains('/') {
            "openrouter"
        } else {
            "anthropic"
        };
        let provider_name = request.provider.as_deref().unwrap_or(inferred);
        let provider = Provider::from_name(provider_name)
            .filter(|_| profile.providers.iter().any(|p| p == provider_name))
            .ok_or_else(|| {
                AgentError::bad_request(format!(
                    "provider {provider_name:?} is not allowed by profile {}",
                    profile.name
                ))
            })?;
        profile.check_model(&request.model)?;
        if !provider.accepts_model(&request.model) {
            return Err(AgentError::bad_request(format!(
                "model {:?} is not a {} model id",
                request.model,
                provider.label()
            )));
        }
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
            let fields = value
                .as_object()
                .ok_or_else(|| AgentError::bad_request("every tool must be an object"))?;
            if let Some(extra) = fields.keys().find(|k| !TOOL_FIELDS.contains(&k.as_str())) {
                return Err(AgentError::bad_request(format!(
                    "a tool definition may only have name, description and input_schema; {extra:?} is not allowed"
                )));
            }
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
            // Rebuilt from the allowed fields only.
            let mut rebuilt = serde_json::Map::new();
            for field in TOOL_FIELDS {
                if let Some(v) = value.get(*field) {
                    rebuilt.insert((*field).to_string(), v.clone());
                }
            }
            values.push(Value::Object(rebuilt));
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
        let rounds = request
            .max_tool_rounds
            .or_else(|| stored_rounds.and_then(|r| u64::try_from(r).ok()))
            .unwrap_or(u64::from(profile.max_tool_rounds))
            .clamp(1, u64::from(profile.max_tool_rounds));
        let tools = values
            .iter()
            .map(|v| raw(v.to_string()))
            .collect::<Result<Vec<_>, _>>()?;
        let params = Params {
            system: request.system.clone(),
            tools,
            names,
            model: request.model.clone(),
            max_tokens,
            effort: request.effort.clone(),
            thinking: request.thinking.clone(),
            max_tool_rounds: u32::try_from(rounds).unwrap_or(profile.max_tool_rounds),
            provider,
        };
        Ok((Arc::new(params), values))
    }

    fn bind(&self, session: &Session, conversation_id: &str) {
        let mut live = self.inner.live.lock().unwrap_or_else(|e| e.into_inner());
        let entry = live.entry(conversation_id.to_string()).or_default();
        entry.sink = Some((session.id, session.sink.clone()));
        entry.binding += 1;
    }

    /// `open`: creates a conversation, or re-binds an existing one after checking its profile, seal
    /// key and context fingerprint. A turn a crash left running continues (the returned
    /// [`Start`]); parked calls are offered again with fresh park tokens.
    pub fn open(
        &self,
        session: &mut Session,
        request: OpenRequest,
    ) -> Result<(String, Option<Start>), AgentError> {
        let stored = match &request.conversation_id {
            Some(id) => self.journal().conversation(id)?,
            None => None,
        };
        let (params, tool_values) = self.params(
            session,
            &request,
            stored.as_ref().and_then(|c| c.max_tool_rounds),
        )?;
        let print = fingerprint(&request.system, &tool_values, &request.model);
        let requested_rounds = request
            .max_tool_rounds
            .map(|r| i64::try_from(r).unwrap_or(i64::MAX));
        let Some(id) = request.conversation_id.clone() else {
            let config = canonical(&serde_json::json!({
                "system": request.system,
                "tools": tool_values,
                "model": request.model,
                "max_output_tokens": params.max_tokens,
                "effort": request.effort,
                "thinking": request.thinking,
                "provider": params.provider.name(),
            }));
            let id = self.journal().create_conversation(
                &session.profile.name,
                &session.key,
                &print,
                &request.model,
                requested_rounds,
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
        let conversation = stored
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
        if let Some(rounds) = requested_rounds {
            self.journal().set_max_tool_rounds(&id, rounds)?;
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
            // Always a Start: one queued behind a live driver runs after it and stops at once if
            // the turn is no longer running (A6).
            let start = Some(Start {
                conversation_id: id.clone(),
                turn_id: turn.id.clone(),
                params,
                key: session.key.clone(),
                binding: self.inner.binding(&id),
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
            journal.add_park_token(conversation_id, &call, &crate::sha256_hex(token.as_bytes()))?;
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

    /// Like `opened`, for requests that start work: the conversation's events must go to this
    /// connection. When another connection opened it since, the request is refused with `busy`
    /// before anything is committed, so no accepted work waits on a connection that will never
    /// drive it. Opening the conversation again binds it back.
    fn bound_here(
        &self,
        session: &Session,
        conversation_id: &str,
    ) -> Result<Arc<Params>, AgentError> {
        let params = self.opened(session, conversation_id)?;
        if !self.inner.bound_to(conversation_id, session.id) {
            return Err(AgentError::new(
                Code::Busy,
                "another connection opened this conversation; open it again on this one",
            ));
        }
        Ok(params)
    }

    /// `submit`: commits the turn and the user entry, then answers `accepted`.
    pub fn submit(
        &self,
        session: &Session,
        conversation_id: &str,
        request_id: &str,
        content: &RawValue,
    ) -> Result<(String, Option<Start>), AgentError> {
        let params = self.bound_here(session, conversation_id)?;
        if request_id.trim().is_empty() || request_id.len() > 200 {
            return Err(AgentError::bad_request(
                "request_id must be 1 to 200 characters",
            ));
        }
        check_content(content, USER_BLOCK_TYPES, true)?;
        let (turn, duplicate) = self.journal().begin_turn(
            conversation_id,
            request_id,
            &session.key,
            content.get().as_bytes(),
        )?;
        let reply =
            serde_json::json!({"type": "accepted", "turn_id": turn.id, "duplicate": duplicate});
        // A duplicate of a turn that is still running starts its driver too (A6): the first
        // driver may have stopped for want of a connection.
        let start = (!duplicate || turn.state == "running").then(|| Start {
            conversation_id: conversation_id.to_string(),
            turn_id: turn.id.clone(),
            params,
            key: session.key.clone(),
            binding: self.inner.binding(conversation_id),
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
        let params = self.bound_here(session, conversation_id)?;
        check_content(content, TOOL_RESULT_BLOCK_TYPES, false)?;
        let mut journal = self.journal();
        let step = journal
            .tool_step(conversation_id, call_id)?
            .ok_or_else(|| AgentError::not_found("no tool call with that call_id"))?;
        let duplicate = |journal: &Journal| -> Result<(String, Option<Start>), AgentError> {
            // A6: a duplicate whose turn is running (its round complete) starts the driver.
            let running = journal
                .turn(&step.turn_id)?
                .is_some_and(|t| t.state == "running");
            Ok((
                r#"{"type":"tool_result_ok","duplicate":true}"#.into(),
                running.then(|| Start {
                    conversation_id: conversation_id.to_string(),
                    turn_id: step.turn_id.clone(),
                    params: params.clone(),
                    key: session.key.clone(),
                    binding: self.inner.binding(conversation_id),
                }),
            ))
        };
        if step.state != "parked" {
            return duplicate(&journal);
        }
        // A5: every token issued for the call is valid until it has a result. Each is compared
        // in constant time and all are checked.
        let presented = crate::sha256_hex(park_token.as_bytes());
        let valid = journal
            .park_token_hashes(conversation_id, call_id)?
            .iter()
            .fold(false, |found, hash| {
                crate::tokens::constant_time_eq(presented.as_bytes(), hash.as_bytes()) | found
            });
        if !valid {
            return Err(AgentError::bad_request(
                "park_token does not match this call; use the newest one offered",
            ));
        }
        let block = tool_result_block(call_id, content, is_error);
        let committed =
            journal.commit_tool_result(conversation_id, call_id, &session.key, &block, is_error)?;
        match committed {
            ToolResultCommit::Duplicate => duplicate(&journal),
            ToolResultCommit::Committed {
                turn_id,
                round_complete,
            } => {
                drop(journal);
                let start = round_complete.then(|| Start {
                    conversation_id: conversation_id.to_string(),
                    turn_id,
                    params,
                    key: session.key.clone(),
                    binding: self.inner.binding(conversation_id),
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
    /// its step recorded `unknown`. With `keep_partial` the turn's committed rounds stay in replay
    /// (`cancelled_partial`, A4); otherwise the turn is `cancelled` and excluded from replay (A3).
    ///
    /// The reply is `cancelled {state:"idle"}`, plus `turn_id` and `turn_state` when a turn was
    /// ended.
    pub async fn cancel(
        &self,
        session: &Session,
        conversation_id: &str,
        keep_partial: bool,
    ) -> Result<String, AgentError> {
        self.opened(session, conversation_id)?;
        self.stop_driver(conversation_id).await;
        let mut journal = self.journal();
        let mut reply = serde_json::json!({"type": "cancelled", "state": "idle"});
        if let Some(turn) = journal.active_turn(conversation_id)? {
            if let Some(state) = journal.close_parked(
                conversation_id,
                &turn.id,
                &session.key,
                |call| error_result(call, "Cancelled by the user before this tool ran."),
                keep_partial,
            )? {
                eprintln!("luuna-agent: turn {} {state}", turn.id);
                reply["turn_id"] = Value::from(turn.id);
                reply["turn_state"] = Value::from(state);
            }
        }
        Ok(reply.to_string())
    }

    /// `history`: every turn with its user content and its assistant messages, byte for byte.
    pub fn history(&self, session: &Session, conversation_id: &str) -> Result<String, AgentError> {
        self.history_of(session, conversation_id, None)
    }

    /// `history`, of one turn when `turn_id` is given (A12). A reply that would be longer than
    /// the client's line cap ([`MAX_REPLY_BYTES`]) is refused with `bad_request` rather than sent
    /// as a line the client cannot read; one turn is bounded by its own limits.
    pub fn history_of(
        &self,
        session: &Session,
        conversation_id: &str,
        turn_id: Option<&str>,
    ) -> Result<String, AgentError> {
        self.opened(session, conversation_id)?;
        let journal = self.journal();
        let mut turns = journal.turns(conversation_id)?;
        if let Some(wanted) = turn_id {
            turns.retain(|turn| turn.id == wanted);
            if turns.is_empty() {
                return Err(AgentError::not_found("no such turn"));
            }
        }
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
        let line = to_line(&History {
            kind: "history",
            turns: out,
        });
        if line.len() > MAX_REPLY_BYTES {
            return Err(AgentError::bad_request(
                "this history is longer than a line may be; ask for one turn with turn_id",
            ));
        }
        Ok(line)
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
        self.remove(session, conversation_id).await?;
        Ok(r#"{"type":"deleted"}"#.into())
    }

    /// `delete_all` (A11): deletes every conversation the caller's profile owns except those in
    /// `keep`, including ones the client no longer knows about. Like `delete`, needs no seal key.
    pub async fn delete_all(
        &self,
        session: &mut Session,
        keep: &[String],
    ) -> Result<String, AgentError> {
        let ids = self.journal().conversation_ids(&session.profile.name)?;
        let mut count = 0u64;
        for id in ids.iter().filter(|id| !keep.contains(id)) {
            self.remove(session, id).await?;
            count += 1;
        }
        Ok(format!(r#"{{"type":"deleted","count":{count}}}"#))
    }

    async fn remove(&self, session: &mut Session, conversation_id: &str) -> Result<(), AgentError> {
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
        Ok(())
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

    /// Starts a driver announced by a reply. A Start is never dropped (A6): when a driver is still
    /// running for the conversation, the new one waits for it to end and then runs, reading the
    /// turn's state afresh (a turn no longer `running` ends it at once). So at most one driver
    /// runs per conversation, and work accepted while the previous one was finishing still runs.
    pub fn start(&self, start: Start) {
        let mut live = self.inner.live.lock().unwrap_or_else(|e| e.into_inner());
        let entry = live.entry(start.conversation_id.clone()).or_default();
        let previous = entry
            .driver
            .take()
            .filter(|d| !d.is_finished())
            .map(AbortOnDrop);
        let inner = self.inner.clone();
        entry.driver = Some(tokio::spawn(async move {
            if let Some(mut previous) = previous {
                let _ = (&mut previous.0).await;
            }
            drive(inner, start).await;
        }));
    }
}

/// Aborts a task when dropped, so aborting a queued driver also aborts the one it waits on.
struct AbortOnDrop(JoinHandle<()>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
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

    /// Whether a connection is bound to the conversation (it has events to go to).
    fn bound(&self, conversation_id: &str) -> bool {
        let live = self.live.lock().unwrap_or_else(|e| e.into_inner());
        live.get(conversation_id).is_some_and(|l| l.sink.is_some())
    }

    /// How many times the conversation has been opened (bound) so far.
    fn binding(&self, conversation_id: &str) -> u64 {
        let live = self.live.lock().unwrap_or_else(|e| e.into_inner());
        live.get(conversation_id).map_or(0, |l| l.binding)
    }

    /// Whether the conversation's events go to this connection.
    fn bound_to(&self, conversation_id: &str, session_id: u64) -> bool {
        let live = self.live.lock().unwrap_or_else(|e| e.into_inner());
        live.get(conversation_id)
            .and_then(|l| l.sink.as_ref())
            .is_some_and(|(id, _)| *id == session_id)
    }

    /// Fails the turn and, only once that is committed, sends `turn_failed` (commit before
    /// event). A turn that had already ended (cancelled, say) is left as it is, silently.
    fn fail(&self, conversation_id: &str, turn_id: &str, error: &AgentError) {
        match self
            .journal()
            .finish_turn(turn_id, "failed", Some(error.code.as_str()))
        {
            Ok(true) => {}
            Ok(false) => return,
            Err(journal_error) => {
                eprintln!(
                    "luuna-agent: turn {turn_id} could not be marked failed: {}",
                    journal_error.code.as_str()
                );
                return;
            }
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
        binding,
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
        // A9: with no connection bound, start no new model call. The turn stays `running` and
        // its driver starts again on the next `open`.
        if !inner.bound(conversation_id) {
            eprintln!("luuna-agent: turn {turn_id} waits for its app to reconnect");
            return Ok(());
        }
        // The conversation was opened again (on this connection or another): the driver queued
        // behind this one carries on with the parameters that `open` gave.
        if inner.binding(conversation_id) != *binding {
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
        let (entries, excluded) = {
            let journal = inner.journal();
            let excluded: HashSet<String> = journal
                .turns(conversation_id)?
                .into_iter()
                .filter(|t| !t.replayed())
                .map(|t| t.id)
                .collect();
            (journal.entries(conversation_id)?, excluded)
        };
        let messages = build_messages(conversation_id, &entries, &excluded, key)?;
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
        let engine = inner
            .engines
            .iter()
            .find(|e| e.provider() == params.provider.name())
            .ok_or_else(|| {
                AgentError::new(
                    Code::ProviderError,
                    format!("this runtime has no {} engine", params.provider.label()),
                )
            })?;
        let response = engine.send(&request).await?;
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
        let (next, failure) = if STOPPED_REASONS.contains(&parsed.stop_reason.as_str()) {
            (
                "failed",
                Some(AgentError::new(
                    Code::Stopped,
                    format!("the model stopped: {}", parsed.stop_reason),
                )),
            )
        } else if !parsed.tool_uses.is_empty() && params.tools.is_empty() {
            // Tool blocks are never replayed to a request without `tools`: the turn fails and,
            // being failed, is left out of later requests (A3).
            (
                "failed",
                Some(AgentError::new(
                    Code::ProviderError,
                    "the model called a tool, but this conversation offers none",
                )),
            )
        } else if wants_tools && final_round {
            (
                "failed",
                Some(AgentError::new(
                    Code::ToolLimit,
                    format!(
                        "the model still asked for tools after {} tool rounds",
                        params.max_tool_rounds
                    ),
                )),
            )
        } else if wants_tools && !parked.is_empty() {
            ("parked", None)
        } else if wants_tools || parsed.stop_reason == "pause_turn" {
            ("running", None)
        } else {
            ("done", None)
        };
        let committed = inner.journal().commit_model_result(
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
        let Some(turn) = committed else {
            // The turn ended (cancelled, failed) while the model was answering: nothing was
            // committed and nothing is sent.
            eprintln!("luuna-agent: turn {turn_id} round {round}: a late model result was dropped");
            return Ok(());
        };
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
