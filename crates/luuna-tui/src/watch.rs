//! `lu watch` and `lu jev` (ADR 0099): run the project's own application from Luuna with its
//! debug logs captured, and let jev turn what goes wrong into Missions tickets.
//!
//! Both are local words, like `lu prime`: they run in the client on the current folder's
//! `.luuna/` store, with no runtime. `lu watch` starts the command the developer typed, with
//! the developer's own permissions exactly as typing it in a shell would (it is not an agent
//! and not sandboxed), passes its output through unchanged, keeps a private copy under
//! `.luuna/jev/logs/`, and files a ticket for each new incident while it runs.

use crate::jev::{self, Filed, Filing, Incident, Level, Store, Triage};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::io::Write;
use std::path::Path;
use tokio::io::{AsyncRead, AsyncReadExt};

pub struct Report {
    pub code: i32,
    pub stdout: String,
    pub stderr: String,
}

fn usage(code: i32, message: &str, program: &str) -> Report {
    Report {
        code,
        stdout: String::new(),
        stderr: format!("{message}\n\n{}", watch_help(program)),
    }
}

pub fn watch_help(program: &str) -> String {
    format!(
        "Usage: {program} watch [options] -- <command> [args…]\n\n\
         Runs your application, shows its output unchanged, keeps a private copy in .luuna/jev/logs/,\n\
         and has jev file one ticket per new warning, error or crash (repeats are counted, not refiled).\n\n\
         Options:\n\
         \x20 --name <name>          what the tickets call the source (default: the command's name)\n\
         \x20 --min-level <level>    warn, error or fatal (default: the jev config, warn)\n\
         \x20 --debug / --no-debug   set common debug-logging variables for the app (default: on when jev is always on)\n\
         \x20 --dry-run              report incidents, file nothing\n\
         \x20 --max-tickets <n>      tickets this run may file (default: the jev config, 10)\n\n\
         The command runs with your own permissions, as it would in your shell; it is not sandboxed.\n\
         See also: {program} jev --help\n"
    )
}

pub fn jev_help(program: &str) -> String {
    format!(
        "Usage: {program} jev <command>\n\n\
         jev triages logs into tickets (ADR 0099). It never sends a log anywhere.\n\n\
         Commands:\n\
         \x20 status                         the config and every incident jev has seen, with its ticket\n\
         \x20 scan <log> [--name n] [--dry-run] [--min-level l]\n\
         \x20                                triage a log file (or - for stdin) and file tickets\n\
         \x20 sweep [--dry-run]              triage what Luuna's own runtime logged since the last sweep\n\
         \x20 always on|off [--min-level l] [--max-tickets n]\n\
         \x20                                always-on mode: watch with debug logs and sweep Luuna's log after each watch\n\
         \x20 brief <log>                    print a redacted triage brief to hand to an agent (agents/jev.md)\n\n\
         Run an app under jev: {program} watch -- <command>\n"
    )
}

struct Options {
    name: Option<String>,
    min_level: Option<Level>,
    debug: Option<bool>,
    dry_run: bool,
    max_tickets: Option<usize>,
    rest: Vec<String>,
}

fn parse(args: &[String], allow_command: bool) -> Result<Options, String> {
    let mut options = Options {
        name: None,
        min_level: None,
        debug: None,
        dry_run: false,
        max_tickets: None,
        rest: Vec::new(),
    };
    let mut i = 0;
    while i < args.len() {
        let arg = args[i].as_str();
        let value = |i: usize| {
            args.get(i + 1)
                .cloned()
                .ok_or_else(|| format!("{arg} needs a value"))
        };
        match arg {
            "--" => {
                options.rest.extend(args[i + 1..].iter().cloned());
                break;
            }
            "--name" => {
                options.name = Some(value(i)?);
                i += 1;
            }
            "--min-level" => {
                let v = value(i)?;
                options.min_level =
                    Some(Level::parse(&v).ok_or("--min-level takes warn, error or fatal")?);
                i += 1;
            }
            "--max-tickets" => {
                let v = value(i)?;
                options.max_tickets = Some(
                    v.parse::<usize>()
                        .ok()
                        .filter(|n| (1..=100).contains(n))
                        .ok_or("--max-tickets takes 1 to 100")?,
                );
                i += 1;
            }
            "--debug" => options.debug = Some(true),
            "--no-debug" => options.debug = Some(false),
            "--dry-run" => options.dry_run = true,
            other if other.starts_with("--") && options.rest.is_empty() => {
                return Err(format!("Unknown option {other}"));
            }
            _ => {
                if !allow_command && !options.rest.is_empty() {
                    return Err(format!("Unexpected argument {arg}"));
                }
                options.rest.push(args[i].clone());
                if allow_command {
                    // The command starts here; everything after it is its own.
                    options.rest.extend(args[i + 1..].iter().cloned());
                    break;
                }
            }
        }
        i += 1;
    }
    Ok(options)
}

/// The debug-logging variables `--debug` sets, each only when the developer has not set it.
pub const DEBUG_ENV: &[(&str, &str)] = &[
    ("RUST_LOG", "debug"),
    ("RUST_BACKTRACE", "1"),
    ("LOG_LEVEL", "debug"),
    ("LOGLEVEL", "debug"),
    ("PYTHONUNBUFFERED", "1"),
    ("PYTHONDEVMODE", "1"),
    ("NODE_OPTIONS_JEV", "--trace-warnings"),
];

fn store_here() -> Result<Store, String> {
    let cwd = std::env::current_dir().map_err(|e| e.to_string())?;
    let root = jev::project_root(&cwd).ok_or(
        "No .luuna/ store in this folder or above it. Run `lu init` (or `lu tickets init`) first.",
    )?;
    Ok(Store { root })
}

fn missions_ready(store: &Store) -> bool {
    store.root.join(".luuna").join("missions").is_dir()
}

fn relative(store: &Store, path: &Path) -> String {
    path.strip_prefix(&store.root)
        .unwrap_or(path)
        .display()
        .to_string()
}

fn safe_name(text: &str) -> String {
    let name: String = text
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '-'
            }
        })
        .take(40)
        .collect();
    let name = name.trim_matches('-').to_string();
    if name.is_empty() {
        "app".into()
    } else {
        name
    }
}

fn describe(filed: &Filed, incident: &Incident) -> String {
    let what = format!("{} {}", incident.level.word(), incident.message);
    let what: String = what.chars().take(120).collect();
    match filed {
        Filed::Ticket(id) => format!("jev: filed {id} · {what}"),
        Filed::Known(id) => format!("jev: seen again ({id}) · {what}"),
        Filed::Skipped(reason) => format!("jev: noted ({reason}) · {what}"),
        Filed::Failed(message) => format!("jev: could not file a ticket ({message}) · {what}"),
    }
}

fn secret_env() -> Vec<String> {
    let vars: Vec<(String, String)> = std::env::vars().collect();
    jev::known_secrets(vars.iter().map(|(k, v)| (k.as_str(), v.as_str())))
}

/// `lu watch …`
pub async fn watch(args: &[String], program: &str) -> Report {
    if args
        .iter()
        .take_while(|a| *a != "--")
        .any(|a| a == "--help" || a == "-h")
        || args.is_empty()
    {
        return Report {
            code: if args.is_empty() { 2 } else { 0 },
            stdout: if args.is_empty() {
                String::new()
            } else {
                watch_help(program)
            },
            stderr: if args.is_empty() {
                watch_help(program)
            } else {
                String::new()
            },
        };
    }
    let options = match parse(args, true) {
        Ok(o) => o,
        Err(message) => return usage(2, &message, program),
    };
    if options.rest.is_empty() {
        return usage(2, "Name the command to run after --.", program);
    }
    let store = match store_here() {
        Ok(s) => s,
        Err(message) => {
            return Report {
                code: 1,
                stdout: String::new(),
                stderr: format!("{message}\n"),
            }
        }
    };
    let config = store.config();
    let debug = options.debug.unwrap_or(config.always);
    let source = options.name.clone().unwrap_or_else(|| {
        Path::new(&options.rest[0])
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| options.rest[0].clone())
    });
    if let Err(error) = store.ensure() {
        return Report {
            code: 1,
            stdout: String::new(),
            stderr: format!("jev: cannot prepare .luuna/jev/: {error}\n"),
        };
    }
    let log_path = unique_log(&store, &source);
    let mut log = match open_private(&log_path) {
        Ok(f) => f,
        Err(error) => {
            return Report {
                code: 1,
                stdout: String::new(),
                stderr: format!("jev: cannot write {}: {error}\n", log_path.display()),
            }
        }
    };
    let command_line = options.rest.join(" ");
    let dry_run = options.dry_run || !missions_ready(&store);
    let mut notes = Vec::new();
    if !missions_ready(&store) && !options.dry_run {
        notes.push("jev: no ticket store here (.luuna/missions/); incidents are reported, not filed. Run `lu tickets init` to file them.".to_string());
    }
    let mut filing = Filing {
        store: &store,
        state: store.state(),
        source: source.clone(),
        command: command_line.clone(),
        log: relative(&store, &log_path),
        known: secret_env(),
        min_level: options.min_level.unwrap_or(config.min_level),
        budget: options.max_tickets.unwrap_or(config.max_tickets),
        dry_run,
        labels: "jev,from-logs".into(),
        filed: 0,
    };

    let mut command = tokio::process::Command::new(&options.rest[0]);
    command
        .args(&options.rest[1..])
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .stdin(std::process::Stdio::inherit())
        .kill_on_drop(true);
    if debug {
        for (name, value) in DEBUG_ENV {
            let name = if *name == "NODE_OPTIONS_JEV" {
                "NODE_OPTIONS"
            } else {
                name
            };
            if std::env::var_os(name).is_none() {
                command.env(name, value);
            }
        }
    }
    eprintln!(
        "jev: watching `{}` · log {} · debug logging {} · tickets {}",
        crate::protocol::safe_text(&command_line),
        relative(&store, &log_path),
        if debug { "on" } else { "off" },
        if dry_run {
            "off (dry run)".to_string()
        } else {
            format!(
                "on, {} and above, at most {}",
                filing.min_level.word(),
                filing.budget
            )
        }
    );
    for note in &notes {
        eprintln!("{note}");
    }
    // A supervisor that interrupts `lu watch` alone must stop the whole application, so
    // without a terminal the app gets its own process group, which is signalled as one. On a
    // terminal the app stays in the foreground group (it may read the terminal) and Ctrl-C
    // already reaches every process in it.
    #[cfg(unix)]
    let own_group = !std::io::IsTerminal::is_terminal(&std::io::stdin());
    #[cfg(unix)]
    if own_group {
        command.process_group(0);
    }
    let mut child = match command.spawn() {
        Ok(c) => c,
        Err(error) => {
            return Report {
                code: 127,
                stdout: String::new(),
                stderr: format!("jev: could not start `{}`: {error}\n", options.rest[0]),
            };
        }
    };
    // Bounded: a reader waits when the queue is full, so a fast app is held back by its
    // pipes instead of growing memory.
    let (tx, mut rx) = tokio::sync::mpsc::channel::<(bool, Vec<u8>)>(64);
    let out = child
        .stdout
        .take()
        .map(|s| tokio::spawn(drain(s, false, tx.clone())));
    let err = child
        .stderr
        .take()
        .map(|s| tokio::spawn(drain(s, true, tx.clone())));
    drop(tx);
    let pid = child.id();
    let (kill_tx, kill_rx) = tokio::sync::oneshot::channel::<()>();
    let mut waiter = tokio::spawn(async move {
        tokio::select! {
            status = child.wait() => status,
            _ = kill_rx => {
                let _ = child.start_kill();
                child.wait().await
            }
        }
    });
    let mut kill_tx = Some(kill_tx);
    let mut exit: Option<std::process::ExitStatus> = None;
    let mut done = false;
    let mut exited_at: Option<tokio::time::Instant> = None;

    let mut triage = Triage::with_secrets(filing.known.clone());
    let mut found: Vec<(Incident, Filed)> = Vec::new();
    let mut tick = tokio::time::interval(std::time::Duration::from_secs(2));
    let mut last_line = std::time::Instant::now();
    let mut interrupted = false;
    // Output reaches the terminal as soon as it is read, prompts without a newline included;
    // complete lines are logged and triaged from one buffer per stream.
    let mut pending: [Vec<u8>; 2] = [Vec::new(), Vec::new()];
    // The pipes can close before the app exits; then only the app's exit and interrupts are
    // waited for, so Ctrl-C still stops it.
    let mut output_closed = false;
    loop {
        if output_closed && done {
            break;
        }
        tokio::select! {
            chunk = rx.recv(), if !output_closed => match chunk {
                Some((is_err, bytes)) => {
                    if is_err {
                        let mut e = std::io::stderr().lock();
                        let _ = e.write_all(&bytes).and_then(|_| e.flush());
                    } else {
                        let mut o = std::io::stdout().lock();
                        let _ = o.write_all(&bytes).and_then(|_| o.flush());
                    }
                    let buffer = &mut pending[usize::from(is_err)];
                    buffer.extend_from_slice(&bytes);
                    for line in complete_lines(buffer) {
                        record_line(&mut log, &mut triage, is_err, &line);
                    }
                    last_line = std::time::Instant::now();
                }
                None => output_closed = true,
            },
            _ = tick.tick() => {
                // An incident with nothing logged after it for two seconds is complete.
                if last_line.elapsed() >= std::time::Duration::from_secs(2) {
                    triage.flush_idle();
                }
                file_new(&mut triage, &mut filing, &mut found).await;
            }
            status = &mut waiter, if !done => {
                done = true;
                exit = status.ok().and_then(Result::ok);
                exited_at = Some(tokio::time::Instant::now());
            }
            // Descendants of an exited app can keep its pipes open; stop reading two
            // seconds after the app itself exits.
            _ = tokio::time::sleep_until(exited_at.unwrap_or_else(tokio::time::Instant::now) + std::time::Duration::from_secs(2)), if exited_at.is_some() => {
                break;
            }
            _ = tokio::signal::ctrl_c() => {
                let hard = interrupted;
                interrupted = true;
                eprintln!("jev: stopping the app{}…", if hard { " now" } else { "" });
                stop(pid, hard, &mut kill_tx);
                #[cfg(unix)]
                if own_group {
                    stop_group(pid, hard);
                }
            }
        }
    }
    for (index, buffer) in pending.iter().enumerate() {
        if !buffer.is_empty() {
            record_line(&mut log, &mut triage, index == 1, buffer);
        }
    }
    // Readers still blocked on a pipe a descendant holds open are stopped, not awaited.
    for handle in [out, err].into_iter().flatten() {
        if !handle.is_finished() {
            handle.abort();
        }
        let _ = handle.await;
    }
    let status = if done {
        exit
    } else {
        waiter.await.ok().and_then(Result::ok)
    };
    let code = status
        .and_then(|s| s.code())
        .unwrap_or(if interrupted { 130 } else { 1 });
    triage.finish();
    file_new(&mut triage, &mut filing, &mut found).await;
    // A crash with nothing logged as an error still gets an incident, with the log's tail.
    if code != 0 && !interrupted && !found.iter().any(|(i, _)| i.level >= Level::Error) {
        let message = format!("process exited with status {code}");
        let incident = Incident {
            level: Level::Error,
            fingerprint: jev::fingerprint(Level::Error, &format!("{source} {message}")),
            message,
            lines: triage.tail().to_vec(),
            line_number: triage.line_count().saturating_sub(triage.tail().len()) + 1,
            occurrences: 1,
        };
        let filed = filing.file(&incident).await;
        eprintln!("{}", describe(&filed, &incident));
        found.push((incident, filed));
    }
    let mut stderr = String::new();
    stderr.push_str(&summary(
        &found,
        triage.line_count(),
        &relative(&store, &log_path),
    ));
    if config.always {
        let swept = sweep_runtime(&store, dry_run).await;
        if !swept.is_empty() {
            stderr.push_str(&swept);
        }
    }
    Report {
        code,
        stdout: String::new(),
        stderr,
    }
}

/// Sends what `stream` writes, chunk by chunk as raw bytes, until it closes or fails.
async fn drain(
    mut stream: impl AsyncRead + Unpin,
    is_err: bool,
    tx: tokio::sync::mpsc::Sender<(bool, Vec<u8>)>,
) {
    let mut buffer = vec![0u8; 8192];
    loop {
        match stream.read(&mut buffer).await {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                if tx.send((is_err, buffer[..n].to_vec())).await.is_err() {
                    break;
                }
            }
        }
    }
}

/// A buffer longer than this without a newline (a progress bar, a binary blob) is cut into a
/// line of its own, so a stream with no newlines cannot grow without bound.
const MAX_PENDING: usize = 64 * 1024;

/// Takes every complete line out of `buffer`, without line endings; a carriage return alone
/// (progress output) ends a line too.
fn complete_lines(buffer: &mut Vec<u8>) -> Vec<Vec<u8>> {
    let mut lines = Vec::new();
    while let Some(end) = buffer.iter().position(|b| *b == b'\n' || *b == b'\r') {
        let mut line: Vec<u8> = buffer.drain(..=end).collect();
        line.pop();
        if line.is_empty() && end == 0 {
            continue;
        }
        lines.push(line);
    }
    if buffer.len() > MAX_PENDING {
        lines.push(std::mem::take(buffer));
    }
    lines
}

fn record_line(log: &mut std::fs::File, triage: &mut Triage, is_err: bool, line: &[u8]) {
    let _ = log
        .write_all(if is_err { b"E| " } else { b"O| " })
        .and_then(|_| log.write_all(line))
        .and_then(|_| log.write_all(b"\n"));
    triage.feed(&String::from_utf8_lossy(line));
}

/// Stops the app: SIGTERM first on Unix (SIGKILL on a second interrupt), else a kill.
fn stop(pid: Option<u32>, hard: bool, kill_tx: &mut Option<tokio::sync::oneshot::Sender<()>>) {
    #[cfg(unix)]
    if let Some(pid) = pid.and_then(|p| i32::try_from(p).ok()) {
        // SAFETY: signalling our own child by its id.
        unsafe {
            libc::kill(pid, if hard { libc::SIGKILL } else { libc::SIGTERM });
        }
        if !hard {
            return;
        }
    }
    let _ = pid;
    if let Some(tx) = kill_tx.take() {
        let _ = tx.send(());
    }
}

/// Signals the app's own process group (the app and everything it started).
#[cfg(unix)]
fn stop_group(pid: Option<u32>, hard: bool) {
    if let Some(pid) = pid.and_then(|p| i32::try_from(p).ok()) {
        // SAFETY: the group was created for this child (process_group(0)), so its id is the
        // child's pid and holds only the app's processes.
        unsafe {
            libc::kill(-pid, if hard { libc::SIGKILL } else { libc::SIGTERM });
        }
    }
}

/// A log path no other watch uses: the time, this process and a counter of the nanoseconds.
fn unique_log(store: &Store, source: &str) -> std::path::PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.subsec_nanos())
        .unwrap_or(0);
    store.logs().join(format!(
        "{}-{}-{}{:09}.log",
        jev::chrono_now().replace([':', '-'], ""),
        safe_name(source),
        std::process::id(),
        nanos
    ))
}

fn open_private(path: &Path) -> std::io::Result<std::fs::File> {
    let mut options = std::fs::OpenOptions::new();
    // Exclusive: every watch has its own log, so line numbers in tickets point at its lines.
    options.create_new(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.open(path)
}

async fn file_new(
    triage: &mut Triage,
    filing: &mut Filing<'_>,
    found: &mut Vec<(Incident, Filed)>,
) {
    for incident in triage.take() {
        let filed = filing.file(&incident).await;
        let repeat = found
            .iter()
            .any(|(i, _)| i.fingerprint == incident.fingerprint);
        if !repeat && !matches!(filed, Filed::Skipped("below the minimum level")) {
            eprintln!("{}", describe(&filed, &incident));
        }
        if !repeat {
            found.push((incident, filed));
        }
    }
}

fn summary(found: &[(Incident, Filed)], lines: usize, log: &str) -> String {
    let new = found
        .iter()
        .filter(|(_, f)| matches!(f, Filed::Ticket(_)))
        .count();
    let known = found
        .iter()
        .filter(|(_, f)| matches!(f, Filed::Known(_)))
        .count();
    let failed = found
        .iter()
        .filter(|(_, f)| matches!(f, Filed::Failed(_)))
        .count();
    let mut out = format!(
        "jev: {lines} lines · {} incidents · {new} new tickets · {known} already ticketed{} · log {log}\n",
        found.len(),
        if failed > 0 { format!(" · {failed} could not be filed") } else { String::new() }
    );
    if new > 0 {
        out.push_str("jev: see them with `lu tickets query --label jev`.\n");
    }
    out
}

/// Triage the runtime's own log (Luuna's private `runtime.log`) from the saved cursor.
async fn sweep_runtime(store: &Store, dry_run: bool) -> String {
    let Ok(dir) = crate::setup::directory() else {
        return String::new();
    };
    let path = dir.join("runtime.log");
    let Ok(text) = std::fs::read(&path) else {
        return String::new();
    };
    let state = store.state();
    let key = path.display().to_string();
    let mut offset = state["cursors"][key.as_str()].as_u64().unwrap_or(0) as usize;
    if offset > text.len() {
        offset = 0; // rotated or truncated
    }
    let fresh = String::from_utf8_lossy(&text[offset..]).to_string();
    let config = store.config();
    let mut triage = Triage::with_secrets(secret_env());
    for line in fresh.lines() {
        triage.feed(line);
    }
    triage.finish();
    let mut filing = Filing {
        store,
        state,
        source: "luuna runtime".into(),
        command: "lu (the Luuna runtime)".into(),
        log: "the Luuna runtime log (private settings folder, runtime.log)".into(),
        known: secret_env(),
        min_level: config.min_level,
        budget: config.max_tickets,
        dry_run: dry_run || !missions_ready(store),
        labels: "jev,luuna-runtime".into(),
        filed: 0,
    };
    let mut found = Vec::new();
    for incident in triage.take() {
        let filed = filing.file(&incident).await;
        found.push((incident, filed));
    }
    // A dry run previews: neither the cursor nor the incident counts move, so the next real
    // sweep still files what it showed.
    // An incident that could not be filed (a failure, the ticket budget) keeps the cursor
    // where it was, so the next sweep reads those lines again and retries it.
    let unfiled = found.iter().any(|(_, filed)| {
        matches!(
            filed,
            Filed::Failed(_) | Filed::Skipped("ticket budget for this run is spent")
        )
    });
    if !filing.dry_run && !unfiled {
        let _ = store.update(|state| {
            if !state["cursors"].is_object() {
                state["cursors"] = json!({});
            }
            state["cursors"][key.as_str()] = json!(text.len());
        });
    }
    if found.is_empty() {
        return format!(
            "jev: Luuna's runtime log: nothing new since the last sweep ({} lines read).\n",
            triage.line_count()
        );
    }
    let mut out = String::new();
    for (incident, filed) in &found {
        out.push_str(&describe(filed, incident));
        out.push('\n');
    }
    out.push_str(&format!(
        "jev: Luuna's runtime log: {} incidents in {} new lines.\n",
        found.len(),
        triage.line_count()
    ));
    out
}

fn read_log(path: &str) -> Result<String, String> {
    if path == "-" {
        let mut text = String::new();
        std::io::Read::read_to_string(&mut std::io::stdin(), &mut text)
            .map_err(|e| e.to_string())?;
        Ok(text)
    } else {
        std::fs::read(path)
            .map(|b| String::from_utf8_lossy(&b).to_string())
            .map_err(|e| format!("cannot read {path}: {e}"))
    }
}

fn strip_stream_prefix(line: &str) -> &str {
    line.strip_prefix("O| ")
        .or_else(|| line.strip_prefix("E| "))
        .unwrap_or(line)
}

/// `lu jev …`
pub async fn jev_main(args: &[String], program: &str) -> Report {
    let ok = |stdout: String| Report {
        code: 0,
        stdout,
        stderr: String::new(),
    };
    let fail = |code: i32, message: String| Report {
        code,
        stdout: String::new(),
        stderr: format!("{message}\n"),
    };
    let Some(verb) = args.first().map(String::as_str) else {
        return ok(jev_help(program));
    };
    if matches!(verb, "--help" | "-h" | "help") {
        return ok(jev_help(program));
    }
    let rest = &args[1..];
    let options = match parse(rest, false) {
        Ok(o) => o,
        Err(message) => return fail(2, format!("{message}\n\n{}", jev_help(program))),
    };
    let store = match store_here() {
        Ok(s) => s,
        Err(message) => return fail(1, message),
    };
    match verb {
        "status" => {
            let config = store.config();
            let state = store.state();
            let mut out = format!(
                "jev in {}\nAlways on: {} · minimum level: {} · at most {} tickets per run\n",
                store.root.display(),
                if config.always {
                    "yes (watch turns on debug logs; Luuna's runtime log is swept after each watch)"
                } else {
                    "no"
                },
                config.min_level.word(),
                config.max_tickets
            );
            let incidents = state["incidents"].as_object().cloned().unwrap_or_default();
            if incidents.is_empty() {
                out.push_str("No incidents yet. Run your app with `lu watch -- <command>`.\n");
            } else {
                let mut rows: Vec<(&String, &Value)> = incidents.iter().collect();
                rows.sort_by(|a, b| b.1["last_seen"].as_str().cmp(&a.1["last_seen"].as_str()));
                out.push_str(&format!("{} incidents, newest first:\n", rows.len()));
                for (fp, incident) in rows {
                    out.push_str(&format!(
                        "  {:<12} {:>5}×  {:<8} {}  {}\n",
                        incident["ticket"].as_str().unwrap_or("(no ticket)"),
                        incident["count"].as_u64().unwrap_or(1),
                        incident["level"].as_str().unwrap_or(""),
                        &fp[..8.min(fp.len())],
                        crate::protocol::safe_text(incident["title"].as_str().unwrap_or(""))
                    ));
                }
            }
            let logs = std::fs::read_dir(store.logs())
                .map(|d| d.count())
                .unwrap_or(0);
            out.push_str(&format!(
                "Logs kept: {logs} in .luuna/jev/logs/ (private, not committed)\n"
            ));
            ok(out)
        }
        "always" => {
            let mut config = store.config();
            match options.rest.first().map(String::as_str) {
                Some("on") => config.always = true,
                Some("off") => config.always = false,
                None => {}
                Some(other) => return fail(2, format!("always takes on or off, not {other}")),
            }
            if let Some(level) = options.min_level {
                config.min_level = level;
            }
            if let Some(n) = options.max_tickets {
                config.max_tickets = n;
            }
            if let Err(error) = store.save_config(&config) {
                return fail(
                    1,
                    format!("jev: cannot save .luuna/jev/config.json: {error}"),
                );
            }
            ok(format!(
                "jev always-on is {}. Minimum level {}, at most {} tickets per run.\n{}",
                if config.always { "on" } else { "off" },
                config.min_level.word(),
                config.max_tickets,
                if config.always {
                    "`lu watch` now turns on the app's debug logging, and Luuna's own runtime log is swept for warnings and errors after each watch (`lu jev sweep` any time).\n"
                } else {
                    ""
                }
            ))
        }
        "scan" | "brief" => {
            let Some(path) = options.rest.first() else {
                return fail(2, format!("{verb} needs a log file (or - for stdin)"));
            };
            let text = match read_log(path) {
                Ok(t) => t,
                Err(message) => return fail(1, format!("jev: {message}")),
            };
            let mut triage = Triage::with_secrets(secret_env());
            for line in text.lines() {
                triage.feed(strip_stream_prefix(line));
            }
            triage.finish();
            let incidents = triage.take();
            let source = options.name.clone().unwrap_or_else(|| {
                Path::new(path)
                    .file_stem()
                    .map(|s| s.to_string_lossy().to_string())
                    .unwrap_or_else(|| "log".into())
            });
            let state = store.state();
            if verb == "brief" {
                let tickets: BTreeMap<String, String> = state["incidents"]
                    .as_object()
                    .map(|m| {
                        m.iter()
                            .filter_map(|(k, v)| {
                                v["ticket"].as_str().map(|t| (k.clone(), t.to_string()))
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                return ok(jev::brief(&source, &incidents, &secret_env(), &tickets));
            }
            let config = store.config();
            let dry_run = options.dry_run || !missions_ready(&store);
            let mut filing = Filing {
                store: &store,
                state,
                source,
                command: format!("lu jev scan {path}"),
                log: path.clone(),
                known: secret_env(),
                min_level: options.min_level.unwrap_or(config.min_level),
                budget: options.max_tickets.unwrap_or(config.max_tickets),
                dry_run,
                labels: "jev,from-logs".into(),
                filed: 0,
            };
            let mut found = Vec::new();
            let mut out = String::new();
            for incident in incidents {
                let filed = filing.file(&incident).await;
                if !matches!(filed, Filed::Skipped("below the minimum level")) {
                    out.push_str(&describe(&filed, &incident));
                    out.push('\n');
                }
                found.push((incident, filed));
            }
            out.push_str(&summary(&found, triage.line_count(), path));
            ok(out)
        }
        "sweep" => {
            let text = sweep_runtime(&store, options.dry_run).await;
            ok(if text.is_empty() {
                "jev: Luuna's runtime log was not found (it is written when `lu` starts the runtime).\n".into()
            } else {
                text
            })
        }
        other => fail(
            2,
            format!("Unknown jev command {other}.\n\n{}", jev_help(program)),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn strings(args: &[&str]) -> Vec<String> {
        args.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn the_command_starts_at_the_first_word_that_is_not_an_option() {
        let o = parse(
            &strings(&["--name", "api", "npm", "run", "dev", "--port", "3"]),
            true,
        )
        .unwrap();
        assert_eq!(o.name.as_deref(), Some("api"));
        assert_eq!(o.rest, strings(&["npm", "run", "dev", "--port", "3"]));
        let o = parse(
            &strings(&["--dry-run", "--", "cargo", "run", "--", "--x"]),
            true,
        )
        .unwrap();
        assert!(o.dry_run);
        assert_eq!(o.rest, strings(&["cargo", "run", "--", "--x"]));
        assert!(parse(&strings(&["--min-level", "loud", "x"]), true).is_err());
        assert!(parse(&strings(&["--bogus", "x"]), true).is_err());
        let o = parse(&strings(&["on", "--min-level", "error"]), false).unwrap();
        assert_eq!(o.rest, strings(&["on"]));
        assert_eq!(o.min_level, Some(Level::Error));
    }

    #[test]
    fn lines_are_cut_at_newlines_and_carriage_returns_and_partials_wait() {
        let mut buffer = b"one\r\ntwo\rthree\npartial".to_vec();
        let lines = complete_lines(&mut buffer);
        assert_eq!(
            lines,
            vec![b"one".to_vec(), b"two".to_vec(), b"three".to_vec()]
        );
        assert_eq!(buffer, b"partial");
        let mut long = vec![b'x'; MAX_PENDING + 1];
        assert_eq!(complete_lines(&mut long).len(), 1);
        assert!(long.is_empty());
    }

    #[test]
    fn log_names_are_safe_file_names() {
        assert_eq!(safe_name("../../etc/passwd"), "etc-passwd");
        assert_eq!(safe_name(""), "app");
        assert_eq!(strip_stream_prefix("E| boom"), "boom");
    }
}
