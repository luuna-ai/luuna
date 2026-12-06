//! Profiles: deny by default, the lethal-trifecta guard, and narrowing that never widens.
mod support;

use luuna_agent::host::OpenRequest;
use luuna_agent::profile::{Profile, ToolKind};
use luuna_agent::Code;
use support::*;

const BASE: &str = r#"profile = "p"
providers = ["anthropic"]
models = ["m1", "m2"]
max_tool_rounds = 3
max_output_tokens = 500
"#;

fn parse(tools: &str) -> Result<Profile, luuna_agent::AgentError> {
    Profile::parse(&format!("{BASE}{tools}"), "p")
}

#[test]
fn a_profile_without_rules_allows_no_tool() {
    let profile = parse("").unwrap();
    assert!(profile.classify("search_notes").is_none());
}

#[test]
fn exact_rules_allow_only_their_names() {
    let profile = parse("[[tools]]\nname = \"search_notes\"\nkind = \"read\"\n").unwrap();
    assert_eq!(
        profile.classify("search_notes").unwrap().kind,
        ToolKind::Read
    );
    assert!(profile.classify("read_note").is_none());
}

#[test]
fn the_trifecta_fails_to_load() {
    // A read (private data), an untrusted tool and an egress tool.
    let error = parse(
        "[[tools]]\nname = \"search_notes\"\nkind = \"read\"\nuntrusted = true\n[[tools]]\nname = \"fetch_url\"\nkind = \"egress\"\n",
    )
    .unwrap_err();
    assert_eq!(error.code, Code::ProfileInvalid);
    assert!(error.message.contains("trifecta"));
    // Through an override under `*` as well.
    let error = parse(
        "[[tools]]\nname = \"*\"\nkind = \"read\"\n[[tools.overrides]]\nnames = [\"send_mail\"]\nkind = \"egress\"\nuntrusted = true\n",
    )
    .unwrap_err();
    assert_eq!(error.code, Code::ProfileInvalid);
    assert!(error.message.contains("trifecta"));
    // Two legs are allowed.
    parse("[[tools]]\nname = \"fetch_url\"\nkind = \"egress\"\n[[tools]]\nname = \"read_note\"\nkind = \"read\"\n").unwrap();
}

#[test]
fn malformed_profiles_fail_to_load() {
    for (text, name) in [
        (format!("{BASE}unknown_field = 1\n"), "p"),
        (BASE.replace("\"anthropic\"", "\"openrouter\""), "p"),
        (BASE.replace("max_tool_rounds = 3", "max_tool_rounds = 0"), "p"),
        (BASE.to_string(), "other-name"),
        (format!("{BASE}[[tools]]\nname = \"a\"\nkind = \"read\"\n[[tools]]\nname = \"a\"\nkind = \"write\"\n"), "p"),
    ] {
        assert_eq!(Profile::parse(&text, name).unwrap_err().code, Code::ProfileInvalid, "{text}");
    }
}

#[test]
fn limits_are_clamped_never_widened() {
    let profile = parse("").unwrap();
    assert_eq!(profile.clamp_output_tokens(None).unwrap(), 500);
    assert_eq!(profile.clamp_output_tokens(Some(100)).unwrap(), 100);
    assert_eq!(profile.clamp_output_tokens(Some(100_000)).unwrap(), 500);
    assert_eq!(
        profile.clamp_output_tokens(Some(0)).unwrap_err().code,
        Code::BadRequest
    );
    assert!(profile.check_model("m2").is_ok());
    assert_eq!(
        profile.check_model("bigger-model").unwrap_err().code,
        Code::BadRequest
    );
}

#[tokio::test]
async fn open_refuses_a_tool_the_profile_does_not_allow() {
    let fixture = Fixture::new("deny-app");
    std::fs::write(
        fixture.paths.profiles.join("deny-app.toml"),
        "profile = \"deny-app\"\nproviders = [\"anthropic\"]\nmodels = [\"claude-sonnet-5-5\"]\nmax_tool_rounds = 2\nmax_output_tokens = 100\n[[tools]]\nname = \"search_notes\"\nkind = \"read\"\n",
    )
    .unwrap();
    let host = fixture.host(FakeEngine::new(vec![]));
    let (mut session, _events) = hello(&host, &fixture.token, &KEY);
    let error = host
        .open(
            &mut session,
            open_request(None, &["search_notes", "delete_everything"]),
        )
        .unwrap_err();
    assert_eq!(error.code, Code::ToolNotAllowed);
    assert!(error.message.contains("delete_everything"));
    assert!(!error.message.contains("search_notes"));
    // Fewer tools (narrowing) is fine.
    host.open(&mut session, open_request(None, &["search_notes"]))
        .unwrap();
    host.open(&mut session, open_request(None, &[])).unwrap();
}

#[tokio::test]
async fn open_clamps_output_and_refuses_other_models() {
    let fixture = Fixture::new("test-app");
    let engine = FakeEngine::new(vec![Script::Body(text_reply("ok"))]);
    let host = fixture.host(engine.clone());
    let (mut session, mut events) = hello(&host, &fixture.token, &KEY);
    let mut request = open_request(None, &[]);
    request.model = "claude-opus-5-5".into();
    assert_eq!(
        host.open(&mut session, request).unwrap_err().code,
        Code::BadRequest
    );
    let request = OpenRequest {
        max_output_tokens: Some(999_999),
        ..open_request(None, &[])
    };
    let (reply, _) = host.open(&mut session, request).unwrap();
    let id = serde_json::from_str::<serde_json::Value>(&reply).unwrap()["conversation_id"]
        .as_str()
        .unwrap()
        .to_string();
    submit(&host, &session, &id, "r1", "hi");
    until(&mut events, "turn_finished").await;
    let body = &engine.seen.lock().unwrap()[0].body;
    assert!(body.contains("\"max_tokens\":1000"), "{body}");
}

#[test]
fn a_wildcard_rule_may_not_be_untrusted() {
    // Amendment A8: untrusted tools are listed by name.
    let error = parse("[[tools]]\nname = \"*\"\nkind = \"read\"\nuntrusted = true\n").unwrap_err();
    assert_eq!(error.code, Code::ProfileInvalid);
    assert!(error.message.contains("untrusted"), "{}", error.message);
    parse("[[tools]]\nname = \"*\"\nkind = \"read\"\n").unwrap();
    parse("[[tools]]\nname = \"read_note\"\nkind = \"read\"\nuntrusted = true\n").unwrap();
}

#[tokio::test]
async fn tool_definitions_carry_only_name_description_and_schema() {
    // Amendment A7: a `type` (a provider server tool) or any other field is refused at open, and
    // the definitions sent to the model are rebuilt from the three allowed fields.
    let fixture = Fixture::new("test-app");
    let engine = FakeEngine::new(vec![Script::Body(text_reply("ok"))]);
    let host = fixture.host(engine.clone());
    let (mut session, mut events) = hello(&host, &fixture.token, &KEY);
    for extra in [
        r#""type":"web_search_20250305""#,
        r#""strict":true"#,
        r#""cache_control":{"type":"ephemeral"}"#,
    ] {
        let mut request = open_request(None, &[]);
        request.tools = vec![serde_json::value::RawValue::from_string(format!(
            r#"{{"name":"search","description":"d","input_schema":{{"type":"object"}},{extra}}}"#
        ))
        .unwrap()];
        assert_eq!(
            host.open(&mut session, request).unwrap_err().code,
            Code::BadRequest,
            "{extra}"
        );
    }
    let id = serde_json::from_str::<serde_json::Value>(
        &host
            .open(&mut session, open_request(None, &["search"]))
            .unwrap()
            .0,
    )
    .unwrap()["conversation_id"]
        .as_str()
        .unwrap()
        .to_string();
    submit(&host, &session, &id, "r1", "q");
    until(&mut events, "turn_finished").await;
    let body: serde_json::Value =
        serde_json::from_str(&engine.seen.lock().unwrap()[0].body).unwrap();
    let mut keys: Vec<_> = body["tools"][0]
        .as_object()
        .unwrap()
        .keys()
        .cloned()
        .collect();
    keys.sort();
    assert_eq!(keys, ["description", "input_schema", "name"]);
}

#[tokio::test]
async fn open_max_tool_rounds_narrows_the_profile_and_is_stored() {
    // Amendment A1: clamped to 1..=profile (test-app allows 2), stored with the conversation.
    let fixture = Fixture::new("test-app");
    let engine = FakeEngine::new(vec![
        Script::Body(tool_reply(&[("t1", "search", "{}")])),
        Script::Body(text_reply("answer")),
    ]);
    let host = fixture.host(engine.clone());
    let (mut session, _events) = hello(&host, &fixture.token, &KEY);
    let mut request = open_request(None, &["search"]);
    request.max_tool_rounds = Some(1);
    let (reply, _) = host.open(&mut session, request).unwrap();
    let id = serde_json::from_str::<serde_json::Value>(&reply).unwrap()["conversation_id"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(
        query(&fixture.paths, "SELECT max_tool_rounds FROM conversations")[0][0],
        "1"
    );
    // Reopened without the field (a new connection after a restart): the stored limit holds,
    // and it is not part of the fingerprint.
    let (mut again, mut events) = hello(&host, &fixture.token, &KEY);
    host.open(&mut again, open_request(Some(&id), &["search"]))
        .unwrap();
    submit(&host, &again, &id, "r1", "q");
    let call = until(&mut events, "tool_call").await.pop().unwrap();
    tool_result(
        &host,
        &again,
        &id,
        "t1",
        call["park_token"].as_str().unwrap(),
        "r",
    )
    .unwrap();
    until(&mut events, "turn_finished").await;
    let seen = engine.seen.lock().unwrap().clone();
    assert_eq!(
        seen.iter().map(|s| s.tools_disabled).collect::<Vec<_>>(),
        [false, true],
        "one tool round, then the last request"
    );
    // A value above the profile's limit is clamped to it; 0 to 1.
    let mut request = open_request(Some(&id), &["search"]);
    request.max_tool_rounds = Some(50);
    host.open(&mut again, request).unwrap();
    let mut request = open_request(Some(&id), &["search"]);
    request.max_tool_rounds = Some(0);
    host.open(&mut again, request).unwrap();
}
