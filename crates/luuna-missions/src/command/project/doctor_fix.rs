//! Plan every Go fix first; refuse silent loss before the first side effect.
use super::{
    doctor::{self, Check, Line, Object},
    lossy,
    template_record::{array as raw_array, string_end},
};
use crate::{
    command::Failure,
    config,
    error::Error,
    json::{self, Value as V},
    store::{DataFile, Store},
};
use std::{
    collections::{HashMap, HashSet},
    fs,
    io::Write,
    path::{Path, PathBuf},
};
/// One object per id, at the position of the id's first line, holding the
/// record with the newest `updatedAt` (see [`doctor::replaces`]; a tie goes to
/// the later line). The notes say, for each repeated id, which line was kept.
fn dedup(lines: &[Line]) -> (Vec<Object>, usize, Vec<String>) {
    let mut result: Vec<Object> = Vec::new();
    // Per kept object: the line it came from and every line that held its id.
    let mut origin: Vec<(usize, Vec<usize>)> = Vec::new();
    let mut positions: HashMap<&str, usize> = HashMap::new();
    let mut parsed = 0;
    for line in lines {
        if line.error.is_some() {
            continue;
        }
        parsed += 1;
        let Some(object) = doctor::object(line.parsed.as_ref()) else {
            continue;
        };
        let Some(id) = doctor::text(object.get("id")) else {
            continue;
        };
        if let Some(&i) = positions.get(id) {
            origin[i].1.push(line.number);
            if doctor::replaces(
                string(object.get("updatedAt")),
                string(result[i].get("updatedAt")),
            ) {
                result[i] = object.clone();
                origin[i].0 = line.number;
            }
        } else {
            positions.insert(id, result.len());
            result.push(object.clone());
            origin.push((line.number, vec![line.number]));
        }
    }
    let notes = result
        .iter()
        .zip(&origin)
        .filter(|(_, (_, all))| all.len() > 1)
        .map(|(object, (kept, all))| {
            let dropped = all
                .iter()
                .filter(|n| *n != kept)
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(", ");
            let stamp = string(object.get("updatedAt"));
            let why = if stamp.is_empty() {
                "no updatedAt, so the later line".to_owned()
            } else {
                format!("newest updatedAt {stamp}")
            };
            format!(
                "kept line {kept} of \"{}\" ({why}), dropped line(s) {dropped}",
                string(object.get("id"))
            )
        })
        .collect();
    (result, parsed, notes)
}
/// Records are written in the canonical order of ADR 0104 that every
/// Missions writer uses (`json::canonical_object`): known keys in struct
/// order, then the others sorted, template steps included. One serialization
/// for every writer lets a Git union merge collapse identical records.
fn objects_bytes(objects: &[Object], tickets: bool) -> Result<Vec<u8>, Failure> {
    let encode_error = |message: String| -> Failure { Error::Encode { message }.into() };
    let mut out = Vec::new();
    for object in objects {
        let mut line = Vec::new();
        json::encode_map(&mut line, object, true).map_err(|e| encode_error(e.to_string()))?;
        let line = if tickets {
            json::canonical_object(&line, &crate::model::KNOWN_KEYS)
                .map_err(|e| encode_error(e.to_string()))?
        } else {
            super::template_record::canonical_template_line(&line)
                .map_err(|e| encode_error(e.to_string()))?
        };
        out.extend_from_slice(&line);
        out.push(b'\n');
    }
    Ok(out)
}
fn string(value: Option<&V>) -> &str {
    doctor::text(value).unwrap_or_default()
}
fn array_owned(value: Option<&V>) -> Vec<V> {
    doctor::array(value).unwrap_or_default().to_vec()
}
fn mutate(objects: &mut [Object], name: &str, loss_hints: &mut Vec<(String, String)>) -> bool {
    let mut changed = false;
    match name {
        "referential-integrity" => {
            let ids = objects
                .iter()
                .filter_map(|o| doctor::text(o.get("id")))
                .map(str::to_owned)
                .collect::<HashSet<_>>();
            for o in objects {
                for field in ["blockedBy", "blocks"] {
                    if let Some(V::Array(values)) = o.get(field) {
                        let kept = values
                            .iter()
                            .filter_map(|v| doctor::text(Some(v)))
                            .filter(|s| ids.contains(*s))
                            .map(|s| V::String(s.into()))
                            .collect::<Vec<_>>();
                        if kept.len() != values.len() {
                            changed = true;
                        }
                        if kept.is_empty() {
                            o.remove(field);
                        } else {
                            o.insert(field.into(), V::Array(kept));
                        }
                    }
                }
            }
        }
        "bidirectional-consistency" => {
            let by_id = objects
                .iter()
                .enumerate()
                .filter_map(|(i, o)| doctor::text(o.get("id")).map(|id| (id.to_owned(), i)))
                .collect::<HashMap<_, _>>();
            for i in 0..objects.len() {
                let id = string(objects[i].get("id")).to_owned();
                for (field, back) in [("blockedBy", "blocks"), ("blocks", "blockedBy")] {
                    let refs = array_owned(objects[i].get(field));
                    for value in refs {
                        let reference = string(Some(&value));
                        if let Some(&j) = by_id.get(reference) {
                            let mut list = array_owned(objects[j].get(back));
                            if !list.iter().any(|v| doctor::text(Some(v)) == Some(&id)) {
                                if objects[j]
                                    .get(back)
                                    .is_some_and(|v| !matches!(v, V::Array(_) | V::Null))
                                {
                                    loss_hints.push((
                                        string(objects[j].get("id")).to_owned(),
                                        back.into(),
                                    ));
                                }
                                list.push(V::String(id.clone()));
                                objects[j].insert(back.into(), V::Array(list));
                                changed = true;
                            }
                        }
                    }
                }
            }
        }
        "label-schema" => {
            for o in objects {
                if let Some(value) = o.get("labels") {
                    if let V::Array(values) = value {
                        let kept = values
                            .iter()
                            .filter_map(|v| doctor::text(Some(v)))
                            .filter(|s| !s.trim().is_empty())
                            .map(|s| V::String(s.into()))
                            .collect::<Vec<_>>();
                        if kept.len() != values.len() {
                            if kept.is_empty() {
                                o.remove("labels");
                            } else {
                                o.insert("labels".into(), V::Array(kept));
                            }
                            changed = true;
                        }
                    } else {
                        o.remove("labels");
                        changed = true;
                    }
                }
            }
        }
        "extensions-schema" => {
            for o in objects {
                if o.get("extensions")
                    .is_some_and(|v| !matches!(v, V::Object(_)))
                {
                    o.remove("extensions");
                    changed = true;
                }
            }
        }
        "closed-fields-consistency" => {
            for o in objects {
                if string(o.get("status")) != "closed" {
                    if o.remove("closedAt").is_some() {
                        changed = true;
                    }
                    if o.remove("closeReason").is_some() {
                        changed = true;
                    }
                } else if !doctor::truthy(o.get("closedAt")) {
                    if let Some(v) = o.get("updatedAt") {
                        o.insert("closedAt".into(), v.clone());
                    } else {
                        o.remove("closedAt");
                    }
                    changed = true;
                }
            }
        }
        _ => {}
    }
    changed
}
fn label(name: &str) -> &str {
    match name {
        "referential-integrity" => "Removed dangling dependency references",
        "bidirectional-consistency" => "Added missing bidirectional dependency links",
        "label-schema" => "Cleaned up invalid label entries",
        "extensions-schema" => "Dropped malformed extensions fields",
        "closed-fields-consistency" => "Repaired status/close-metadata mismatches",
        _ => "",
    }
}
// Operations retain Go's order, including no-op lock acquisitions. A stale
// lock is inspected when its Go fix runs, after any earlier lock admission.
enum Operation {
    File {
        kind: DataFile,
        before: Option<Vec<u8>>,
        after: Option<Vec<u8>>,
        fixed: Option<String>,
    },
    Locks,
    Attributes {
        path: PathBuf,
        before: Option<Vec<u8>>,
        after: Vec<u8>,
        fixed: String,
    },
}
fn value_end(raw: &[u8], start: usize) -> usize {
    if raw[start] == b'"' {
        return string_end(raw, start);
    }
    if matches!(raw[start], b'{' | b'[') {
        let (mut i, mut depth) = (start, 0usize);
        while i < raw.len() {
            match raw[i] {
                b'"' => {
                    i = string_end(raw, i);
                    continue;
                }
                b'{' | b'[' => depth += 1,
                b'}' | b']' => {
                    depth -= 1;
                    if depth == 0 {
                        return i + 1;
                    }
                }
                _ => {}
            }
            i += 1;
        }
        return raw.len();
    }
    let mut i = start;
    while i < raw.len() && !matches!(raw[i], b',' | b'}' | b']' | b' ' | b'\n' | b'\r' | b'\t') {
        i += 1;
    }
    i
}
fn ws(raw: &[u8], mut i: usize) -> usize {
    while i < raw.len() && matches!(raw[i], b' ' | b'\n' | b'\r' | b'\t') {
        i += 1;
    }
    i
}
fn pairs(raw: &[u8]) -> Vec<(&[u8], &[u8])> {
    let mut out = Vec::new();
    let mut i = ws(raw, 1);
    while i < raw.len() && raw[i] != b'}' {
        let end = string_end(raw, i);
        let key = &raw[i..end];
        i = ws(raw, end) + 1;
        i = ws(raw, i);
        let end = value_end(raw, i);
        out.push((key, &raw[i..end]));
        i = ws(raw, end);
        if raw.get(i) == Some(&b',') {
            i = ws(raw, i + 1);
        } else {
            break;
        }
    }
    out
}
fn decimal(text: &str) -> Option<(bool, String, i64)> {
    let (negative, text) = text.strip_prefix('-').map_or((false, text), |s| (true, s));
    let (base, exponent) = match text.find(['e', 'E']) {
        Some(i) => (&text[..i], text[i + 1..].parse::<i64>().ok()?),
        None => (text, 0),
    };
    let fraction = base.find('.').map_or(0, |i| base.len() - i - 1);
    let mut digits = base.replace('.', "").trim_start_matches('0').to_owned();
    if digits.is_empty() {
        return Some((false, "0".into(), 0));
    }
    let mut exponent = exponent.checked_sub(fraction as i64)?;
    while digits.ends_with('0') {
        digits.pop();
        exponent = exponent.checked_add(1)?;
    }
    Some((negative, digits, exponent))
}
/// Category order on a line: number, repeated key, then invalid string.
fn raw_problem(raw: &[u8]) -> Option<String> {
    let (mut number, mut repeated, mut invalid) = (None, None, None);
    let mut stack = vec![(raw, String::new())];
    while let Some((value, path)) = stack.pop() {
        match value.first() {
            Some(b'{') => {
                let entries = pairs(value);
                let mut keys = HashSet::new();
                let mut pending = Vec::new();
                for (key, value) in entries {
                    let decoded = json::unquote(key);
                    let child = if path.is_empty() {
                        decoded.clone()
                    } else {
                        format!("{path}.{decoded}")
                    };
                    if !keys.insert(decoded.clone()) && repeated.is_none() {
                        repeated = Some(format!("repeats the key \"{decoded}\""));
                    }
                    if invalid.is_none() {
                        if let Some(why) = lossy::string_problem(key) {
                            invalid = Some(format!(
                                "holds {why} at {child}, which the Go tool would write as U+FFFD"
                            ));
                        }
                    }
                    pending.push((value, child));
                }
                stack.extend(pending.into_iter().rev());
            }
            Some(b'[') => {
                if let Some(items) = raw_array(value) {
                    for (i, v) in items.into_iter().enumerate().rev() {
                        stack.push((v, format!("{path}.{i}")));
                    }
                }
            }
            Some(b'"') => {
                if invalid.is_none() {
                    if let Some(why) = lossy::string_problem(value) {
                        invalid = Some(format!(
                            "holds {why} at {path}, which the Go tool would write as U+FFFD"
                        ));
                    }
                }
            }
            Some(b'-' | b'0'..=b'9') => {
                if number.is_none() {
                    if let Ok(V::Number(n)) = V::decode(value) {
                        if let Ok(encoded) = json::format_float(n) {
                            let source = std::str::from_utf8(value).unwrap();
                            if decimal(source) != decimal(&encoded) {
                                number=Some(format!("holds the number {source}, which the Go tool would write as {encoded}"));
                            }
                        }
                    }
                }
            }
            _ => {}
        }
    }
    number.or(repeated).or(invalid)
}
fn guard(path: &Path, bytes: &[u8], loss_hints: &[(String, String)]) -> Result<(), Failure> {
    let rows = doctor::lines(bytes);
    let kept = doctor::winners(&rows);
    for line in rows {
        if line.error.is_some() {
            continue;
        }
        if let Some(id) = doctor::text(doctor::field(line.parsed.as_ref(), "id")) {
            if kept[id] != line.number {
                continue;
            }
        }
        let why = if doctor::object(line.parsed.as_ref()).is_none() {
            Some("is not a JSON object".into())
        } else if doctor::text(doctor::field(line.parsed.as_ref(), "id")).is_none() {
            Some("has no string id".into())
        } else {
            raw_problem(&line.raw)
        };
        if let Some(why) = why {
            return Err(Failure::message(format!("Refusing to fix {}: line {} {why}, and the Go tool would drop or change it without a message. Nothing was written.",path.display(),line.number)));
        }
        if let Some(id) = doctor::text(doctor::field(line.parsed.as_ref(), "id")) {
            if let Some((_, field)) = loss_hints.iter().find(|(target, _)| target == id) {
                return Err(Failure::message(format!("Refusing to fix {}: line {} holds a \"{field}\" value on issue \"{id}\" that is not an array, and fixing a bidirectional link would replace that value. Nothing was written.",path.display(),line.number)));
            }
        }
    }
    Ok(())
}
/// Deduplicate plans.jsonl by keeping, for each id, the line with the newest
/// `updatedAt`. Lines are kept byte for byte (never re-encoded), and lines
/// without a readable id are left in place, so nothing but the stale copies a
/// union merge left behind is removed.
fn plan_dedup(store: &Store) -> Result<Operation, Failure> {
    let before = doctor::read_optional(&store.path(DataFile::Plans))?;
    let rows = doctor::lines(before.as_deref().unwrap_or_default());
    let kept = doctor::winners(&rows);
    let mut bytes = Vec::new();
    let mut dropped = 0;
    for row in &rows {
        let id = row
            .error
            .is_none()
            .then(|| doctor::text(doctor::field(row.parsed.as_ref(), "id")))
            .flatten();
        if id.is_some_and(|id| kept[id] != row.number) {
            dropped += 1;
            continue;
        }
        bytes.extend_from_slice(&row.raw);
        bytes.push(b'\n');
    }
    let (after, fixed) = if dropped == 0 {
        (None, None)
    } else {
        (Some(bytes), Some("Deduplicated plans.jsonl".to_owned()))
    };
    Ok(Operation::File {
        kind: DataFile::Plans,
        before,
        after,
        fixed,
    })
}
fn plan(store: &Store, checks: &[Check]) -> Result<Vec<Operation>, Failure> {
    let kinds = [DataFile::Issues, DataFile::Templates];
    let originals = kinds
        .iter()
        .map(|kind| doctor::read_optional(&store.path(*kind)))
        .collect::<Result<Vec<_>, _>>()?;
    let mut work = originals.clone();
    let mut ops = Vec::new();
    let mut object_rewrites = [false, false];
    let mut loss_hints = Vec::new();
    for check in checks {
        if check.status == "pass" || !check.fixable {
            continue;
        }
        match check.name {
            "jsonl-integrity" => {
                for i in 0..2 {
                    let rows = doctor::lines(work[i].as_deref().unwrap_or_default());
                    let valid = rows
                        .iter()
                        .filter(|r| r.error.is_none())
                        .collect::<Vec<_>>();
                    let (after, fixed) = if valid.len() == rows.len() {
                        (None, None)
                    } else {
                        let mut bytes = Vec::new();
                        for row in &valid {
                            bytes.extend_from_slice(&row.raw);
                            bytes.push(b'\n');
                        }
                        (
                            Some(bytes),
                            Some(format!(
                                "Removed {} malformed line(s) from {}",
                                rows.len() - valid.len(),
                                kinds[i].file_name()
                            )),
                        )
                    };
                    ops.push(Operation::File {
                        kind: kinds[i],
                        before: work[i].clone(),
                        after: after.clone(),
                        fixed,
                    });
                    if let Some(bytes) = after {
                        work[i] = Some(bytes);
                    }
                }
            }
            "duplicate-ids" => {
                for i in 0..2 {
                    let rows = doctor::lines(work[i].as_deref().unwrap_or_default());
                    let (objects, parsed, notes) = dedup(&rows);
                    let (after, fixed) = if objects.len() >= parsed {
                        (None, None)
                    } else {
                        object_rewrites[i] = true;
                        let mut message = format!("Deduplicated {}", kinds[i].file_name());
                        if !notes.is_empty() {
                            message.push_str(": ");
                            message.push_str(&notes.join("; "));
                        }
                        (Some(objects_bytes(&objects, i == 0)?), Some(message))
                    };
                    ops.push(Operation::File {
                        kind: kinds[i],
                        before: work[i].clone(),
                        after: after.clone(),
                        fixed,
                    });
                    if let Some(bytes) = after {
                        work[i] = Some(bytes);
                    }
                }
                ops.push(plan_dedup(store)?);
            }
            "referential-integrity"
            | "bidirectional-consistency"
            | "label-schema"
            | "extensions-schema"
            | "closed-fields-consistency" => {
                let rows = doctor::lines(work[0].as_deref().unwrap_or_default());
                let (mut objects, _, _) = dedup(&rows);
                let (after, fixed) = if mutate(&mut objects, check.name, &mut loss_hints) {
                    object_rewrites[0] = true;
                    (
                        Some(objects_bytes(&objects, true)?),
                        Some(label(check.name).into()),
                    )
                } else {
                    (None, None)
                };
                ops.push(Operation::File {
                    kind: DataFile::Issues,
                    before: work[0].clone(),
                    after: after.clone(),
                    fixed,
                });
                if let Some(bytes) = after {
                    work[0] = Some(bytes);
                }
            }
            "stale-locks" => ops.push(Operation::Locks),
            "gitattributes" => {
                let path = config::project_root(store.dir()).join(".gitattributes");
                let before = doctor::read_optional(&path)?;
                let mut after = before.clone().unwrap_or_default();
                let missing = doctor::MERGE_LINES
                    .iter()
                    .filter(|line| !after.windows(line.len()).any(|s| s == line.as_bytes()))
                    .copied()
                    .collect::<Vec<_>>();
                if !missing.is_empty() {
                    if !after.is_empty() && !after.ends_with(b"\n") {
                        after.push(b'\n');
                    }
                    for line in missing {
                        after.extend_from_slice(line.as_bytes());
                        after.push(b'\n');
                    }
                    let fixed = if before.is_none() {
                        "Created .gitattributes with merge=union entries"
                    } else {
                        "Added missing merge=union entries to .gitattributes"
                    }
                    .into();
                    ops.push(Operation::Attributes {
                        path,
                        before,
                        after,
                        fixed,
                    });
                }
            }
            _ => {}
        }
    }
    for i in 0..2 {
        if object_rewrites[i] {
            guard(
                &store.path(kinds[i]),
                originals[i].as_deref().unwrap_or_default(),
                if i == 0 { &loss_hints } else { &[] },
            )?;
        }
    }
    Ok(ops)
}
pub(super) fn apply(store: &Store, checks: &[Check]) -> Result<Vec<String>, Failure> {
    let ops = plan(store, checks)?;
    let mut fixed = Vec::new();
    for op in ops {
        match op {
            Operation::File {
                kind,
                before,
                after,
                fixed: message,
            } => {
                let _lock = store.lock(kind)?;
                let path = store.path(kind);
                if doctor::read_optional(&path)? != before {
                    return Err(Failure::message(
                        "Store changed while planning doctor fixes; retry the command",
                    ));
                }
                if let Some(bytes) = after {
                    crate::store::atomic_replace(&path, &bytes)?;
                }
                if let Some(message) = message {
                    fixed.push(message);
                }
            }
            Operation::Locks => {
                for kind in [DataFile::Issues, DataFile::Templates] {
                    let path = store.dir().join(format!("{}.lock", kind.file_name()));
                    if luuna_fs::lock::reclaim_stale(&path, luuna_fs::lock::STALE_AFTER) {
                        fixed.push(format!("Removed stale {}.lock", kind.file_name()));
                    }
                }
            }
            Operation::Attributes {
                path,
                before,
                after,
                fixed: message,
            } => {
                if doctor::read_optional(&path)? != before {
                    return Err(Failure::message(
                        "Gitattributes changed while planning doctor fixes; retry the command",
                    ));
                }
                let mut opts = fs::OpenOptions::new();
                opts.write(true).create(true).truncate(true);
                #[cfg(unix)]
                {
                    use std::os::unix::fs::OpenOptionsExt;
                    opts.mode(0o644);
                }
                let mut file = opts.open(&path).map_err(|e| Error::io("write", &path, e))?;
                file.write_all(&after)
                    .map_err(|e| Error::io("write", &path, e))?;
                fixed.push(message);
            }
        }
    }
    Ok(fixed)
}

#[cfg(test)]
mod tests {
    use super::super::doctor::tests::{fixture, record, run};
    use super::*;
    use crate::config_tree::tree::test_support::invoke;
    fn preserve(issues: &[u8], templates: &[u8], name: &str, line: usize, why: &str) {
        for mode in [0o644, 0o600] {
            let t = fixture();
            let dir = t.path().join(".luuna/missions");
            let ip = dir.join("issues.jsonl");
            let tp = dir.join("templates.jsonl");
            fs::write(&ip, issues).unwrap();
            fs::write(&tp, templates).unwrap();
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                for file in [&ip, &tp] {
                    fs::set_permissions(file, fs::Permissions::from_mode(mode)).unwrap();
                }
            }
            #[cfg(not(unix))]
            let _ = mode;
            let im = fs::metadata(&ip).unwrap().permissions();
            let tm = fs::metadata(&tp).unwrap().permissions();
            let attrs = t.path().join(".gitattributes");
            fs::write(&attrs, b"keep attributes").unwrap();
            let lock = dir.join("issues.jsonl.lock");
            fs::write(&lock, b"keep stale lock").unwrap();
            let old = std::time::SystemTime::now() - std::time::Duration::from_secs(40);
            fs::File::options()
                .write(true)
                .open(&lock)
                .unwrap()
                .set_times(fs::FileTimes::new().set_modified(old))
                .unwrap();
            let lock_time = fs::metadata(&lock).unwrap().modified().unwrap();
            let out = invoke(t.path(), &["doctor", "--fix"]);
            assert_eq!(out.exit_code, 1);
            assert!(out.stdout.is_empty());
            let file = dir.join(name);
            assert_eq!(out.stderr,format!("Error: Refusing to fix {}: line {line} {why}, and the Go tool would drop or change it without a message. Nothing was written.\n",file.display()).as_bytes());
            assert_eq!(fs::read(&ip).unwrap(), issues);
            assert_eq!(fs::read(&tp).unwrap(), templates);
            assert_eq!(fs::metadata(&ip).unwrap().permissions(), im);
            assert_eq!(fs::metadata(&tp).unwrap().permissions(), tm);
            assert_eq!(fs::read(attrs).unwrap(), b"keep attributes");
            assert_eq!(fs::read(&lock).unwrap(), b"keep stale lock");
            assert_eq!(fs::metadata(lock).unwrap().modified().unwrap(), lock_time);
            assert_eq!(fs::read_dir(dir).unwrap().count(), 4);
        }
    }
    fn dangling(extra: &[u8]) -> Vec<u8> {
        record(
            "t",
            &[br#","blockedBy":["missing"]"#.as_slice(), extra].concat(),
        )
    }
    #[test]
    fn fix_refuses_a_line_that_is_not_an_object_and_changes_nothing() {
        preserve(
            &[dangling(b""), b"[1]\n".to_vec()].concat(),
            b"",
            "issues.jsonl",
            2,
            "is not a JSON object",
        );
        let t = fixture();
        let path = t.path().join(".luuna/missions/issues.jsonl");
        fs::write(&path, b"[1]\n").unwrap();
        let (code, payload) = run(t.path(), true);
        assert_eq!(code, 1);
        assert_eq!(payload["success"], false);
        assert_eq!(fs::read(path).unwrap(), b"[1]\n");
    }
    #[test]
    fn fix_refuses_a_record_without_an_id_and_changes_nothing() {
        preserve(
            &[dangling(b""), b"{\"title\":\"x\"}\n".to_vec()].concat(),
            b"",
            "issues.jsonl",
            2,
            "has no string id",
        );
    }
    #[test]
    fn fix_refuses_a_number_float64_would_change_and_changes_nothing() {
        preserve(
            &dangling(br#","n":9007199254740993"#),
            b"",
            "issues.jsonl",
            1,
            "holds the number 9007199254740993, which the Go tool would write as 9007199254740992",
        );
    }
    #[test]
    fn fix_refuses_a_repeated_key_and_changes_nothing() {
        preserve(
            &dangling(br#","title":"second""#),
            b"",
            "issues.jsonl",
            1,
            "repeats the key \"title\"",
        );
    }
    #[test]
    fn fix_refuses_all_four_together_naming_the_first() {
        preserve(
            &[
                dangling(br#","n":9007199254740993,"title":"second""#),
                b"[1]\n{\"title\":\"x\"}\n".to_vec(),
            ]
            .concat(),
            b"",
            "issues.jsonl",
            1,
            "holds the number 9007199254740993, which the Go tool would write as 9007199254740992",
        );
    }
    #[test]
    fn fix_refuses_invalid_utf8_or_an_unpaired_surrogate_and_changes_nothing() {
        let a=b"{\"id\":\"t\",\"title\":\"x\xff\",\"status\":\"open\",\"type\":\"task\",\"priority\":2,\"createdAt\":\"c\",\"updatedAt\":\"u\",\"blockedBy\":[\"missing\"]}\n";
        preserve(
            a,
            b"",
            "issues.jsonl",
            1,
            "holds invalid UTF-8 at title, which the Go tool would write as U+FFFD",
        );
        let a=b"{\"id\":\"t\",\"title\":\"x\\ud800\",\"status\":\"open\",\"type\":\"task\",\"priority\":2,\"createdAt\":\"c\",\"updatedAt\":\"u\",\"blockedBy\":[\"missing\"]}\n";
        preserve(
            a,
            b"",
            "issues.jsonl",
            1,
            "holds the unpaired escape \\ud800 at title, which the Go tool would write as U+FFFD",
        );
        preserve(
            &dangling(b",\"note\":\"x\xff\""),
            b"",
            "issues.jsonl",
            1,
            "holds invalid UTF-8 at note, which the Go tool would write as U+FFFD",
        );
        preserve(b"",b"{\"id\":\"tpl-1\",\"name\":\"old\",\"n\":9007199254740993,\"steps\":[]}\n{\"id\":\"tpl-1\",\"name\":\"u\\ud800\",\"steps\":[]}\n","templates.jsonl",2,"holds the unpaired escape \\ud800 at name, which the Go tool would write as U+FFFD");
    }
    #[test]
    fn fix_deduplicates_templates_as_go_does() {
        let t = fixture();
        let path = t.path().join(".luuna/missions/templates.jsonl");
        fs::write(&path,b"{\"id\":\"tpl-1\",\"name\":\"old\",\"n\":9007199254740993,\"steps\":[]}\n{\"id\":\"tpl-1\",\"name\":\"u\",\"steps\":[]}\n").unwrap();
        let (code, payload) = run(t.path(), true);
        assert_eq!(code, 0);
        assert_eq!(
            payload["fixed"],
            serde_json::json!(["Deduplicated templates.jsonl: kept line 2 of \"tpl-1\" (no updatedAt, so the later line), dropped line(s) 1"])
        );
        assert_eq!(
            fs::read(path).unwrap(),
            b"{\"id\":\"tpl-1\",\"name\":\"u\",\"steps\":[]}\n"
        );
    }
    #[test]
    fn fix_leaves_the_parent_of_the_temporary_project_unchanged() {
        let p = tempfile::tempdir().unwrap();
        let sentinel = p.path().join("sentinel");
        let attrs = p.path().join(".gitattributes");
        fs::write(&sentinel, b"parent").unwrap();
        fs::write(&attrs, b"parent attributes").unwrap();
        let sm = fs::metadata(&sentinel).unwrap().permissions();
        let am = fs::metadata(&attrs).unwrap().permissions();
        let root = p.path().join("project");
        crate::config_tree::tree::test_support::store(&root, "project: demo\nversion: \"1\"\n");
        fs::write(root.join(".luuna/missions/issues.jsonl"), dangling(b"")).unwrap();
        fs::write(root.join(".gitattributes"), b"project").unwrap();
        assert_eq!(run(&root, true).0, 0);
        assert!(fs::read_to_string(root.join(".gitattributes"))
            .unwrap()
            .contains("merge=union"));
        assert_eq!(fs::read(sentinel).unwrap(), b"parent");
        assert_eq!(fs::read(&attrs).unwrap(), b"parent attributes");
        assert_eq!(
            fs::metadata(p.path().join("sentinel"))
                .unwrap()
                .permissions(),
            sm
        );
        assert_eq!(fs::metadata(attrs).unwrap().permissions(), am);
        assert_eq!(fs::read_dir(p.path()).unwrap().count(), 3);
        assert!(!p.path().join(".luuna").exists());
    }
    #[test]
    fn fix_refuses_a_non_array_reciprocal_field_and_changes_nothing() {
        for (field, target, first, second, line) in [
            (
                "blocks",
                "b",
                br#","blockedBy":["b"]"#.as_slice(),
                br#","blocks":"keep me""#.as_slice(),
                2,
            ),
            (
                "blockedBy",
                "a",
                br#","blockedBy":"keep me""#.as_slice(),
                br#","blocks":["a"]"#.as_slice(),
                1,
            ),
        ] {
            for mode in [0o644, 0o600] {
                let t = fixture();
                let path = t.path().join(".luuna/missions/issues.jsonl");
                let bytes = [record("a", first), record("b", second)].concat();
                fs::write(&path, &bytes).unwrap();
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    fs::set_permissions(&path, fs::Permissions::from_mode(mode)).unwrap();
                }
                #[cfg(not(unix))]
                let _ = mode;
                let permissions = fs::metadata(&path).unwrap().permissions();
                let out = invoke(t.path(), &["doctor", "--fix"]);
                assert_eq!(out.exit_code, 1);
                assert_eq!(out.stderr,format!("Error: Refusing to fix {}: line {line} holds a \"{field}\" value on issue \"{target}\" that is not an array, and fixing a bidirectional link would replace that value. Nothing was written.\n",path.display()).replace("\\\"","\"").as_bytes());
                assert_eq!(fs::read(&path).unwrap(), bytes);
                assert_eq!(fs::metadata(&path).unwrap().permissions(), permissions);
            }
            for old in [b"null".as_slice(), b"[]"] {
                let t = fixture();
                let (a, b) = if field == "blocks" {
                    (
                        record("a", br#","blockedBy":["b"]"#),
                        record("b", &[b",\"blocks\":", old].concat()),
                    )
                } else {
                    (
                        record("a", &[b",\"blockedBy\":", old].concat()),
                        record("b", br#","blocks":["a"]"#),
                    )
                };
                fs::write(
                    t.path().join(".luuna/missions/issues.jsonl"),
                    [a, b].concat(),
                )
                .unwrap();
                assert_eq!(run(t.path(), true).0, 0);
            }
        }
    }
    #[test]
    fn fix_keeps_the_newest_issue_so_a_stale_open_copy_cannot_reopen_it() {
        let t = fixture();
        let path = t.path().join(".luuna/missions/issues.jsonl");
        let closed = br#"{"id":"t","title":"T","status":"closed","type":"task","priority":2,"createdAt":"2026-01-01T00:00:00.000Z","updatedAt":"2026-01-03T00:00:00.000Z","closedAt":"2026-01-03T00:00:00.000Z"}
"#;
        let stale = br#"{"id":"t","title":"T","status":"open","type":"task","priority":2,"createdAt":"2026-01-01T00:00:00.000Z","updatedAt":"2026-01-02T00:00:00.000Z"}
"#;
        fs::write(&path, [closed.as_slice(), stale].concat()).unwrap();
        let (code, payload) = run(t.path(), true);
        assert_eq!(code, 0);
        assert_eq!(
            payload["fixed"],
            serde_json::json!(["Deduplicated issues.jsonl: kept line 1 of \"t\" (newest updatedAt 2026-01-03T00:00:00.000Z), dropped line(s) 2"])
        );
        let after = fs::read_to_string(&path).unwrap();
        assert_eq!(after.lines().count(), 1);
        assert!(after.contains(r#""status":"closed""#));
    }
    /// luuna-6c77: a union merge left a closed CLI-order copy and a stale
    /// open copy with sorted keys. The fix keeps the closed one and writes it
    /// in the CLI's key order, byte for byte what `Ticket` writes.
    #[test]
    fn fix_merges_copies_in_two_key_orders_into_the_cli_serialization() {
        let t = fixture();
        let path = t.path().join(".luuna/missions/issues.jsonl");
        let closed = br#"{"id":"t","title":"T","status":"closed","type":"task","priority":2,"createdAt":"2026-01-01T00:00:00.000Z","updatedAt":"2026-01-03T00:00:00.000Z","description":"d","labels":["a"],"closeReason":"done","closedAt":"2026-01-03T00:00:00.000Z"}"#;
        let sorted = br#"{"createdAt":"2026-01-01T00:00:00.000Z","description":"d","id":"t","labels":["a"],"priority":2,"status":"open","title":"T","type":"task","updatedAt":"2026-01-01T00:00:00.000Z"}"#;
        let other = br#"{"zz":1,"createdAt":"c","id":"u","priority":2,"status":"open","title":"U","type":"task","updatedAt":"c"}"#;
        let tie_a = br#"{"id":"v","title":"first","status":"open","type":"task","priority":2,"createdAt":"c","updatedAt":"2026-01-01T00:00:00.000Z"}"#;
        let tie_b = br#"{"createdAt":"c","id":"v","priority":2,"status":"open","title":"second","type":"task","updatedAt":"2026-01-01T00:00:00.000Z"}"#;
        let lines = [closed.as_slice(), sorted, other, tie_a, tie_b];
        fs::write(&path, lines.join(&b'\n')).unwrap();
        let (code, payload) = run(t.path(), true);
        assert_eq!(code, 0, "{payload}");
        assert_eq!(
            payload["fixed"],
            serde_json::json!(["Deduplicated issues.jsonl: kept line 1 of \"t\" (newest updatedAt 2026-01-03T00:00:00.000Z), dropped line(s) 2; kept line 5 of \"v\" (newest updatedAt 2026-01-01T00:00:00.000Z), dropped line(s) 4"])
        );
        let after = fs::read(&path).unwrap();
        let rows = after
            .split(|b| *b == b'\n')
            .filter(|l| !l.is_empty())
            .collect::<Vec<_>>();
        assert_eq!(rows.len(), 3);
        assert!(std::str::from_utf8(rows[0])
            .unwrap()
            .contains(r#""status":"closed""#));
        assert_eq!(rows[1], br#"{"id":"u","title":"U","status":"open","type":"task","priority":2,"createdAt":"c","updatedAt":"c","zz":1}"#);
        assert_eq!(rows[2], br#"{"id":"v","title":"second","status":"open","type":"task","priority":2,"createdAt":"c","updatedAt":"2026-01-01T00:00:00.000Z"}"#);
        for row in [rows[0], rows[2]] {
            let ticket = crate::model::Ticket::from_json(row).unwrap();
            assert_eq!(
                ticket.marshal_json().unwrap(),
                row,
                "same bytes as the CLI writer"
            );
        }
    }
    #[test]
    fn fix_deduplicates_plans_by_newest_update_and_keeps_bytes() {
        let t = fixture();
        let path = t.path().join(".luuna/missions/plans.jsonl");
        let other = b"{\"id\":\"pl-b\",\"zz\":1,\"updatedAt\":\"2026-01-01T00:00:00.000Z\"}\n";
        let newer = b"{\"id\":\"pl-a\",\"children\":[\"x\",\"y\"],\"updatedAt\":\"2026-01-02T00:00:00.000Z\"}\n";
        let older =
            b"{\"id\":\"pl-a\",\"children\":[\"x\"],\"updatedAt\":\"2026-01-01T00:00:00.000Z\"}\n";
        fs::write(&path, [other.as_slice(), newer, older].concat()).unwrap();
        let (code, report) = run(t.path(), false);
        assert_eq!(code, 0);
        assert_eq!(
            super::super::doctor::tests::status(&report, "duplicate-ids"),
            "warn"
        );
        let (code, payload) = run(t.path(), true);
        assert_eq!(code, 0);
        assert_eq!(
            payload["fixed"],
            serde_json::json!(["Deduplicated plans.jsonl"])
        );
        assert_eq!(fs::read(&path).unwrap(), [other.as_slice(), newer].concat());
        assert_eq!(
            super::super::doctor::tests::status(&payload, "duplicate-ids"),
            "pass"
        );
    }
    #[test]
    fn newest_stamp_wins_and_ties_keep_the_later_line() {
        use super::super::doctor::replaces;
        assert!(replaces(
            "2026-01-02T00:00:00.000Z",
            "2026-01-01T00:00:00.000Z"
        ));
        assert!(!replaces(
            "2026-01-01T00:00:00.000Z",
            "2026-01-02T00:00:00.000Z"
        ));
        assert!(replaces(
            "2026-01-01T01:00:00+00:00",
            "2026-01-01T00:30:00.000Z"
        ));
        assert!(!replaces(
            "2026-01-01T01:00:00+02:00",
            "2026-01-01T00:30:00.000Z"
        ));
        assert!(replaces("u", "u"));
        assert!(replaces("", ""));
    }
}
