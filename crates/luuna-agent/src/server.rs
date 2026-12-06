//! The agent socket: newline-delimited JSON over a Unix domain socket at
//! `<data>/agent/agent.sock` (folder 0700, socket 0600).
//!
//! On accept the peer is checked by a [`CallerVerifier`] (Phase 1: the peer's uid must be the
//! runtime's). Each line is one JSON object of at most [`MAX_LINE_BYTES`]; every client message
//! carries a string `id`, echoed as `reply_to` in its direct response. Events carry no `reply_to`.
//! Errors are `{"type":"error","reply_to":…,"code":…,"message":…}` and never carry content.

use crate::host::{Host, OpenRequest, Session};
use crate::{AgentError, Code};
use serde::Deserialize;
use serde_json::value::RawValue;
use serde_json::Value;
use std::path::Path;
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};

/// The longest line accepted, newline excluded.
pub const MAX_LINE_BYTES: usize = 4 * 1024 * 1024;

/// Decides whether a connecting process may talk to the host at all. The profile is still chosen
/// by the app token. Phase 2 adds a macOS code-signature verifier (`LOCAL_PEERTOKEN`).
pub trait CallerVerifier: Send + Sync {
    fn verify(&self, stream: &UnixStream) -> Result<(), String>;
}

/// Accepts a peer running as the same user as the runtime.
#[derive(Clone, Copy, Debug)]
pub struct SameUser {
    pub uid: u32,
}

impl Default for SameUser {
    fn default() -> Self {
        // SAFETY: geteuid has no preconditions and cannot fail.
        Self {
            uid: unsafe { libc::geteuid() },
        }
    }
}

impl CallerVerifier for SameUser {
    fn verify(&self, stream: &UnixStream) -> Result<(), String> {
        let credentials = stream
            .peer_cred()
            .map_err(|error| format!("cannot read the peer's credentials: {error}"))?;
        if credentials.uid() == self.uid {
            Ok(())
        } else {
            Err("the peer runs as another user".into())
        }
    }
}

/// Binds the socket. A leftover socket file that nothing answers on is removed first; one that
/// answers belongs to another runtime and is refused.
pub fn bind(path: &Path) -> std::io::Result<UnixListener> {
    if let Some(parent) = path.parent() {
        crate::paths::private_dir(parent)?;
    }
    if path.exists() {
        if std::os::unix::net::UnixStream::connect(path).is_ok() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::AddrInUse,
                format!("another process serves {}", path.display()),
            ));
        }
        std::fs::remove_file(path)?;
    }
    let listener = UnixListener::bind(path)?;
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    Ok(listener)
}

/// Accepts connections until the task is dropped.
pub async fn serve(
    listener: UnixListener,
    host: Host,
    verifier: std::sync::Arc<dyn CallerVerifier>,
) {
    loop {
        let stream = match listener.accept().await {
            Ok((stream, _)) => stream,
            Err(error) => {
                eprintln!("luuna-agent: accept failed: {error}");
                tokio::time::sleep(std::time::Duration::from_millis(100)).await;
                continue;
            }
        };
        let host = host.clone();
        let verifier = verifier.clone();
        tokio::spawn(async move {
            if let Err(reason) = verifier.verify(&stream) {
                eprintln!("luuna-agent: refused a connection: {reason}");
                let (_, mut writer) = stream.into_split();
                let _ = writer
                    .write_all(b"{\"type\":\"error\",\"code\":\"unauthorized\",\"message\":\"this process may not use the agent socket\"}\n")
                    .await;
                return;
            }
            connection(stream, host).await;
        });
    }
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct Message {
    id: Option<String>,
    #[serde(rename = "type")]
    kind: Option<String>,
    token: Option<String>,
    protocol: Option<u64>,
    seal_key: Option<String>,
    conversation_id: Option<String>,
    system: Option<String>,
    tools: Option<Vec<Box<RawValue>>>,
    model: Option<String>,
    max_output_tokens: Option<u64>,
    effort: Option<String>,
    thinking: Option<Value>,
    request_id: Option<String>,
    content: Option<Box<RawValue>>,
    call_id: Option<String>,
    park_token: Option<String>,
    is_error: Option<bool>,
    max_tool_rounds: Option<u64>,
    keep_partial: Option<bool>,
    keep: Option<Vec<String>>,
    turn_id: Option<String>,
    provider: Option<String>,
}

enum Line {
    Eof,
    Text(Vec<u8>),
    TooLong,
}

/// Reads one line of at most `cap` bytes; a longer line is consumed up to its newline.
async fn read_line<R: AsyncBufRead + Unpin>(reader: &mut R, cap: usize) -> std::io::Result<Line> {
    let mut line = Vec::new();
    let mut too_long = false;
    loop {
        let buffer = reader.fill_buf().await?;
        if buffer.is_empty() {
            return Ok(if too_long {
                Line::TooLong
            } else if line.is_empty() {
                Line::Eof
            } else {
                Line::Text(line)
            });
        }
        let (chunk, found) = match buffer.iter().position(|b| *b == b'\n') {
            Some(at) => (&buffer[..at], Some(at + 1)),
            None => (buffer, None),
        };
        if !too_long {
            if line.len() + chunk.len() > cap {
                too_long = true;
                line = Vec::new();
            } else {
                line.extend_from_slice(chunk);
            }
        }
        let used = found.unwrap_or(buffer.len());
        reader.consume(used);
        if found.is_some() {
            return Ok(if too_long {
                Line::TooLong
            } else {
                Line::Text(line)
            });
        }
    }
}

fn error_line(reply_to: Option<&str>, error: &AgentError) -> String {
    let mut value = serde_json::json!({
        "type": "error",
        "code": error.code.as_str(),
        "message": error.message,
    });
    if let Some(id) = reply_to {
        value["reply_to"] = Value::from(id);
    }
    value.to_string()
}

/// Puts `"reply_to":<id>` first in a reply object.
fn with_reply_to(id: &str, body: &str) -> String {
    let id = serde_json::to_string(id).unwrap_or_else(|_| "\"\"".into());
    match body.strip_prefix('{') {
        Some("}") => format!("{{\"reply_to\":{id}}}"),
        Some(rest) => format!("{{\"reply_to\":{id},{rest}"),
        None => body.to_string(),
    }
}

fn need<T>(value: Option<T>, field: &str) -> Result<T, AgentError> {
    value.ok_or_else(|| AgentError::bad_request(format!("{field} is required")))
}

async fn connection(stream: UnixStream, host: Host) {
    let (reader, mut writer) = stream.into_split();
    let (sink, mut outgoing) = tokio::sync::mpsc::unbounded_channel::<String>();
    let writer_task = tokio::spawn(async move {
        while let Some(mut line) = outgoing.recv().await {
            line.push('\n');
            if writer.write_all(line.as_bytes()).await.is_err() {
                break;
            }
        }
    });
    let mut reader = BufReader::new(reader);
    let mut session: Option<Session> = None;
    loop {
        let mut line = match read_line(&mut reader, MAX_LINE_BYTES).await {
            Ok(Line::Eof) | Err(_) => break,
            Ok(Line::TooLong) => {
                let _ = sink.send(error_line(
                    None,
                    &AgentError::bad_request("a line is longer than 4 MiB"),
                ));
                continue;
            }
            Ok(Line::Text(line)) => line,
        };
        if line.iter().all(u8::is_ascii_whitespace) {
            continue;
        }
        let parsed = serde_json::from_slice::<Message>(&line);
        // A hello line carries the seal key: no line outlives its parse.
        zeroize::Zeroize::zeroize(&mut line);
        let message: Message = match parsed {
            Ok(message) => message,
            Err(_) => {
                let _ = sink.send(error_line(
                    None,
                    &AgentError::bad_request(
                        "each line must be one JSON object with the documented field types",
                    ),
                ));
                continue;
            }
        };
        let Some(id) = message.id.clone().filter(|id| !id.is_empty()) else {
            let _ = sink.send(error_line(
                None,
                &AgentError::bad_request("every message needs a string id"),
            ));
            continue;
        };
        match handle(&host, &mut session, &sink, message).await {
            Ok((body, start)) => {
                let _ = sink.send(with_reply_to(&id, &body));
                if let Some(start) = start {
                    host.start(start);
                }
            }
            Err(error) => {
                let _ = sink.send(error_line(Some(&id), &error));
            }
        }
    }
    if let Some(session) = &session {
        host.disconnect(session);
    }
    drop(session);
    drop(sink);
    let _ = writer_task.await;
}

async fn handle(
    host: &Host,
    session: &mut Option<Session>,
    sink: &crate::host::Sink,
    message: Message,
) -> Result<(String, Option<crate::host::Start>), AgentError> {
    let kind = message.kind.clone().unwrap_or_default();
    if kind == "hello" {
        if session.is_some() {
            return Err(AgentError::bad_request(
                "this connection already said hello",
            ));
        }
        // The key's text is zeroed when dropped, on every path.
        let seal_key = zeroize::Zeroizing::new(message.seal_key.unwrap_or_default());
        let protocol = need(message.protocol, "protocol")?;
        let token = need(message.token, "token")?;
        if seal_key.is_empty() {
            return Err(AgentError::bad_request("seal_key is required"));
        }
        let (new, reply) = host.hello(&token, protocol, &seal_key, sink.clone())?;
        *session = Some(new);
        return Ok((reply, None));
    }
    const KNOWN: &[&str] = &[
        "open",
        "submit",
        "tool_result",
        "cancel",
        "history",
        "delete",
        "delete_all",
    ];
    if !KNOWN.contains(&kind.as_str()) {
        return Err(AgentError::new(
            Code::UnknownType,
            format!("unknown message type {kind:?}"),
        ));
    }
    let Some(session) = session.as_mut() else {
        return Err(AgentError::new(
            Code::Unauthorized,
            "say hello with an app token first",
        ));
    };
    match kind.as_str() {
        "open" => host.open(
            session,
            OpenRequest {
                conversation_id: message.conversation_id,
                system: message.system.unwrap_or_default(),
                tools: message.tools.unwrap_or_default(),
                model: need(message.model, "model")?,
                max_output_tokens: message.max_output_tokens,
                effort: message.effort,
                thinking: message.thinking,
                max_tool_rounds: message.max_tool_rounds,
                provider: message.provider,
            },
        ),
        "submit" => host.submit(
            session,
            &need(message.conversation_id, "conversation_id")?,
            &need(message.request_id, "request_id")?,
            &need(message.content, "content")?,
        ),
        "tool_result" => host.tool_result(
            session,
            &need(message.conversation_id, "conversation_id")?,
            &need(message.call_id, "call_id")?,
            &need(message.park_token, "park_token")?,
            &need(message.content, "content")?,
            message.is_error.unwrap_or(false),
        ),
        "cancel" => Ok((
            host.cancel(
                session,
                &need(message.conversation_id, "conversation_id")?,
                message.keep_partial.unwrap_or(false),
            )
            .await?,
            None,
        )),
        "history" => Ok((
            host.history_of(
                session,
                &need(message.conversation_id, "conversation_id")?,
                message.turn_id.as_deref(),
            )?,
            None,
        )),
        "delete_all" => Ok((
            host.delete_all(session, &message.keep.unwrap_or_default())
                .await?,
            None,
        )),
        _ => Ok((
            host.delete(session, &need(message.conversation_id, "conversation_id")?)
                .await?,
            None,
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn long_lines_are_refused_and_skipped() {
        let data = b"{\"a\":1}\nxxxxxxxxxxxxxxxx\n{\"b\":2}\n".to_vec();
        let mut reader = BufReader::with_capacity(4, &data[..]);
        assert!(
            matches!(read_line(&mut reader, 10).await.unwrap(), Line::Text(t) if t == b"{\"a\":1}")
        );
        assert!(matches!(
            read_line(&mut reader, 10).await.unwrap(),
            Line::TooLong
        ));
        assert!(
            matches!(read_line(&mut reader, 10).await.unwrap(), Line::Text(t) if t == b"{\"b\":2}")
        );
        assert!(matches!(
            read_line(&mut reader, 10).await.unwrap(),
            Line::Eof
        ));
    }

    #[test]
    fn reply_to_goes_first() {
        assert_eq!(
            with_reply_to("7", r#"{"type":"deleted"}"#),
            r#"{"reply_to":"7","type":"deleted"}"#
        );
        assert_eq!(with_reply_to("7", "{}"), r#"{"reply_to":"7"}"#);
    }
}
