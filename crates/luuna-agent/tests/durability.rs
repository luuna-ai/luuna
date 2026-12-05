//! The turn loop's durability rules, authentication and sealing, with a scripted engine.
mod support;

use luuna_agent::Code;
use serde_json::Value;
use support::*;

fn conversation(opened: &Value) -> String {
    opened["conversation_id"].as_str().unwrap().to_string()
}

#[tokio::test]
async fn hello_refuses_wrong_tokens_and_the_admin_token() {
    let fixture = Fixture::new("test-app");
    let host = fixture.host(FakeEngine::new(vec![]));
    let (sink, _rx) = tokio::sync::mpsc::unbounded_channel();
    let refuse = |token: &str, protocol: u64, key: &str| {
        host.hello(token, protocol, key, sink.clone())
            .err()
            .unwrap()
            .code
    };
    let key = key_b64(&KEY);
    assert_eq!(refuse(&"0".repeat(64), 1, &key), Code::Unauthorized);
    assert_eq!(refuse("short", 1, &key), Code::Unauthorized);
    assert_eq!(refuse(ADMIN, 1, &key), Code::Unauthorized);
    assert_eq!(refuse(&fixture.token, 2, &key), Code::ProtocolUnsupported);
    assert_eq!(refuse(&fixture.token, 1, "AAAA"), Code::BadRequest);
    // A replaced token stops working.
    let fresh = luuna_agent::tokens::mint(&fixture.paths.tokens, "test-app").unwrap();
    assert_eq!(refuse(&fixture.token, 1, &key), Code::Unauthorized);
    let (session, reply) = host.hello(&fresh, 1, &key, sink.clone()).unwrap();
    let reply: Value = serde_json::from_str(&reply).unwrap();
    assert_eq!(reply["profile"], "test-app");
    assert_eq!(reply["limits"]["max_tool_rounds"], 2);
    assert_eq!(session.profile.name, "test-app");
    // A token whose profile file is gone or broken is refused as profile_invalid.
    std::fs::write(
        fixture.paths.profiles.join("test-app.toml"),
        "profile = \"test-app\"\n",
    )
    .unwrap();
    assert_eq!(refuse(&fresh, 1, &key), Code::ProfileInvalid);
}

#[tokio::test]
async fn a_conversation_opens_only_with_its_seal_key_and_context() {
    let fixture = Fixture::new("test-app");
    let host = fixture.host(FakeEngine::new(vec![]));
    let (mut session, _events) = hello(&host, &fixture.token, &KEY);
    let id = conversation(&open(&host, &mut session, None, &["search"]));
    let (mut other, _e) = hello(&host, &fixture.token, &OTHER_KEY);
    let error = host
        .open(&mut other, open_request(Some(&id), &["search"]))
        .unwrap_err();
    assert_eq!(error.code, Code::SealKeyMismatch);
    let (mut same, _e) = hello(&host, &fixture.token, &KEY);
    let error = host
        .open(&mut same, open_request(Some(&id), &["search", "other"]))
        .unwrap_err();
    assert_eq!(error.code, Code::ContextChanged);
    let reopened = open(&host, &mut same, Some(&id), &["search"]);
    assert_eq!(reopened["state"], "idle");
    // Another app's profile cannot see it.
    let dw = luuna_agent::tokens::mint(&fixture.paths.tokens, "daily-workspace").unwrap();
    let (mut foreign, _e) = hello(&host, &dw, &KEY);
    let mut request = open_request(Some(&id), &["search"]);
    request.model = "claude-sonnet-5-5".into();
    assert_eq!(
        host.open(&mut foreign, request).unwrap_err().code,
        Code::NotFound
    );
}

#[tokio::test]
async fn content_is_never_stored_in_plaintext() {
    let fixture = Fixture::new("test-app");
    let engine = FakeEngine::new(vec![
        Script::Body(tool_reply(&[(
            "toolu_1",
            "search",
            r#"{"q":"INPUTCANARY"}"#,
        )])),
        Script::Body(text_reply("ANSWERCANARY")),
    ]);
    let host = fixture.host(engine.clone());
    let (mut session, mut events) = hello(&host, &fixture.token, &KEY);
    let id = conversation(&open(&host, &mut session, None, &["search"]));
    submit(&host, &session, &id, "r1", "USERCANARY question");
    let seen = until(&mut events, "tool_call").await;
    let call = seen.last().unwrap();
    tool_result(
        &host,
        &session,
        &id,
        "toolu_1",
        call["park_token"].as_str().unwrap(),
        "RESULTCANARY",
    )
    .unwrap();
    until(&mut events, "turn_finished").await;
    let bytes = fixture.journal_bytes();
    assert!(contains(&bytes, b"toolu_1"), "metadata stays readable");
    for canary in [
        "USERCANARY",
        "SYSTEMCANARY",
        "INPUTCANARY",
        "RESULTCANARY",
        "ANSWERCANARY",
        "input_schema",
    ] {
        assert!(
            !contains(&bytes, canary.as_bytes()),
            "{canary} is in the journal in plaintext"
        );
    }
    // The pragmas that make it crash-safe.
    let pragmas = query(&fixture.paths, "PRAGMA journal_mode");
    assert_eq!(pragmas[0][0], "wal");
    let journal = luuna_agent::journal::Journal::open(&fixture.paths.journal).unwrap();
    assert_eq!(journal.durability().unwrap(), ("wal".into(), 2, 1));
}

#[tokio::test]
async fn submit_and_tool_result_are_idempotent() {
    let fixture = Fixture::new("test-app");
    let engine = FakeEngine::new(vec![
        Script::Body(tool_reply(&[("toolu_1", "search", "{}")])),
        Script::Body(text_reply("done")),
    ]);
    let host = fixture.host(engine.clone());
    let (mut session, mut events) = hello(&host, &fixture.token, &KEY);
    let id = conversation(&open(&host, &mut session, None, &["search"]));
    let first = submit(&host, &session, &id, "req-1", "hello");
    assert_eq!(first["duplicate"], false);
    let call = until(&mut events, "tool_call").await.pop().unwrap();
    let again = submit(&host, &session, &id, "req-1", "hello");
    assert_eq!(again["duplicate"], true);
    assert_eq!(again["turn_id"], first["turn_id"]);
    // A new request while the turn is parked is busy.
    let reply = host.submit(&session, &id, "req-2", &content("x"));
    assert_eq!(reply.unwrap_err().code, Code::Busy);
    let token = call["park_token"].as_str().unwrap();
    // A wrong park token is refused and changes nothing.
    assert_eq!(
        tool_result(&host, &session, &id, "toolu_1", &"f".repeat(64), "r")
            .unwrap_err()
            .code,
        Code::BadRequest
    );
    assert_eq!(
        tool_result(&host, &session, &id, "toolu_1", token, "r").unwrap()["duplicate"],
        false
    );
    assert_eq!(
        tool_result(&host, &session, &id, "toolu_1", token, "r").unwrap()["duplicate"],
        true
    );
    assert_eq!(
        tool_result(&host, &session, &id, "toolu_404", token, "r")
            .unwrap_err()
            .code,
        Code::NotFound
    );
    until(&mut events, "turn_finished").await;
    assert_eq!(engine.calls(), 2, "a duplicate never starts a model call");
    assert_eq!(
        query(
            &fixture.paths,
            "SELECT COUNT(*) FROM entries WHERE kind = 'tool_result'"
        )[0][0],
        "1"
    );
    // The duplicate submit after the turn finished re-emits nothing.
    assert_eq!(
        submit(&host, &session, &id, "req-1", "hello")["duplicate"],
        true
    );
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    assert!(events.try_recv().is_err());
}

#[tokio::test]
async fn a_crash_after_the_model_step_is_claimed_retries_it() {
    let fixture = Fixture::new("test-app");
    let id;
    {
        let host = fixture.host(FakeEngine::new(vec![Script::Crash]));
        let (mut session, _events) = hello(&host, &fixture.token, &KEY);
        id = conversation(&open(&host, &mut session, None, &[]));
        submit(&host, &session, &id, "r1", "question");
        eventually(|| {
            query(
                &fixture.paths,
                "SELECT state, attempts FROM steps WHERE kind = 'model'",
            ) == vec![vec!["claimed".to_string(), "1".to_string()]]
        })
        .await;
    }
    // Restart: a new host on the same journal. Nothing runs until the app reconnects with its key.
    let engine = FakeEngine::new(vec![Script::Body(text_reply("after restart"))]);
    let host = fixture.host(engine.clone());
    tokio::time::sleep(std::time::Duration::from_millis(30)).await;
    assert_eq!(engine.calls(), 0);
    let (mut session, mut events) = hello(&host, &fixture.token, &KEY);
    let reopened = open(&host, &mut session, Some(&id), &[]);
    assert_eq!(reopened["state"], "running");
    let seen = until(&mut events, "turn_finished").await;
    assert_eq!(engine.calls(), 1);
    assert_eq!(seen.last().unwrap()["stop_reason"], "end_turn");
    assert_eq!(
        query(
            &fixture.paths,
            "SELECT state, attempts FROM steps WHERE kind = 'model'"
        ),
        vec![vec!["done".to_string(), "2".to_string()]]
    );
    assert_eq!(
        query(&fixture.paths, "SELECT state FROM turns")[0][0],
        "done"
    );
}

#[tokio::test]
async fn a_model_step_interrupted_three_times_fails_the_turn() {
    let fixture = Fixture::new("test-app");
    let id;
    {
        let host = fixture.host(FakeEngine::new(vec![Script::Crash]));
        let (mut session, _e) = hello(&host, &fixture.token, &KEY);
        id = conversation(&open(&host, &mut session, None, &[]));
        submit(&host, &session, &id, "r1", "q");
        eventually(|| query(&fixture.paths, "SELECT attempts FROM steps") == [["1"]]).await;
    }
    for attempt in 2..=3 {
        let host = fixture.host(FakeEngine::new(vec![Script::Crash]));
        let (mut session, _e) = hello(&host, &fixture.token, &KEY);
        open(&host, &mut session, Some(&id), &[]);
        eventually(|| {
            query(&fixture.paths, "SELECT attempts FROM steps") == [[attempt.to_string()]]
        })
        .await;
    }
    let engine = FakeEngine::new(vec![Script::Body(text_reply("never"))]);
    let host = fixture.host(engine.clone());
    let (mut session, mut events) = hello(&host, &fixture.token, &KEY);
    open(&host, &mut session, Some(&id), &[]);
    let failed = until(&mut events, "turn_failed").await.pop().unwrap();
    assert_eq!(failed["code"], "model_retry_exhausted");
    assert_eq!(engine.calls(), 0);
    assert_eq!(
        query(&fixture.paths, "SELECT state, failure_code FROM turns")[0],
        vec!["failed", "model_retry_exhausted"]
    );
    assert_eq!(
        query(&fixture.paths, "SELECT state FROM steps")[0][0],
        "unknown"
    );
    // The conversation is usable again.
    let (reply, _) = host.submit(&session, &id, "r2", &content("again")).unwrap();
    assert!(reply.contains("\"duplicate\":false"));
}

#[tokio::test]
async fn a_crash_while_parked_reoffers_the_call_and_never_reruns_it() {
    let fixture = Fixture::new("test-app");
    let id;
    let first_token;
    {
        let engine = FakeEngine::new(vec![Script::Body(tool_reply(&[
            ("toolu_a", "search", r#"{"q":"one"}"#),
            ("toolu_b", "write_note", r#"{"path":"x.md"}"#),
        ]))]);
        let host = fixture.host(engine.clone());
        let (mut session, mut events) = hello(&host, &fixture.token, &KEY);
        id = conversation(&open(&host, &mut session, None, &["search", "write_note"]));
        submit(&host, &session, &id, "r1", "q");
        let seen = until(&mut events, "tool_call").await;
        first_token = seen.last().unwrap()["park_token"]
            .as_str()
            .unwrap()
            .to_string();
        let second = until(&mut events, "tool_call").await.pop().unwrap();
        assert_eq!(second["call_id"], "toolu_b");
        // The app answers one call, then the runtime dies.
        let first_call = seen.last().unwrap();
        assert_eq!(first_call["call_id"], "toolu_a");
        tool_result(&host, &session, &id, "toolu_a", &first_token, "found").unwrap();
    }
    let engine = FakeEngine::new(vec![Script::Body(text_reply("all done"))]);
    let host = fixture.host(engine.clone());
    let (mut session, mut events) = hello(&host, &fixture.token, &KEY);
    let reopened = open(&host, &mut session, Some(&id), &["search", "write_note"]);
    assert_eq!(reopened["state"], "parked");
    let pending = reopened["pending_tool_calls"].as_array().unwrap();
    assert_eq!(
        pending.len(),
        1,
        "only the unanswered call is offered again: {pending:?}"
    );
    assert_eq!(pending[0]["call_id"], "toolu_b");
    assert_eq!(pending[0]["name"], "write_note");
    assert_eq!(pending[0]["input"]["path"], "x.md");
    let token = pending[0]["park_token"].as_str().unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(30)).await;
    assert_eq!(engine.calls(), 0, "a parked run makes no model call");
    // The answered call is a duplicate, whatever token the app still holds.
    assert_eq!(
        tool_result(&host, &session, &id, "toolu_a", &first_token, "found").unwrap()["duplicate"],
        true
    );
    assert_eq!(
        tool_result(&host, &session, &id, "toolu_b", token, "written").unwrap()["duplicate"],
        false
    );
    let seen = until(&mut events, "turn_finished").await;
    assert!(
        !seen.iter().any(|e| e["type"] == "tool_call"),
        "no tool is offered twice"
    );
    assert_eq!(engine.calls(), 1);
    // Both results were sent, in one user message, in order.
    let body = &engine.seen.lock().unwrap()[0].body;
    let a = body.find(r#""tool_use_id":"toolu_a""#).unwrap();
    let b = body.find(r#""tool_use_id":"toolu_b""#).unwrap();
    assert!(a < b);
}

#[tokio::test]
async fn a_crash_after_the_result_is_committed_continues_the_run() {
    let fixture = Fixture::new("test-app");
    let id;
    {
        let engine = FakeEngine::new(vec![Script::Body(tool_reply(&[(
            "toolu_1", "search", "{}",
        )]))]);
        let host = fixture.host(engine);
        let (mut session, mut events) = hello(&host, &fixture.token, &KEY);
        id = conversation(&open(&host, &mut session, None, &["search"]));
        submit(&host, &session, &id, "r1", "q");
        until(&mut events, "tool_call").await;
        // Commit the result directly, as `tool_result` does, and die before the run continues.
        let mut journal = luuna_agent::journal::Journal::open(&fixture.paths.journal).unwrap();
        let key = luuna_agent::seal::SealKey::from_bytes(KEY).unwrap();
        let block = luuna_agent::host::tool_result_block("toolu_1", &content("RESULT"), false);
        journal
            .commit_tool_result(&id, "toolu_1", &key, &block, false)
            .unwrap();
    }
    assert_eq!(
        query(&fixture.paths, "SELECT state FROM turns")[0][0],
        "running"
    );
    let engine = FakeEngine::new(vec![Script::Body(text_reply("continued"))]);
    let host = fixture.host(engine.clone());
    let (mut session, mut events) = hello(&host, &fixture.token, &KEY);
    assert_eq!(
        open(&host, &mut session, Some(&id), &["search"])["state"],
        "running"
    );
    let finished = until(&mut events, "turn_finished").await.pop().unwrap();
    assert_eq!(finished["rounds"], 2);
    assert_eq!(engine.calls(), 1);
    assert!(engine.seen.lock().unwrap()[0]
        .body
        .contains(r#""content":"RESULT""#));
}

#[tokio::test]
async fn thinking_blocks_are_replayed_byte_for_byte() {
    let fixture = Fixture::new("test-app");
    // Odd spacing, escapes and key order that a re-serialization would change.
    let content = r#"[ {"signature" : "EqQBCkYIBRgCKkB+/sig==","type":"thinking","thinking":"Let me look é"} ,{"type":"tool_use","id":"toolu_t","name":"search","input":{ "q" : 1.50 }}]"#;
    let first = format!(
        r#"{{"id":"m1","type":"message","role":"assistant","content":{content},"stop_reason":"tool_use","usage":{{"input_tokens":1,"output_tokens":1}}}}"#
    );
    let engine = FakeEngine::new(vec![
        Script::Body(first.clone()),
        Script::Body(text_reply("ok")),
    ]);
    let host = fixture.host(engine.clone());
    let (mut session, mut events) = hello(&host, &fixture.token, &KEY);
    let id = conversation(&open(&host, &mut session, None, &["search"]));
    submit(&host, &session, &id, "r1", "q");
    let seen = until(&mut events, "tool_call").await;
    let call = seen.last().unwrap();
    tool_result(
        &host,
        &session,
        &id,
        "toolu_t",
        call["park_token"].as_str().unwrap(),
        "r",
    )
    .unwrap();
    until(&mut events, "turn_finished").await;
    let second = engine.seen.lock().unwrap()[1].body.clone();
    assert!(
        second.contains(&format!(r#"{{"role":"assistant","content":{content}}}"#)),
        "{second}"
    );
    // History returns the message exactly as received.
    let history = host.history(&session, &id).unwrap();
    assert!(history.contains(&first), "{history}");
}

#[tokio::test]
async fn the_assistant_message_event_is_the_exact_received_bytes() {
    let fixture = Fixture::new("test-app");
    let body = r#"{"id":"m1", "type":"message","role":"assistant","content":[{"type":"text","text":"hé"}],"stop_reason":"end_turn","usage":{"input_tokens":1,"output_tokens":2}}"#;
    let host = fixture.host(FakeEngine::new(vec![Script::Body(body.into())]));
    let (sink, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let (mut session, _) = host.hello(&fixture.token, 1, &key_b64(&KEY), sink).unwrap();
    let id = conversation(&open(&host, &mut session, None, &[]));
    submit(&host, &session, &id, "r1", "q");
    loop {
        let line = rx.recv().await.unwrap();
        if line.contains("\"assistant_message\"") {
            assert!(line.contains(&format!("\"message\":{body}")), "{line}");
            break;
        }
    }
}

#[tokio::test]
async fn the_round_limit_makes_the_last_request_answer_without_tools() {
    let fixture = Fixture::new("test-app"); // max_tool_rounds = 2
    let engine = FakeEngine::new(vec![
        Script::Body(tool_reply(&[("t1", "search", "{}")])),
        Script::Body(tool_reply(&[("t2", "search", "{}")])),
        Script::Body(text_reply("best effort")),
    ]);
    let host = fixture.host(engine.clone());
    let (mut session, mut events) = hello(&host, &fixture.token, &KEY);
    let id = conversation(&open(&host, &mut session, None, &["search"]));
    submit(&host, &session, &id, "r1", "q");
    for call in ["t1", "t2"] {
        let event = until(&mut events, "tool_call").await.pop().unwrap();
        assert_eq!(event["call_id"], call);
        tool_result(
            &host,
            &session,
            &id,
            call,
            event["park_token"].as_str().unwrap(),
            "r",
        )
        .unwrap();
    }
    let finished = until(&mut events, "turn_finished").await.pop().unwrap();
    assert_eq!(finished["rounds"], 3);
    assert_eq!(finished["usage"]["input_tokens"], 24);
    let seen = engine.seen.lock().unwrap().clone();
    assert_eq!(
        seen.iter().map(|s| s.tools_disabled).collect::<Vec<_>>(),
        [false, false, true]
    );
    assert!(seen[2]
        .body
        .contains("That was the last tool round allowed"));
    assert!(seen[2].body.contains(r#""tool_choice":{"type":"none"}"#));
    assert!(!seen[1].body.contains("last tool round"));
}

#[tokio::test]
async fn tools_after_the_limit_fail_the_turn_without_reaching_the_client() {
    let fixture = Fixture::new("test-app");
    let engine = FakeEngine::new(vec![
        Script::Body(tool_reply(&[("t1", "search", "{}")])),
        Script::Body(tool_reply(&[("t2", "search", "{}")])),
        Script::Body(tool_reply(&[("t3", "search", "{}")])),
    ]);
    let host = fixture.host(engine.clone());
    let (mut session, mut events) = hello(&host, &fixture.token, &KEY);
    let id = conversation(&open(&host, &mut session, None, &["search"]));
    submit(&host, &session, &id, "r1", "q");
    for call in ["t1", "t2"] {
        let event = until(&mut events, "tool_call").await.pop().unwrap();
        tool_result(
            &host,
            &session,
            &id,
            call,
            event["park_token"].as_str().unwrap(),
            "r",
        )
        .unwrap();
    }
    let seen = until(&mut events, "turn_failed").await;
    assert!(!seen.iter().any(|e| e["type"] == "tool_call"));
    // The transcript stays valid: t3 has an error result.
    assert_eq!(
        query(&fixture.paths, "SELECT json_extract(meta, '$.call_id'), json_extract(meta, '$.is_error') FROM entries WHERE kind = 'tool_result' ORDER BY seq")
            .last()
            .unwrap(),
        &vec!["t3".to_string(), "1".to_string()]
    );
}

#[tokio::test]
async fn a_model_call_to_an_unoffered_tool_is_answered_with_an_error() {
    let fixture = Fixture::new("test-app");
    let engine = FakeEngine::new(vec![
        Script::Body(tool_reply(&[("t1", "delete_vault", "{}")])),
        Script::Body(text_reply("sorry")),
    ]);
    let host = fixture.host(engine.clone());
    let (mut session, mut events) = hello(&host, &fixture.token, &KEY);
    let id = conversation(&open(&host, &mut session, None, &["search"]));
    submit(&host, &session, &id, "r1", "q");
    let seen = until(&mut events, "turn_finished").await;
    assert!(!seen.iter().any(|e| e["type"] == "tool_call"));
    let second = &engine.seen.lock().unwrap()[1].body;
    assert!(second.contains(r#""tool_use_id":"t1""#) && second.contains(r#""is_error":true"#));
    assert!(second.contains("not available in this conversation"));
}

#[tokio::test]
async fn cancel_answers_parked_calls_and_frees_the_conversation() {
    let fixture = Fixture::new("test-app");
    let engine = FakeEngine::new(vec![
        Script::Body(tool_reply(&[("t1", "search", "{}")])),
        Script::Body(text_reply("fresh")),
    ]);
    let host = fixture.host(engine.clone());
    let (mut session, mut events) = hello(&host, &fixture.token, &KEY);
    let id = conversation(&open(&host, &mut session, None, &["search"]));
    submit(&host, &session, &id, "r1", "q");
    until(&mut events, "tool_call").await;
    let reply: Value = serde_json::from_str(&host.cancel(&session, &id).await.unwrap()).unwrap();
    assert_eq!(reply["state"], "idle");
    assert_eq!(
        query(&fixture.paths, "SELECT state FROM turns")[0][0],
        "cancelled"
    );
    submit(&host, &session, &id, "r2", "next");
    until(&mut events, "turn_finished").await;
    // The cancelled call has an error result before the next question, so the request is valid.
    let body = &engine.seen.lock().unwrap()[1].body;
    assert!(body.contains(r#""tool_use_id":"t1""#) && body.contains("Cancelled by the user"));
}

#[tokio::test]
async fn cancel_abandons_an_in_flight_model_call() {
    let fixture = Fixture::new("test-app");
    let host = fixture.host(FakeEngine::new(vec![Script::Hang]));
    let (mut session, _events) = hello(&host, &fixture.token, &KEY);
    let id = conversation(&open(&host, &mut session, None, &[]));
    submit(&host, &session, &id, "r1", "q");
    eventually(|| query(&fixture.paths, "SELECT COUNT(*) FROM steps")[0][0] == "1").await;
    host.cancel(&session, &id).await.unwrap();
    assert_eq!(
        query(&fixture.paths, "SELECT state FROM steps")[0][0],
        "unknown"
    );
    assert_eq!(
        query(&fixture.paths, "SELECT state FROM turns")[0][0],
        "cancelled"
    );
}

#[tokio::test]
async fn a_provider_error_fails_the_turn_with_its_code() {
    let fixture = Fixture::new("test-app");
    let host = fixture.host(FakeEngine::new(vec![Script::Fail(
        luuna_agent::AgentError::new(Code::ProviderError, "Anthropic answered 401"),
    )]));
    let (mut session, mut events) = hello(&host, &fixture.token, &KEY);
    let id = conversation(&open(&host, &mut session, None, &[]));
    submit(&host, &session, &id, "r1", "q");
    let failed = until(&mut events, "turn_failed").await.pop().unwrap();
    assert_eq!(failed["code"], "provider_error");
    assert_eq!(failed["message"], "Anthropic answered 401");
}

#[tokio::test]
async fn delete_removes_every_content_row() {
    let fixture = Fixture::new("test-app");
    let host = fixture.host(FakeEngine::new(vec![Script::Body(text_reply("ANSWER"))]));
    let (mut session, mut events) = hello(&host, &fixture.token, &KEY);
    let id = conversation(&open(&host, &mut session, None, &[]));
    submit(&host, &session, &id, "r1", "question");
    until(&mut events, "turn_finished").await;
    let sealed: Vec<Vec<u8>> = {
        let conn = rusqlite::Connection::open(&fixture.paths.journal).unwrap();
        let mut statement = conn.prepare("SELECT sealed FROM entries").unwrap();
        statement
            .query_map([], |row| row.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    };
    assert_eq!(sealed.len(), 3, "config, user, assistant");
    let reply = host.delete(&mut session, &id).await.unwrap();
    assert_eq!(reply, r#"{"type":"deleted"}"#);
    for table in ["conversations", "turns", "entries", "steps"] {
        assert_eq!(
            query(&fixture.paths, &format!("SELECT COUNT(*) FROM {table}"))[0][0],
            "0",
            "{table}"
        );
    }
    assert_eq!(
        query(&fixture.paths, "SELECT conversation_id FROM tombstones")[0][0],
        id
    );
    let bytes = fixture.journal_bytes();
    for row in sealed {
        assert!(
            !contains(&bytes, &row[..32]),
            "a deleted row's bytes remain on disk"
        );
    }
    assert_eq!(
        host.history(&session, &id).unwrap_err().code,
        Code::NotFound
    );
    let (mut again, _e) = hello(&host, &fixture.token, &KEY);
    assert_eq!(
        host.open(&mut again, open_request(Some(&id), &[]))
            .unwrap_err()
            .code,
        Code::NotFound
    );
    assert_eq!(
        host.delete(&mut again, &id).await.unwrap_err().code,
        Code::NotFound
    );
}

#[tokio::test]
async fn history_lists_turns_with_their_raw_messages() {
    let fixture = Fixture::new("test-app");
    let engine = FakeEngine::new(vec![
        Script::Body(text_reply("one")),
        Script::Body(text_reply("two")),
    ]);
    let host = fixture.host(engine.clone());
    let (mut session, mut events) = hello(&host, &fixture.token, &KEY);
    let id = conversation(&open(&host, &mut session, None, &[]));
    submit(&host, &session, &id, "r1", "first");
    until(&mut events, "turn_finished").await;
    submit(&host, &session, &id, "r2", "second");
    until(&mut events, "turn_finished").await;
    let history: Value = serde_json::from_str(&host.history(&session, &id).unwrap()).unwrap();
    let turns = history["turns"].as_array().unwrap();
    assert_eq!(turns.len(), 2);
    assert_eq!(turns[0]["request_id"], "r1");
    assert_eq!(turns[0]["user"], "first");
    assert_eq!(turns[1]["assistant"][0]["content"][0]["text"], "two");
    assert_eq!(turns[1]["state"], "done");
    // The second request replays the first exchange.
    let body = &engine.seen.lock().unwrap()[1].body;
    assert!(body.contains(r#""messages":[{"role":"user","content":"first"},{"role":"assistant","content":[{"type":"text","text":"one"}]},{"role":"user","content":"second"}]"#), "{body}");
}
