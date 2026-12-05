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
        "[[tools]]\nname = \"*\"\nkind = \"read\"\nuntrusted = true\n[[tools.overrides]]\nnames = [\"send_mail\"]\nkind = \"egress\"\n",
    )
    .unwrap_err();
    assert_eq!(error.code, Code::ProfileInvalid);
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
