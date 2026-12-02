//! `lu memory setup claude`: the one `lu prime` session-start hook that `lu tickets setup claude`
//! installs too (ADR 0086), and Atlas' own PreToolUse `lu memory hook`.
use super::onboard::section as hooks_of;
use crate::{
    actions::record::{message, text},
    json::{Object, Value},
    records, Result,
};
use std::path::Path;
const SESSION_START: &str = "SessionStart";
const SPECS: [(&str, &str, &str); 2] = [
    (SESSION_START, "", hooks_of::PRIME_COMMAND),
    (
        "PreToolUse",
        "Read|Edit|Write|MultiEdit|NotebookEdit|Bash",
        "lu memory hook",
    ),
];
fn group(matcher: &str, command: &str) -> Value {
    let mut handler = Object::new();
    handler.insert("type", "command");
    handler.insert("command", command);
    handler.remember_order(["type", "command"]);
    let mut group = Object::new();
    group.insert("matcher", matcher);
    group.insert("hooks", Value::Array(vec![Value::Object(handler)]));
    group.remember_order(["matcher", "hooks"]);
    Value::Object(group)
}
fn command(v: &Value) -> String {
    text(records::obj(Some(v)).get("command"))
}
/// An Atlas handler: `prime` or `hook` of `lu memory` or a name earlier installs used.
fn handler(v: &Value) -> bool {
    let command = command(v);
    hooks_of::memory_prime(&command) || hooks_of::memory_hook(&command)
}
/// Any session-start prime hook, either component's or the shared `lu prime`.
fn prime(v: &Value) -> bool {
    hooks_of::prime_hook(&command(v))
}
/// The handlers an event's spec replaces: every prime hook at session start, Atlas' own elsewhere.
fn recogniser(event: &str) -> fn(&Value) -> bool {
    if event == SESSION_START {
        prime
    } else {
        handler
    }
}
fn groups(hooks: &Object, event: &str) -> Result<Vec<Value>> {
    match hooks.get(event) {
        None => Ok(Vec::new()),
        Some(Value::Array(a)) => Ok(a.clone()),
        _ => Err(message(format!(
            "`hooks.{event}` in Claude settings is not an array; nothing was written"
        ))),
    }
}
fn hooks(settings: &Object) -> Result<Object> {
    match settings.get("hooks") {
        None => Ok(Object::new()),
        Some(Value::Object(o)) => Ok(o.clone()),
        _ => Err(message(
            "`hooks` in Claude settings is not an object; nothing was written",
        )),
    }
}
fn read(path: &Path) -> Result<Option<Object>> {
    if !path.exists() {
        return Ok(None);
    }
    let bytes = std::fs::read(path).unwrap_or_default();
    let raw = String::from_utf8_lossy(&bytes);
    if raw.trim().is_empty() {
        return Ok(Some(Object::new()));
    }
    let value = super::json_input::parse(&bytes).map_err(|e| {
        message(format!(
            "Failed to parse Claude settings at {}: {e}",
            path.display()
        ))
    })?;
    match value {
        Value::Object(ref o) => Ok(Some(o.clone())),
        _ => Err(message(format!(
            "Claude settings at {} is not a JSON object",
            path.display()
        ))),
    }
}
fn installed(groups: &[Value], event: &str, matcher: &str, command: &str) -> bool {
    let ours: Vec<_> = groups
        .iter()
        .filter(|g| {
            records::any_list(records::obj(Some(g)).get("hooks"))
                .iter()
                .any(recogniser(event))
        })
        .collect();
    ours.len() == 1 && records::go_deep_equal(ours[0], &group(matcher, command))
}
/// Returns the compatibility result and prospective write. No file is written here.
pub(super) fn prepare(cwd: &Path, action: &str) -> Result<(bool, String, Option<String>)> {
    let path = cwd.join(".claude/settings.json");
    let settings = read(&path)?;
    if action == "check" {
        let Some(settings) = settings else {
            return Ok((false, "Claude settings.json not found.".into(), None));
        };
        let hooks = hooks(&settings)?;
        let mut missing = Vec::new();
        for (event, matcher, command) in SPECS {
            if !installed(&groups(&hooks, event)?, event, matcher, command) {
                missing.push(event)
            }
        }
        return Ok(if missing.is_empty() {
            (true, "Claude hooks are installed and correct.".into(), None)
        } else {
            (
                false,
                format!("Missing hooks for: {}.", missing.join(", ")),
                None,
            )
        });
    }
    if settings.is_none() && action == "remove" {
        return Ok((
            true,
            "Claude settings.json not found; nothing to remove.".into(),
            None,
        ));
    }
    let mut settings = settings.unwrap_or_default();
    let mut hooks = hooks(&settings)?;
    let mut order: Vec<String> = hooks.keys().map(str::to_owned).collect();
    let events: Vec<String> = if action == "remove" {
        order.clone()
    } else {
        SPECS.iter().map(|s| s.0.to_owned()).collect()
    };
    // `lu prime` serves Missions too: --remove keeps it while `lu tickets guard` is installed.
    let guard = hooks.iter().any(|(_, groups)| {
        records::any_list(Some(groups)).iter().any(|g| {
            records::any_list(records::obj(Some(g)).get("hooks"))
                .iter()
                .any(|h| hooks_of::tickets_guard(&command(h)))
        })
    });
    let mut changed = false;
    for event in events {
        let old = groups(&hooks, &event)?;
        let spec = SPECS.iter().find(|s| s.0 == event);
        if action != "remove" && spec.is_some_and(|s| installed(&old, s.0, s.1, s.2)) {
            continue;
        }
        let drop = |h: &Value| {
            if action == "remove" {
                handler(h) || (!guard && hooks_of::lu_prime(&command(h)))
            } else {
                recogniser(&event)(h)
            }
        };
        let mut updated = Vec::new();
        for g in &old {
            let o = records::obj(Some(g));
            let handlers = records::any_list(o.get("hooks"));
            let kept: Vec<_> = handlers.iter().filter(|h| !drop(h)).cloned().collect();
            for removed in handlers.iter().filter(|h| drop(h)) {
                let removed = records::obj(Some(removed));
                if removed.keys().any(|k| k != "type" && k != "command") {
                    return Err(message("Refusing to discard extra fields from an Atlas hook handler; nothing was written."));
                }
            }
            if kept.len() == handlers.len() {
                updated.push(g.clone())
            } else if !kept.is_empty() {
                let mut next = o.clone();
                next.insert_unordered("hooks", Value::Array(kept));
                updated.push(Value::Object(next))
            } else {
                if o.keys().any(|k| k != "matcher" && k != "hooks") {
                    return Err(message("Refusing to discard extra fields from a Claude hook group while replacing its Atlas handlers; nothing was written."));
                }
                for h in handlers {
                    let h = records::obj(Some(h));
                    if h.keys().any(|k| k != "type" && k != "command") {
                        return Err(message("Refusing to discard extra fields from an Atlas hook handler; nothing was written."));
                    }
                }
            }
        }
        if action != "remove" {
            if let Some(s) = spec {
                updated.push(group(s.1, s.2))
            }
        }
        if records::go_deep_equal(&Value::Array(old), &Value::Array(updated.clone())) {
            continue;
        }
        changed = true;
        if updated.is_empty() {
            hooks.remove(&event);
        } else {
            hooks.insert_unordered(&event, Value::Array(updated));
            if !order.contains(&event) {
                order.push(event)
            }
        }
    }
    hooks.remember_order(order.iter().map(String::as_str));
    let next = if changed {
        if hooks.is_empty() {
            settings.remove("hooks");
        } else {
            settings.insert_unordered("hooks", hooks);
        }
        {
            super::json_rewrite::check(&path, &settings)?;
            Some(crate::CommandOutput::json(&Value::Object(settings)).stdout)
        }
    } else {
        None
    };
    let text = if action == "remove" {
        if changed {
            "Removed lu memory hooks from Claude settings."
        } else {
            "No lu memory hooks found in Claude settings."
        }
    } else if changed {
        "Installed Claude hooks: SessionStart `lu prime`, PreToolUse `lu memory hook` (file-anchored records + .luuna/atlas/expertise guard)."
    } else {
        "Claude hooks already installed."
    };
    Ok((true, text.into(), next))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    const ATLAS: &str = r#"{"matcher":"Read|Edit|Write|MultiEdit|NotebookEdit|Bash","hooks":[{"type":"command","command":"lu memory hook"}]}"#;
    const GUARD: &str = r#"{"hooks":[{"command":"lu tickets guard","type":"command"}],"matcher":"Write|Edit|MultiEdit|NotebookEdit"}"#;
    const PRIME: &str = r#"{"matcher":"","hooks":[{"type":"command","command":"lu prime"}]}"#;

    fn settings(dir: &Path, raw: &str) -> std::path::PathBuf {
        let path = dir.join(".claude/settings.json");
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, raw).unwrap();
        path
    }
    fn value(raw: &str) -> Value {
        crate::json::parse(raw).unwrap()
    }
    /// The groups of one event in a settings text.
    fn event(raw: &str, name: &str) -> Vec<Value> {
        let settings = value(raw);
        let hooks = records::obj(Some(&settings)).get("hooks").cloned();
        records::any_list(records::obj(hooks.as_ref()).get(name)).to_vec()
    }
    fn same(a: &[Value], b: &[Value]) -> bool {
        records::go_deep_equal(&Value::Array(a.to_vec()), &Value::Array(b.to_vec()))
    }

    #[test]
    fn install_writes_one_lu_prime_hook() {
        let dir = tempfile::tempdir().unwrap();
        let path = settings(
            dir.path(),
            r#"{"hooks":{"SessionStart":[{"matcher":"","hooks":[{"type":"command","command":"lu memory prime"}]},{"hooks":[{"type":"command","command":"lu tickets prime --compact"},{"type":"command","command":"echo keep"}]}]}}"#,
        );
        let (ok, text, next) = prepare(dir.path(), "install").unwrap();
        assert!(ok);
        assert!(text.contains("SessionStart `lu prime`"), "{text}");
        let next = next.unwrap();
        assert!(same(
            &event(&next, "SessionStart"),
            &[
                value(r#"{"hooks":[{"type":"command","command":"echo keep"}]}"#),
                value(PRIME)
            ]
        ));
        assert!(same(&event(&next, "PreToolUse"), &[value(ATLAS)]));
        fs::write(&path, &next).unwrap();
        let (ok, text, next) = prepare(dir.path(), "install").unwrap();
        assert!(ok && next.is_none(), "{text}");
        assert_eq!(text, "Claude hooks already installed.");
    }

    #[test]
    fn a_group_written_by_tickets_setup_is_accepted() {
        let dir = tempfile::tempdir().unwrap();
        settings(
            dir.path(),
            &format!(
                r#"{{"hooks":{{"PreToolUse":[{GUARD},{ATLAS}],"SessionStart":[{{"hooks":[{{"command":"lu prime","type":"command"}}],"matcher":""}}]}}}}"#
            ),
        );
        let (ok, _, next) = prepare(dir.path(), "install").unwrap();
        assert!(ok && next.is_none());
        let (ok, text, _) = prepare(dir.path(), "check").unwrap();
        assert!(ok, "{text}");
    }

    #[test]
    fn check_requires_lu_prime() {
        let dir = tempfile::tempdir().unwrap();
        settings(
            dir.path(),
            &format!(
                r#"{{"hooks":{{"SessionStart":[{{"matcher":"","hooks":[{{"type":"command","command":"lu memory prime"}}]}}],"PreToolUse":[{ATLAS}]}}}}"#
            ),
        );
        let (ok, text, _) = prepare(dir.path(), "check").unwrap();
        assert!(!ok);
        assert_eq!(text, "Missing hooks for: SessionStart.");
        settings(
            dir.path(),
            &format!(r#"{{"hooks":{{"SessionStart":[{PRIME}],"PreToolUse":[{ATLAS}]}}}}"#),
        );
        let (ok, text, _) = prepare(dir.path(), "check").unwrap();
        assert!(ok, "{text}");
        // Two prime hooks are one too many.
        settings(
            dir.path(),
            &format!(
                r#"{{"hooks":{{"SessionStart":[{PRIME},{{"hooks":[{{"type":"command","command":"lu tickets prime --compact"}}]}}],"PreToolUse":[{ATLAS}]}}}}"#
            ),
        );
        assert!(!prepare(dir.path(), "check").unwrap().0);
    }

    #[test]
    fn remove_keeps_lu_prime_while_the_tickets_guard_is_installed() {
        let dir = tempfile::tempdir().unwrap();
        settings(
            dir.path(),
            &format!(r#"{{"hooks":{{"SessionStart":[{PRIME}],"PreToolUse":[{GUARD},{ATLAS}]}}}}"#),
        );
        let (ok, _, next) = prepare(dir.path(), "remove").unwrap();
        assert!(ok);
        let next = next.unwrap();
        assert!(same(&event(&next, "SessionStart"), &[value(PRIME)]));
        assert!(same(&event(&next, "PreToolUse"), &[value(GUARD)]));
        // Without the guard, `lu prime` goes with Atlas' own hooks.
        settings(
            dir.path(),
            &format!(r#"{{"hooks":{{"SessionStart":[{PRIME}],"PreToolUse":[{ATLAS}]}}}}"#),
        );
        let next = prepare(dir.path(), "remove").unwrap().2.unwrap();
        assert!(same(&event(&next, "SessionStart"), &[]));
        assert!(same(&event(&next, "PreToolUse"), &[]));
    }
}
