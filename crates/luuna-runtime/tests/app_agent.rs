//! The app agent socket (ADR 0102) in a real runtime process: it starts beside the HTTP API, and
//! the two never accept each other's credentials. No provider key reaches the process, so a turn
//! fails with `provider_error` before any network request.
#![cfg(unix)]

use base64::Engine as _;
use serde_json::{json, Value};
use std::{
    io::{BufRead, BufReader, Read, Write},
    net::TcpStream,
    os::unix::net::UnixStream,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    time::Duration,
};

const TOKEN: &str = "synthetic-agent-service-token-of-32-bytes-or-more";
const BINARY: &str = env!("CARGO_BIN_EXE_luuna-runtime");

struct Runtime {
    child: Child,
    address: String,
    socket: PathBuf,
}

impl Drop for Runtime {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Runtime {
    fn start(data: &Path, home: &Path) -> Runtime {
        let mut child = Command::new(BINARY)
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("HOME", home)
            .env("LUUNA_API_TOKEN", TOKEN)
            .env("LUUNA_DATA_DIR", data)
            .env("LUUNA_PORT", "0")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let stderr = child.stderr.take().unwrap();
        let (sender, receiver) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stderr).lines().map_while(Result::ok) {
                let _ = sender.send(line);
            }
        });
        let mut address = None;
        let mut socket = None;
        while address.is_none() || socket.is_none() {
            let line = receiver
                .recv_timeout(Duration::from_secs(60))
                .expect("the runtime reports its address and its agent socket");
            if let Some(at) = line.find("http://") {
                address = Some(line[at + 7..].trim().trim_end_matches('/').to_owned());
            }
            if let Some(path) = line.strip_prefix("Luuna app agent socket at ") {
                socket = Some(PathBuf::from(path.trim()));
            }
            assert!(!line.contains("agent host is off"), "{line}");
        }
        Runtime {
            child,
            address: address.unwrap(),
            socket: socket.unwrap(),
        }
    }

    fn get(&self, path: &str, token: &str) -> u16 {
        let mut stream = TcpStream::connect(&self.address).unwrap();
        write!(
            stream,
            "GET {path} HTTP/1.1\r\nHost: {}\r\nAuthorization: Bearer {token}\r\nConnection: close\r\n\r\n",
            self.address
        )
        .unwrap();
        let mut response = String::new();
        stream.read_to_string(&mut response).unwrap();
        response.split_whitespace().nth(1).unwrap().parse().unwrap()
    }
}

struct Client {
    reader: BufReader<UnixStream>,
    writer: UnixStream,
}

impl Client {
    fn connect(path: &Path) -> Client {
        let stream = UnixStream::connect(path).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(30)))
            .unwrap();
        Client {
            writer: stream.try_clone().unwrap(),
            reader: BufReader::new(stream),
        }
    }
    fn send(&mut self, value: Value) {
        writeln!(self.writer, "{value}").unwrap();
    }
    fn next(&mut self) -> Value {
        let mut line = String::new();
        self.reader.read_line(&mut line).unwrap();
        serde_json::from_str(&line).unwrap()
    }
    fn until(&mut self, kind: &str) -> Value {
        loop {
            let value = self.next();
            if value["type"] == kind {
                return value;
            }
        }
    }
}

#[test]
fn the_socket_and_the_http_api_keep_their_tokens_apart() {
    let root = tempfile::tempdir().unwrap();
    let data = root.path().join("data");
    let home = root.path().join("home");
    std::fs::create_dir_all(&home).unwrap();
    let runtime = Runtime::start(&data, &home);
    assert_eq!(runtime.socket, data.join("agent").join("agent.sock"));
    use std::os::unix::fs::PermissionsExt;
    let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(&runtime.socket), 0o600);
    assert_eq!(mode(&data.join("agent")), 0o700);
    assert!(data.join("agent/profiles/daily-workspace.toml").exists());
    assert!(data.join("agent/journal.sqlite").exists());

    let seal_key = base64::engine::general_purpose::STANDARD.encode([9u8; 32]);
    let mut client = Client::connect(&runtime.socket);
    // The service token is not an app token.
    client.send(json!({"id": "1", "type": "hello", "token": TOKEN, "protocol": 1, "seal_key": seal_key, "client": {"name": "test", "version": "0"}}));
    assert_eq!(client.next()["code"], "unauthorized");
    // An app token, minted as `lu agent token` does, opens the built-in profile.
    let app =
        luuna_agent::tokens::mint(&data.join("agent/tokens.json"), "daily-workspace").unwrap();
    client.send(json!({"id": "2", "type": "hello", "token": app, "protocol": 1, "seal_key": seal_key, "client": {"name": "test", "version": "0"}}));
    let hello = client.next();
    assert_eq!(hello["type"], "hello_ok", "{hello}");
    assert_eq!(hello["profile"], "daily-workspace");
    assert_eq!(hello["limits"]["max_tool_rounds"], 20);
    // ... and is never accepted by the HTTP API, which still takes the service token.
    assert_eq!(runtime.get("/api/v1/runs", &app), 401);
    assert_eq!(runtime.get("/api/v1/runs", TOKEN), 200);
    // No agent route exists on HTTP.
    assert_eq!(runtime.get("/api/v1/agent", TOKEN), 404);

    // No provider key reached the process: the turn fails at once, content-free.
    client.send(json!({"id": "3", "type": "open", "system": "s", "tools": [{"name": "search_notes", "input_schema": {"type": "object"}}], "model": "claude-sonnet-5-5"}));
    let opened = client.next();
    let conversation = opened["conversation_id"].as_str().unwrap().to_string();
    client.send(json!({"id": "4", "type": "submit", "conversation_id": conversation, "request_id": "r", "content": "hello"}));
    assert_eq!(client.next()["type"], "accepted");
    let failed = client.until("turn_failed");
    assert_eq!(failed["code"], "provider_error");
    assert!(failed["message"]
        .as_str()
        .unwrap()
        .contains("ANTHROPIC_API_KEY"));
}
