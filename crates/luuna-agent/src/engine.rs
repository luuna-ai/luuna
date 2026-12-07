//! The model engine behind the turn loop.
//!
//! [`AgentEngine`] returns exact provider response bytes. [`MessagesEngine`] serves Anthropic
//! Messages and OpenRouter's non-streaming OpenAI-compatible chat completions. Content travels
//! through [`RawValue`]: Anthropic content blocks and OpenRouter assistant message objects
//! (including reasoning metadata) are replayed without reconstruction.

use crate::{AgentError, Code};
use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;
use serde_json::Value;
use std::future::Future;
use std::pin::Pin;
use std::time::Duration;

/// A boxed future, as the engine trait returns.
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// One message of a request: a role and its content, replayed byte for byte.
#[derive(Debug, Serialize)]
pub struct RequestMessage {
    pub role: &'static str,
    pub content: Box<RawValue>,
}

/// One complete model request.
#[derive(Debug)]
pub struct ModelRequest {
    pub model: String,
    pub max_tokens: u64,
    pub system: String,
    /// The tool definitions the profile allows, as the client offered them.
    pub tools: Vec<Box<RawValue>>,
    pub messages: Vec<RequestMessage>,
    /// `low` .. `max`, sent as `output_config.effort`.
    pub effort: Option<String>,
    /// `{"type":"adaptive"}` or None.
    pub thinking: Option<Value>,
    /// The last request after the tool-round limit: the model may not call tools.
    pub tools_disabled: bool,
}

#[derive(Serialize)]
struct Effort<'a> {
    effort: &'a str,
}

#[derive(Serialize)]
struct ToolChoice {
    #[serde(rename = "type")]
    kind: &'static str,
}

#[derive(Serialize)]
struct AnthropicBody<'a> {
    model: &'a str,
    max_tokens: u64,
    #[serde(skip_serializing_if = "str::is_empty")]
    system: &'a str,
    #[serde(skip_serializing_if = "<[_]>::is_empty")]
    tools: &'a [Box<RawValue>],
    #[serde(skip_serializing_if = "Option::is_none")]
    tool_choice: Option<ToolChoice>,
    messages: &'a [RequestMessage],
    #[serde(skip_serializing_if = "Option::is_none")]
    thinking: Option<&'a Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    output_config: Option<Effort<'a>>,
    /// OpenRouter's provider routing preferences (A14). Never sent to Anthropic.
    #[serde(skip_serializing_if = "Option::is_none")]
    provider: Option<ProviderRouting>,
}

/// OpenRouter routes only to providers that do not store or train on prompts (A14). Its default,
/// `allow`, would let note text reach a provider that keeps it.
#[derive(Serialize)]
struct ProviderRouting {
    data_collection: &'static str,
}

/// Convert the protocol's Anthropic-shaped media blocks to chat content parts.
fn chat_content(content: &Value) -> Result<Value, AgentError> {
    let Some(blocks) = content.as_array() else {
        return Ok(content.clone());
    };
    let mut parts = Vec::new();
    for block in blocks {
        let unsupported =
            || AgentError::new(Code::ProviderError, "unsupported OpenRouter content block");
        let source = &block["source"];
        let url = || -> Result<String, AgentError> {
            match source["type"].as_str() {
                Some("url") => Ok(source["url"].as_str().ok_or_else(unsupported)?.into()),
                Some("base64") => Ok(format!(
                    "data:{};base64,{}",
                    source["media_type"].as_str().ok_or_else(unsupported)?,
                    source["data"].as_str().ok_or_else(unsupported)?
                )),
                _ => Err(unsupported()),
            }
        };
        parts.push(match block["type"].as_str() {
            Some("text") => serde_json::json!({"type":"text","text":block["text"]}),
            Some("image") => serde_json::json!({"type":"image_url","image_url":{"url":url()?}}),
            Some("document") if source["type"] == "text" => {
                serde_json::json!({"type":"text","text":source["data"]})
            }
            Some("document") => serde_json::json!({"type":"file","file":{
                "filename":block.get("title").and_then(Value::as_str).unwrap_or("document.pdf"),
                "file_data":url()?
            }}),
            _ => return Err(unsupported()),
        });
    }
    Ok(Value::Array(parts))
}

impl ModelRequest {
    /// The request body for `provider`.
    pub fn body(&self, provider: Provider) -> Result<Vec<u8>, AgentError> {
        match provider {
            Provider::Anthropic => self.anthropic_body(),
            Provider::OpenRouter => self.openrouter_body(),
        }
    }

    /// OpenAI-compatible chat completions. Assistant objects are replayed as raw JSON,
    /// including reasoning and provider-specific metadata.
    pub fn openrouter_body(&self) -> Result<Vec<u8>, AgentError> {
        let encode = |value: Value| {
            serde_json::value::to_raw_value(&value)
                .map_err(|error| AgentError::internal(error.to_string()))
        };
        let mut messages = Vec::new();
        if !self.system.is_empty() {
            messages.push(encode(
                serde_json::json!({"role":"system","content":self.system}),
            )?);
        }
        for message in &self.messages {
            if message.role == "assistant" {
                messages.push(message.content.to_owned());
                continue;
            }
            let content: Value = serde_json::from_str(message.content.get())
                .map_err(|_| AgentError::internal("invalid stored user content"))?;
            if let Some(blocks) = content.as_array() {
                let mut text = Vec::new();
                for block in blocks {
                    if block["type"] == "tool_result" {
                        messages.push(encode(serde_json::json!({
                            "role":"tool", "tool_call_id":block["tool_use_id"],
                            "content":chat_content(&block["content"])?
                        }))?);
                    } else {
                        text.push(block.clone());
                    }
                }
                if !text.is_empty() {
                    let content = chat_content(&Value::Array(text))?;
                    messages.push(encode(
                        serde_json::json!({"role":"user","content":content}),
                    )?);
                }
            } else {
                messages.push(encode(
                    serde_json::json!({"role":"user","content":content}),
                )?);
            }
        }
        let tools: Result<Vec<Value>, AgentError> = self
            .tools
            .iter()
            .map(|raw| {
                let tool: Value = serde_json::from_str(raw.get())
                    .map_err(|_| AgentError::internal("invalid tool definition"))?;
                let mut function = serde_json::Map::new();
                for name in ["name", "description"] {
                    if let Some(value) = tool.get(name) {
                        function.insert(name.into(), value.clone());
                    }
                }
                function.insert("parameters".into(), tool["input_schema"].clone());
                Ok(serde_json::json!({"type":"function","function":function}))
            })
            .collect();
        #[derive(Serialize)]
        struct Body<'a> {
            model: &'a str,
            max_tokens: u64,
            stream: bool,
            messages: Vec<Box<RawValue>>,
            #[serde(skip_serializing_if = "Vec::is_empty")]
            tools: Vec<Value>,
            #[serde(skip_serializing_if = "Option::is_none")]
            tool_choice: Option<&'static str>,
            provider: ProviderRouting,
        }
        serde_json::to_vec(&Body {
            model: &self.model,
            max_tokens: self.max_tokens,
            stream: false,
            messages,
            tools: tools?,
            tool_choice: self.tools_disabled.then_some("none"),
            provider: ProviderRouting {
                data_collection: "deny",
            },
        })
        .map_err(|error| AgentError::internal(error.to_string()))
    }

    /// The Messages API request body. Raw content is written unchanged.
    pub fn anthropic_body(&self) -> Result<Vec<u8>, AgentError> {
        let body = AnthropicBody {
            model: &self.model,
            max_tokens: self.max_tokens,
            system: &self.system,
            tools: &self.tools,
            tool_choice: (self.tools_disabled && !self.tools.is_empty())
                .then_some(ToolChoice { kind: "none" }),
            messages: &self.messages,
            thinking: self.thinking.as_ref(),
            output_config: self.effort.as_deref().map(|effort| Effort { effort }),
            provider: None,
        };
        serde_json::to_vec(&body).map_err(|error| AgentError::internal(error.to_string()))
    }
}

/// The provider's assistant message, exactly as received.
#[derive(Debug)]
pub struct ModelResponse {
    pub raw: Box<RawValue>,
}

/// A `tool_use` block of a response.
#[derive(Clone, Debug, PartialEq)]
pub struct ToolUse {
    pub id: String,
    pub name: String,
    pub input: Value,
}

/// What the loop reads from a response; `content` is still the exact received bytes.
#[derive(Debug)]
pub struct Parsed {
    pub content: Box<RawValue>,
    pub stop_reason: String,
    pub usage: Value,
    pub tool_uses: Vec<ToolUse>,
    pub text: String,
}

#[derive(Deserialize)]
struct Envelope {
    content: Box<RawValue>,
    #[serde(default)]
    stop_reason: Option<String>,
    #[serde(default)]
    usage: Option<Value>,
    #[serde(default)]
    role: Option<String>,
}

/// Reads a provider response without changing its bytes. Completion `content` is the raw
/// first-choice assistant object; Messages `content` is the raw content block list.
pub fn parse_message(raw: &RawValue) -> Result<Parsed, AgentError> {
    #[derive(Deserialize)]
    struct Completion {
        choices: Vec<Choice>,
        #[serde(default)]
        usage: Value,
    }
    #[derive(Deserialize)]
    struct Choice {
        message: Box<RawValue>,
        finish_reason: String,
    }
    let value: Value = serde_json::from_str(raw.get())
        .map_err(|_| AgentError::new(Code::ProviderError, "invalid provider JSON"))?;
    if value.get("choices").is_some() {
        let completion: Completion = serde_json::from_str(raw.get())
            .map_err(|_| AgentError::new(Code::ProviderError, "invalid completion"))?;
        let choice = completion
            .choices
            .into_iter()
            .next()
            .ok_or_else(|| AgentError::new(Code::ProviderError, "completion has no choices"))?;
        let message: Value = serde_json::from_str(choice.message.get())
            .map_err(|_| AgentError::new(Code::ProviderError, "invalid assistant message"))?;
        if message["role"] != "assistant" {
            return Err(AgentError::new(
                Code::ProviderError,
                "invalid assistant role",
            ));
        }
        let mut tool_uses = Vec::new();
        if let Some(calls) = message.get("tool_calls").filter(|calls| !calls.is_null()) {
            let calls = calls
                .as_array()
                .ok_or_else(|| AgentError::new(Code::ProviderError, "invalid tool_calls"))?;
            for call in calls {
                let invalid = || AgentError::new(Code::ProviderError, "invalid function tool call");
                if call["type"] != "function" {
                    return Err(invalid());
                }
                let id = call["id"].as_str().ok_or_else(invalid)?.to_string();
                let name = call["function"]["name"]
                    .as_str()
                    .ok_or_else(invalid)?
                    .to_string();
                let arguments = call["function"]["arguments"].as_str().ok_or_else(invalid)?;
                let input: Value = serde_json::from_str(arguments).map_err(|_| invalid())?;
                if !input.is_object() {
                    return Err(invalid());
                }
                tool_uses.push(ToolUse { id, name, input });
            }
        }
        return Ok(Parsed {
            content: choice.message,
            stop_reason: match choice.finish_reason.as_str() {
                "stop" => "end_turn".into(),
                "tool_calls" => "tool_use".into(),
                "length" => "max_tokens".into(),
                "content_filter" => "refusal".into(),
                other => other.into(),
            },
            usage: serde_json::json!({
                "input_tokens": completion.usage["prompt_tokens"].as_u64().unwrap_or(0),
                "output_tokens": completion.usage["completion_tokens"].as_u64().unwrap_or(0)
            }),
            text: message["content"].as_str().unwrap_or("").to_string(),
            tool_uses,
        });
    }
    let envelope: Envelope = serde_json::from_str(raw.get()).map_err(|_| {
        AgentError::new(Code::ProviderError, "the provider's message has no content")
    })?;
    if envelope.role.as_deref().is_some_and(|r| r != "assistant") {
        return Err(AgentError::new(
            Code::ProviderError,
            "the provider's message is not an assistant message",
        ));
    }
    let blocks: Vec<Value> = serde_json::from_str(envelope.content.get()).map_err(|_| {
        AgentError::new(Code::ProviderError, "the provider's content is not a list")
    })?;
    let mut tool_uses = Vec::new();
    let mut text = String::new();
    for block in &blocks {
        match block.get("type").and_then(Value::as_str) {
            Some("tool_use") => {
                let id = block.get("id").and_then(Value::as_str);
                let name = block.get("name").and_then(Value::as_str);
                let (Some(id), Some(name)) = (id, name) else {
                    return Err(AgentError::new(
                        Code::ProviderError,
                        "a tool_use block has no id or name",
                    ));
                };
                tool_uses.push(ToolUse {
                    id: id.to_string(),
                    name: name.to_string(),
                    input: block.get("input").cloned().unwrap_or(Value::Null),
                });
            }
            Some("text") => {
                if let Some(t) = block.get("text").and_then(Value::as_str) {
                    text.push_str(t);
                }
            }
            _ => {}
        }
    }
    Ok(Parsed {
        content: envelope.content,
        stop_reason: envelope.stop_reason.unwrap_or_else(|| "end_turn".into()),
        usage: envelope
            .usage
            .filter(Value::is_object)
            .unwrap_or_else(|| Value::Object(Default::default())),
        tool_uses,
        text,
    })
}

/// A model engine. `send` makes one logical request (retrying transient failures itself) and
/// returns the assistant message's exact bytes. Errors carry `provider_error` or
/// `model_retry_exhausted` and never include response bodies.
pub trait AgentEngine: Send + Sync {
    /// The provider this engine serves (`anthropic` or `openrouter`).
    fn provider(&self) -> &'static str;
    fn send<'a>(
        &'a self,
        request: &'a ModelRequest,
    ) -> BoxFuture<'a, Result<ModelResponse, AgentError>>;
}

/// Retry rules (Daily Workspace's `RetryingAgentTransport`): 408, 409, 429, 5xx and 529 are
/// retried at most `max_retries` times; `retry-after-ms`/`retry-after` and `x-should-retry` are
/// honoured; a 429 without `retry-after` is final (a spent cap, not a burst limit).
#[derive(Clone, Debug)]
pub struct RetryPolicy {
    pub max_retries: u32,
    /// The first backoff when the server gives no advice; doubled each retry.
    pub base_delay: Duration,
    pub max_delay: Duration,
    /// The longest `retry-after` honoured; a longer one makes the failure final.
    pub max_retry_after: Duration,
}

impl Default for RetryPolicy {
    fn default() -> Self {
        Self {
            max_retries: 2,
            base_delay: Duration::from_millis(500),
            max_delay: Duration::from_secs(8),
            max_retry_after: Duration::from_secs(60),
        }
    }
}

/// Whether a status may be retried.
pub fn retryable_status(status: u16) -> bool {
    matches!(status, 408 | 409 | 429 | 500..=599)
}

/// The server's retry advice, if any.
fn retry_after(headers: &reqwest::header::HeaderMap) -> Option<Duration> {
    let text = |name: &str| headers.get(name).and_then(|v| v.to_str().ok());
    if let Some(ms) = text("retry-after-ms").and_then(|v| v.trim().parse::<f64>().ok()) {
        if ms.is_finite() && ms >= 0.0 {
            return Some(Duration::from_millis(ms as u64));
        }
    }
    text("retry-after")
        .and_then(|v| v.trim().parse::<f64>().ok())
        .filter(|s| s.is_finite() && *s >= 0.0)
        .map(Duration::from_secs_f64)
}

/// A model provider with a Messages API engine.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Provider {
    /// Anthropic's Messages API (`x-api-key`, `anthropic-version`).
    Anthropic,
    /// OpenRouter's OpenAI-compatible chat completions (`Authorization: Bearer`).
    OpenRouter,
}

impl Provider {
    /// Every provider, as profiles and `open.provider` name them.
    pub const ALL: [Provider; 2] = [Provider::Anthropic, Provider::OpenRouter];

    /// The protocol name: `anthropic` or `openrouter`.
    pub fn name(self) -> &'static str {
        match self {
            Provider::Anthropic => "anthropic",
            Provider::OpenRouter => "openrouter",
        }
    }

    /// The provider called `name`, if there is one.
    pub fn from_name(name: &str) -> Option<Provider> {
        Provider::ALL.into_iter().find(|p| p.name() == name)
    }

    /// How messages name it.
    pub fn label(self) -> &'static str {
        match self {
            Provider::Anthropic => "Anthropic",
            Provider::OpenRouter => "OpenRouter",
        }
    }

    /// The public Messages endpoint.
    pub fn url(self) -> &'static str {
        match self {
            Provider::Anthropic => ANTHROPIC_URL,
            Provider::OpenRouter => OPENROUTER_URL,
        }
    }

    /// The runtime environment variables that may hold its key, alias first (as for Pi).
    pub fn key_variables(self) -> [&'static str; 2] {
        match self {
            Provider::Anthropic => ["LUUNA_PI_ANTHROPIC_API_KEY", "ANTHROPIC_API_KEY"],
            Provider::OpenRouter => ["LUUNA_PI_OPENROUTER_API_KEY", "OPENROUTER_API_KEY"],
        }
    }

    /// Whether `model` is shaped like this provider's ids: OpenRouter ids are `vendor/model`
    /// slugs (a leading `~` marks an alias), Anthropic ids have no `/`.
    pub fn accepts_model(self, model: &str) -> bool {
        match self {
            Provider::Anthropic => !model.contains('/'),
            Provider::OpenRouter => model.contains('/'),
        }
    }
}

/// A Messages API engine (non-streaming) for one [`Provider`]. The stored message is the
/// response body exactly as received. A request that times out fails the turn with
/// `provider_error` and is never retried; the runtime gives one request 30 minutes.
pub struct MessagesEngine {
    provider: Provider,
    client: reqwest::Client,
    url: String,
    api_key: Option<String>,
    policy: RetryPolicy,
}

/// The Anthropic engine is a [`MessagesEngine`] built with [`MessagesEngine::new`].
pub type AnthropicEngine = MessagesEngine;

impl std::fmt::Debug for MessagesEngine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MessagesEngine")
            .field("provider", &self.provider)
            .field("url", &self.url)
            .field("api_key", &self.api_key.as_ref().map(|_| "<set>"))
            .finish()
    }
}

/// The public Messages API endpoint.
pub const ANTHROPIC_URL: &str = "https://api.anthropic.com/v1/messages";
pub const ANTHROPIC_VERSION: &str = "2023-06-01";
/// OpenRouter's non-streaming chat completions endpoint.
pub const OPENROUTER_URL: &str = "https://openrouter.ai/api/v1/chat/completions";

fn install_crypto_provider() {
    static INSTALLED: std::sync::OnceLock<()> = std::sync::OnceLock::new();
    INSTALLED.get_or_init(|| {
        let _ = rustls::crypto::ring::default_provider().install_default();
    });
}

impl MessagesEngine {
    /// The Anthropic engine. `url` is the full Messages endpoint; `api_key` comes from the
    /// runtime's credential chain (ADR 0070). A missing key fails each request with
    /// `provider_error`.
    pub fn new(
        url: &str,
        api_key: Option<String>,
        policy: RetryPolicy,
        timeout: Duration,
    ) -> Result<Self, AgentError> {
        Self::for_provider(Provider::Anthropic, url, api_key, policy, timeout)
    }

    /// The engine for `provider` at `url`.
    pub fn for_provider(
        provider: Provider,
        url: &str,
        api_key: Option<String>,
        policy: RetryPolicy,
        timeout: Duration,
    ) -> Result<Self, AgentError> {
        install_crypto_provider();
        let client = reqwest::Client::builder()
            .timeout(timeout)
            .user_agent("luuna-runtime")
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|error| {
                AgentError::internal(format!("cannot build the HTTP client: {error}"))
            })?;
        Ok(Self {
            provider,
            client,
            url: url.to_string(),
            api_key: api_key.filter(|k| !k.trim().is_empty()),
            policy,
        })
    }

    /// The Anthropic key from the runtime's environment: `LUUNA_PI_ANTHROPIC_API_KEY`, else
    /// `ANTHROPIC_API_KEY` (the alias wins, as for Pi).
    pub fn key_from_env() -> Option<String> {
        Self::provider_key_from_env(Provider::Anthropic)
    }

    /// `provider`'s key from the runtime's environment (alias first).
    pub fn provider_key_from_env(provider: Provider) -> Option<String> {
        provider
            .key_variables()
            .iter()
            .find_map(|name| std::env::var(name).ok().filter(|v| !v.trim().is_empty()))
    }

    async fn attempt(&self, body: &[u8]) -> Result<ModelResponse, Failure> {
        let label = self.provider.label();
        let key = self.api_key.as_deref().ok_or_else(|| {
            Failure::Final(format!(
                "no {label} API key is configured for the runtime ({})",
                self.provider.key_variables()[1]
            ))
        })?;
        let request = self.client.post(&self.url);
        let request = match self.provider {
            Provider::Anthropic => request
                .header("x-api-key", key)
                .header("anthropic-version", ANTHROPIC_VERSION),
            Provider::OpenRouter => request.bearer_auth(key),
        };
        let response = request
            .header("content-type", "application/json")
            .body(body.to_vec())
            .send()
            .await
            .map_err(|error| {
                // reqwest reports URLs and kinds, never headers or bodies.
                if error.is_timeout() {
                    return timed_out(label);
                }
                let kind = if error.is_connect() {
                    "could not connect"
                } else {
                    "failed"
                };
                if error.is_connect() {
                    Failure::Retry(format!("the {label} request {kind}"), None)
                } else {
                    Failure::Final(format!("the {label} request {kind} (not retried)"))
                }
            })?;
        let status = response.status().as_u16();
        let headers = response.headers().clone();
        let bytes = response.bytes().await.map_err(|error| {
            if error.is_timeout() {
                timed_out(label)
            } else {
                Failure::Final(format!("the {label} response was cut off (not retried)"))
            }
        })?;
        if (200..300).contains(&status) {
            let text = String::from_utf8(bytes.to_vec())
                .map_err(|_| Failure::Final(format!("the {label} response is not UTF-8")))?;
            let raw = RawValue::from_string(text)
                .map_err(|_| Failure::Final(format!("the {label} response is not JSON")))?;
            let value: Value = serde_json::from_str(raw.get())
                .map_err(|_| Failure::Final(format!("invalid {label} response")))?;
            if (self.provider == Provider::OpenRouter) != value.get("choices").is_some() {
                return Err(Failure::Final(format!(
                    "unexpected {label} response format"
                )));
            }
            parse_message(&raw).map_err(|e| Failure::Final(e.message))?;
            return Ok(ModelResponse { raw });
        }
        // The body can echo request content: only the status is reported.
        let message = format!("{label} answered {status}");
        let advice = retry_after(&headers);
        let should = headers
            .get("x-should-retry")
            .and_then(|v| v.to_str().ok())
            .map(|v| v.eq_ignore_ascii_case("true"));
        let retry = match should {
            Some(flag) => flag,
            None if status == 429 && advice.is_none() => false,
            None => retryable_status(status),
        };
        if retry {
            Err(Failure::Retry(message, advice))
        } else {
            Err(Failure::Final(message))
        }
    }
}

enum Failure {
    Retry(String, Option<Duration>),
    Final(String),
}

/// A timeout is final, never retried: the provider may still be generating (and billing) the
/// answer, so a retry could pay for it again.
fn timed_out(label: &str) -> Failure {
    Failure::Final(format!("the {label} request timed out (not retried)"))
}

impl AgentEngine for MessagesEngine {
    fn provider(&self) -> &'static str {
        self.provider.name()
    }

    fn send<'a>(
        &'a self,
        request: &'a ModelRequest,
    ) -> BoxFuture<'a, Result<ModelResponse, AgentError>> {
        Box::pin(async move {
            let body = request.body(self.provider)?;
            let mut retries = 0;
            loop {
                match self.attempt(&body).await {
                    Ok(response) => return Ok(response),
                    Err(Failure::Final(message)) => {
                        return Err(AgentError::new(Code::ProviderError, message))
                    }
                    Err(Failure::Retry(message, advice)) => {
                        if retries >= self.policy.max_retries {
                            return Err(AgentError::new(
                                Code::ModelRetryExhausted,
                                format!("{message} after {} retries", retries),
                            ));
                        }
                        let wait = match advice {
                            Some(wait) if wait > self.policy.max_retry_after => {
                                return Err(AgentError::new(Code::ProviderError, message))
                            }
                            Some(wait) => wait,
                            None => self
                                .policy
                                .base_delay
                                .saturating_mul(1 << retries.min(16))
                                .min(self.policy.max_delay),
                        };
                        retries += 1;
                        tokio::time::sleep(wait).await;
                    }
                }
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn body_replays_raw_content_exactly() {
        let content = RawValue::from_string(
            r#"[ {"signature":"sigé==" , "type":"thinking","thinking":"x"} ]"#.to_string(),
        )
        .unwrap();
        let request = ModelRequest {
            model: "m".into(),
            max_tokens: 10,
            system: String::new(),
            tools: vec![],
            messages: vec![RequestMessage {
                role: "assistant",
                content,
            }],
            effort: Some("high".into()),
            thinking: Some(serde_json::json!({"type":"adaptive"})),
            tools_disabled: true,
        };
        let body = String::from_utf8(request.anthropic_body().unwrap()).unwrap();
        assert!(body.contains(
            r#""content":[ {"signature":"sigé==" , "type":"thinking","thinking":"x"} ]"#
        ));
        assert!(body.contains(r#""output_config":{"effort":"high"}"#));
        assert!(!body.contains("system"));
        assert!(!body.contains("tool_choice"), "no tools, no tool_choice");
    }

    #[test]
    fn openrouter_body_preserves_reasoning_and_omits_claude_controls() {
        let assistant = |text: &str| RequestMessage {
            role: "assistant",
            content: RawValue::from_string(text.to_string()).unwrap(),
        };
        let request = ModelRequest {
            model: "deepseek/deepseek-v4-flash".into(),
            max_tokens: 10,
            system: String::new(),
            tools: vec![],
            messages: vec![
                RequestMessage {
                    role: "user",
                    content: RawValue::from_string(r#""hi""#.into()).unwrap(),
                },
                assistant(
                    r#"{"role":"assistant", "content":"é","reasoning":"t","reasoning_details":[{"signature":"s"}]}"#,
                ),
            ],
            effort: Some("high".into()),
            thinking: Some(serde_json::json!({"type":"adaptive"})),
            tools_disabled: false,
        };
        let body = String::from_utf8(request.openrouter_body().unwrap()).unwrap();
        assert!(body.contains(r#"{"role":"assistant", "content":"é","reasoning":"t","reasoning_details":[{"signature":"s"}]}"#));
        let value: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(value["stream"], false);
        assert_eq!(value["provider"]["data_collection"], "deny");
        assert!(value.get("thinking").is_none());
        assert!(value.get("output_config").is_none());
    }

    #[test]
    fn completion_parsing_preserves_message_and_normalizes_metadata() {
        let message = r#"{"role":"assistant", "content":null,"reasoning_content":"é\\/x","reasoning_details":[{"data":"sig"}],"tool_calls":[{"type":"function","id":"t","function":{"name":"search","arguments":"{\"q\":1}"}}]}"#;
        for (reason, expected) in [
            ("tool_calls", "tool_use"),
            ("stop", "end_turn"),
            ("length", "max_tokens"),
            ("content_filter", "refusal"),
        ] {
            let raw = RawValue::from_string(format!(r#"{{"choices":[{{"message":{message},"finish_reason":"{reason}"}}],"usage":{{"prompt_tokens":3,"completion_tokens":4,"completion_tokens_details":{{"reasoning_tokens":2}}}}}}"#)).unwrap();
            let parsed = parse_message(&raw).unwrap();
            assert_eq!(parsed.content.get(), message);
            assert_eq!(parsed.stop_reason, expected);
            assert_eq!(
                parsed.usage,
                serde_json::json!({"input_tokens":3,"output_tokens":4})
            );
            assert_eq!(parsed.tool_uses[0].input, serde_json::json!({"q":1}));
            assert!(parsed.text.is_empty());
        }
        for arguments in ["not JSON", "[]", "null"] {
            let raw = serde_json::value::to_raw_value(&serde_json::json!({
                "choices":[{"finish_reason":"tool_calls","message":{
                    "role":"assistant", "tool_calls":[{"id":"t","type":"function","function":{"name":"search","arguments":arguments}}]
                }}]
            })).unwrap();
            assert!(parse_message(&raw).is_err());
        }
    }

    #[test]
    fn parse_keeps_content_bytes() {
        let raw = RawValue::from_string(
            r#"{"id":"m1","type":"message","role":"assistant","content":[{"type":"text","text":"hi"},{"type":"tool_use","id":"t1","name":"search","input":{"q":1}}],"stop_reason":"tool_use","usage":{"input_tokens":3,"output_tokens":4}}"#.into(),
        )
        .unwrap();
        let parsed = parse_message(&raw).unwrap();
        assert_eq!(parsed.text, "hi");
        assert_eq!(parsed.tool_uses[0].name, "search");
        assert_eq!(parsed.stop_reason, "tool_use");
        assert!(parsed.content.get().starts_with(r#"[{"type":"text""#));
    }
}
