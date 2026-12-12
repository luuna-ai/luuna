//! One credential detector for Luuna (ADR 0091).
//!
//! [`line_finding`] is the pre-push policy's rule for one line of text; the
//! push check, explore's command filter, repair prompts, Pi's diagnostics and
//! stored check excerpts all use it, through [`redact`] where the text is
//! kept or sent rather than refused. A finding names a rule, never the
//! matched text.

fn token_run(bytes: &[u8], from: usize, allowed: impl Fn(u8) -> bool) -> usize {
    bytes[from..].iter().take_while(|b| allowed(**b)).count()
}

fn is_token_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'-'
}

/// Known credential prefixes: the prefix followed by at least `min` token
/// characters. Each entry is (prefix, minimum length after it, label).
const PREFIXED_TOKENS: &[(&str, usize, &str)] = &[
    ("ghp_", 36, "a GitHub personal access token"),
    ("gho_", 36, "a GitHub OAuth token"),
    ("ghu_", 36, "a GitHub user-to-server token"),
    ("ghs_", 36, "a GitHub server token"),
    ("ghr_", 36, "a GitHub refresh token"),
    ("github_pat_", 22, "a GitHub fine-grained token"),
    ("xoxb-", 10, "a Slack bot token"),
    ("xoxp-", 10, "a Slack user token"),
    ("xoxa-", 10, "a Slack token"),
    ("xoxr-", 10, "a Slack token"),
    ("xoxs-", 10, "a Slack token"),
    ("sk-ant-", 20, "an Anthropic API key"),
    ("sk-", 20, "an API secret key"),
    ("sk_live_", 16, "a Stripe live secret key"),
    ("rk_live_", 16, "a Stripe live restricted key"),
    ("npm_", 36, "an npm access token"),
    ("AIza", 35, "a Google API key"),
    ("AKIA", 16, "an AWS access key ID"),
    ("ASIA", 16, "an AWS temporary access key ID"),
    ("glpat-", 20, "a GitLab personal access token"),
    ("xapp-", 20, "a Slack app token"),
    ("hf_", 30, "a Hugging Face token"),
    ("pypi-", 30, "a PyPI upload token"),
];

/// Identifiers whose assigned literal is a credential by name.
const SECRET_IDENTIFIERS: &[&str] = &[
    "password",
    "passwd",
    "secret",
    "token",
    "apikey",
    "api_key",
    "api-key",
    "access_key",
    "accesskey",
    "private_key",
    "privatekey",
    "client_secret",
    "auth_token",
    "authtoken",
];

/// Text that marks a value as a placeholder, a reference to the environment
/// or documentation rather than a credential.
const PLACEHOLDER_MARKERS: &[&str] = &[
    "${",
    "{{",
    "<",
    ">",
    "process.env",
    "os.environ",
    "getenv",
    "env(",
    "example",
    "placeholder",
    "your",
    "changeme",
    "xxxx",
    "****",
    "redacted",
    "dummy",
    "sample",
    "secretsmanager",
];

fn looks_like_placeholder(value: &str) -> bool {
    let lower = value.to_ascii_lowercase();
    PLACEHOLDER_MARKERS
        .iter()
        .any(|marker| lower.contains(marker))
        || matches!(lower.as_str(), "null" | "none" | "true" | "false")
}

/// A test fixture named as one: `fixture-` or `fixture_` followed by words
/// without digits (`fixture-access-token`). A random value behind the prefix
/// (`fixture-Xk9f2mQ8vL3pR7wZa1b2`) carries digits and stays a candidate, and
/// `fixture` elsewhere in a value marks nothing (PR #149's review).
fn named_fixture(value: &str) -> bool {
    let lower = value.to_ascii_lowercase();
    ["fixture-", "fixture_"].iter().any(|prefix| {
        lower.strip_prefix(prefix).is_some_and(|rest| {
            rest.chars()
                .all(|c| c.is_ascii_lowercase() || c == '-' || c == '_')
        })
    })
}

/// An identifier as code writes it: a letter or `_`, then letters, digits
/// and `_`. Returns its length at the start of `text`, 0 if none.
fn identifier_len(text: &str) -> usize {
    let bytes = text.as_bytes();
    if !bytes
        .first()
        .is_some_and(|b| b.is_ascii_alphabetic() || *b == b'_')
    {
        return 0;
    }
    1 + token_run(bytes, 1, |b| b.is_ascii_alphanumeric() || b == b'_')
}

/// A name as people write one in code: not credential-shaped, with at most
/// one run of digits, and digits only where a word ends (`oauth2_token`,
/// `sha256Hash`, `token2`), where generated values scatter digits through
/// the name (`er9zjI6sV`, `r30dlxc`).
fn code_name(name: &str) -> bool {
    let bytes = name.as_bytes();
    let digit_runs = bytes
        .split(|b| !b.is_ascii_digit())
        .filter(|run| !run.is_empty())
        .count();
    let digit_inside_word = bytes
        .windows(2)
        .any(|pair| pair[0].is_ascii_digit() && pair[1].is_ascii_lowercase());
    digit_runs <= 1 && !digit_inside_word && !credential_shaped(name)
}

/// Postfix operators code puts after a name: `!` and `?` (Swift, Kotlin,
/// TypeScript unwraps) and an empty call `()`. Returns the bytes taken.
fn postfix_len(text: &str) -> usize {
    let mut taken = 0;
    loop {
        let rest = &text[taken..];
        if rest.starts_with("()") {
            taken += 2;
        } else if rest.starts_with('!') || rest.starts_with('?') {
            taken += 1;
        } else {
            return taken;
        }
    }
}

/// Reads `.name` members with their postfixes from the start of `text`,
/// each name an identifier that is not credential-shaped on its own.
/// Returns the bytes taken, or `None` when a member is not such a name.
fn members_len(text: &str) -> Option<usize> {
    let mut taken = 0;
    while text[taken..].starts_with('.') {
        let name = identifier_len(&text[taken + 1..]);
        if name == 0 || !code_name(&text[taken + 1..taken + 1 + name]) {
            return None;
        }
        taken += 1 + name;
        taken += postfix_len(&text[taken..]);
    }
    Some(taken)
}

/// An unquoted value that reads as code, not as a literal (luuna-3b99): a
/// name or member chain (`replacement`, `model.luunaWorkToken`,
/// `self.token!`, `makeToken()`), optionally closed by the call or
/// brackets around it and continued by the enclosing expression
/// (`replacement))`, `supplied).get()`), optionally ending in `,` or `;`.
///
/// It cannot be a literal credential: its first name starts with a
/// lowercase letter or `_`, as a variable does (a capitalised passphrase such
/// as `Correct.Horse.Battery.Staple` is not code), every name reads as one
/// ([`code_name`], so not `xk9f2mQ8vL3pR7wZa1b2`), and nothing else
/// may appear in it, so `admin:Pa55w0rd99`, `Summer!2024xyzQ` and
/// `prod,Xk9f2mQ8vL3pR7wZa1b2` are not code.
fn code_read(value: &str) -> bool {
    let first = identifier_len(value);
    if first == 0
        || !value.starts_with(|c: char| c.is_ascii_lowercase() || c == '_')
        || !code_name(&value[..first])
    {
        return false;
    }
    let mut at = first + postfix_len(&value[first..]);
    let Some(members) = members_len(&value[at..]) else {
        return false;
    };
    at += members;
    // The enclosing expression: closers, then more members, repeatedly.
    while value[at..].starts_with([')', ']', '}']) {
        at += 1 + postfix_len(&value[at + 1..]);
        let Some(members) = members_len(&value[at..]) else {
            return false;
        };
        at += members;
    }
    matches!(&value[at..], "" | "," | ";")
}

/// A literal that could be a credential: at least 12 characters, no
/// whitespace, mixing letters and digits (or punctuation typical of
/// generated secrets); a long mixed-case value needs only one of either.
fn credential_shaped(value: &str) -> bool {
    let value = value.trim_matches(|c| c == '"' || c == '\'' || c == '`' || c == ',' || c == ';');
    if value.len() < 12
        || value.chars().any(char::is_whitespace)
        || looks_like_placeholder(value)
        || named_fixture(value)
    {
        return false;
    }
    let letters = value.chars().filter(|c| c.is_ascii_alphabetic()).count();
    let digits = value.chars().filter(|c| c.is_ascii_digit()).count();
    let symbols = value.chars().filter(|c| !c.is_ascii_alphanumeric()).count();
    let mixed_case = value.chars().any(|c| c.is_ascii_uppercase())
        && value.chars().any(|c| c.is_ascii_lowercase());
    letters > 0
        && (digits >= 2
            || symbols >= 2
            || (value.len() >= 20 && mixed_case && digits + symbols >= 1))
}

/// A `key = value` / `key: value` assignment whose key ends in a secret
/// identifier and whose value is a credential-shaped literal. With
/// `skip_code`, an unquoted value that reads as code ([`code_read`]) is not
/// a literal when it is written as code writes it: after `= ` or `: ` with
/// a space, or as a call argument (`f(token=x)`, `f(a, token:x)`). Config
/// files write `KEY=value` with no space, so those values stay literals.
fn secret_assignment(line: &str, shaped: fn(&str) -> bool, skip_code: bool) -> bool {
    let bytes = line.as_bytes();
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'=' || bytes[index] == b':' {
            // The key may be quoted (JSON, YAML); the identifier is its last
            // run of identifier characters, found on a character boundary so
            // a multibyte character before it cannot split a code point.
            let key = line[..index].trim_end().trim_end_matches(['"', '\'']);
            let key_end = key
                .char_indices()
                .rev()
                .find(|(_, c)| !(c.is_ascii_alphanumeric() || *c == '_' || *c == '-' || *c == '.'))
                .map_or(0, |(at, c)| at + c.len_utf8());
            let identifier = key[key_end..].to_ascii_lowercase();
            if !identifier.is_empty()
                && SECRET_IDENTIFIERS
                    .iter()
                    .any(|name| identifier.ends_with(name))
            {
                let after = &line[index + 1..];
                let mut rest = after.trim_start();
                if rest.starts_with('=') {
                    // `==` comparisons are never assignments.
                    index += 1;
                    continue;
                }
                let spaced = rest.len() < after.len();
                let argument = key[..key_end].trim_end().ends_with(['(', ',']);
                let unquoted = !rest.starts_with(['"', '\'']);
                if let Some(stripped) = rest.strip_prefix("\"") {
                    rest = stripped.split('"').next().unwrap_or_default();
                } else if let Some(stripped) = rest.strip_prefix('\'') {
                    rest = stripped.split('\'').next().unwrap_or_default();
                } else {
                    rest = rest.split_whitespace().next().unwrap_or_default();
                }
                if skip_code && unquoted && (spaced || argument) && code_read(rest) {
                    index += 1;
                    continue;
                }
                if shaped(rest) {
                    return true;
                }
            }
        }
        index += 1;
    }
    false
}

/// `scheme://user:password@host` with a real-looking password.
fn url_credential(line: &str) -> bool {
    let mut search = 0;
    while let Some(at) = line[search..].find("://") {
        let start = search + at + 3;
        let authority_end = line[start..]
            .find(|c: char| c == '/' || c.is_whitespace() || c == '"' || c == '\'' || c == ')')
            .map_or(line.len(), |end| start + end);
        let authority = &line[start..authority_end];
        if let Some((userinfo, _)) = authority.rsplit_once('@') {
            if let Some((_, password)) = userinfo.split_once(':') {
                if password.len() >= 8 && !looks_like_placeholder(password) {
                    return true;
                }
            }
        }
        search = start;
    }
    false
}

fn jwt(line: &str) -> bool {
    let bytes = line.as_bytes();
    let mut from = 0;
    while let Some(at) = line[from..].find("eyJ") {
        let start = from + at;
        let first = token_run(bytes, start, is_token_byte);
        if first >= 13 && bytes.get(start + first) == Some(&b'.') {
            let second_start = start + first + 1;
            if line[second_start..].starts_with("eyJ") {
                let second = token_run(bytes, second_start, is_token_byte);
                if second >= 13 && bytes.get(second_start + second) == Some(&b'.') {
                    return true;
                }
            }
        }
        from = start + 3;
    }
    false
}

fn prefixed_token(line: &str) -> Option<&'static str> {
    let bytes = line.as_bytes();
    for (prefix, min, label) in PREFIXED_TOKENS {
        let mut from = 0;
        while let Some(at) = line[from..].find(prefix) {
            let start = from + at;
            let preceded_by_token = start > 0 && is_token_byte(bytes[start - 1]);
            let run = token_run(bytes, start + prefix.len(), is_token_byte);
            if !preceded_by_token && run >= *min {
                return Some(label);
            }
            from = start + prefix.len();
        }
    }
    None
}

/// A value as headers and config files write it: the run of token
/// characters at the start of `text`. Placeholders and environment
/// references (`$TOKEN`, `${TOKEN}`, `<token>`) start with a character
/// outside the run and so are empty.
fn literal_value(text: &str) -> &str {
    let end = text
        .find(|c: char| {
            !(c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '~' | '+' | '/' | '='))
        })
        .unwrap_or(text.len());
    &text[..end]
}

/// `Authorization: Bearer <value>` (or Basic, Token, Digest), in a header,
/// a log line or a JSON string, and a bare `Bearer <value>`.
fn authorization_credential(line: &str) -> bool {
    let lower = line.to_ascii_lowercase();
    let mut from = 0;
    while let Some(at) = lower[from..].find("authorization") {
        let start = from + at + "authorization".len();
        let rest = lower[start..].trim_start_matches(['"', '\'']).trim_start();
        if let Some(rest) = rest.strip_prefix(':').or_else(|| rest.strip_prefix('=')) {
            let rest = rest.trim_start().trim_start_matches(['"', '\'']);
            for scheme in ["bearer ", "basic ", "token ", "digest "] {
                if let Some(value) = rest.strip_prefix(scheme) {
                    let offset = line.len() - value.len();
                    let value = literal_value(line[offset..].trim_start());
                    if value.len() >= 3 && !looks_like_placeholder(value) {
                        return true;
                    }
                }
            }
        }
        from = start;
    }
    let mut from = 0;
    while let Some(at) = lower[from..].find("bearer ") {
        let start = from + at;
        let boundary = start == 0 || !lower.as_bytes()[start - 1].is_ascii_alphanumeric();
        let value = literal_value(line[start + "bearer ".len()..].trim_start());
        if boundary && credential_shaped(value) {
            return true;
        }
        from = start + "bearer ".len();
    }
    false
}

/// An npm, Yarn or pip registry credential: `_authToken=`, `_auth=` or
/// `_password=` with a literal value, whatever its length.
fn registry_credential(line: &str) -> bool {
    let lower = line.to_ascii_lowercase();
    ["_authtoken=", "_auth=", "_password="].iter().any(|key| {
        lower.match_indices(key).any(|(at, _)| {
            let value = literal_value(line[at + key.len()..].trim_start_matches(['"', '\'']));
            !value.is_empty() && !looks_like_placeholder(value)
        })
    })
}

/// Any literal of 8 or more characters, as a value assigned to a
/// secret-named key: the looser rule [`redact`] adds to [`line_finding`].
/// Text that leaves the machine or is stored loses `password=hunter22`
/// too, while a push is refused only for a credential-shaped value.
fn assigned_value(value: &str) -> bool {
    let value = value.trim_matches(|c| c == '"' || c == '\'' || c == '`' || c == ',' || c == ';');
    value.len() >= 8 && !value.chars().any(char::is_whitespace) && !looks_like_placeholder(value)
}

/// `Bearer <value>` with any literal of 8 or more characters, whatever its
/// mix of characters: the looser bearer rule [`redact`] adds, as Pi's old
/// diagnostic redactor had (`Bearer abcdefghijklmnop`).
fn bearer_value(line: &str) -> bool {
    let lower = line.to_ascii_lowercase();
    lower.match_indices("bearer ").any(|(at, _)| {
        let boundary = at == 0 || !lower.as_bytes()[at - 1].is_ascii_alphanumeric();
        let value = literal_value(line[at + "bearer ".len()..].trim_start());
        boundary && value.len() >= 8 && !looks_like_placeholder(value)
    })
}

/// The rule one line violates, if any. `known` holds exact credential
/// values this runtime was configured with; their presence is reported by
/// rule only.
pub fn line_finding(line: &str, known: &[String]) -> Option<(&'static str, &'static str)> {
    if known
        .iter()
        .any(|secret| !secret.is_empty() && line.contains(secret.as_str()))
    {
        return Some((
            "known-credential",
            "a credential value configured for this runtime",
        ));
    }
    if line.contains("-----BEGIN ") && line.contains("PRIVATE KEY-----") {
        return Some(("private-key", "a private key block"));
    }
    if line.contains("PuTTY-User-Key-File") {
        return Some(("private-key", "a PuTTY private key file"));
    }
    if let Some(label) = prefixed_token(line) {
        return Some(("credential-token", label));
    }
    if jwt(line) {
        return Some(("credential-token", "a signed JSON web token"));
    }
    if authorization_credential(line) {
        return Some(("authorization", "a credential in an authorization header"));
    }
    if registry_credential(line) {
        return Some(("secret-assignment", "a package registry credential"));
    }
    if url_credential(line) {
        return Some(("url-credential", "a password inside a URL"));
    }
    if secret_assignment(line, credential_shaped, true) {
        return Some((
            "secret-assignment",
            "a credential-shaped literal assigned to a secret-named key",
        ));
    }
    None
}

/// Replaces the userinfo of every URL (`scheme://user:pass@host`) with a
/// marker, whatever the credential, so a check that prints a credential-bearing
/// URL does not forward it.
fn redact_url_userinfo(text: &str) -> String {
    let mut output = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find("://") {
        let (head, tail) = rest.split_at(at + 3);
        output.push_str(head);
        let end = tail
            .find(|c: char| {
                matches!(c, '/' | '?' | '#') || c.is_whitespace() || c == '"' || c == '\''
            })
            .unwrap_or(tail.len());
        match tail[..end].rfind('@') {
            Some(i) => {
                output.push_str("[redacted userinfo]");
                output.push_str(&tail[i..end]);
            }
            None => output.push_str(&tail[..end]),
        }
        rest = &tail[end..];
    }
    output.push_str(rest);
    output
}

/// Removes credentials from text before it leaves the machine or is stored:
/// the configured values `known` (longest first, raw and JSON-escaped), URL
/// userinfo, private key blocks, then every line [`line_finding`] flags or
/// that assigns any 8-character literal to a secret-named key, replaced
/// whole. Best effort (ADR 0009): native checks run with host
/// permissions, so the manifest the developer confirmed remains the boundary
/// on what a check may read.
pub fn redact(text: &str, known: &[String]) -> String {
    let mut output = text.to_owned();
    // Longest values first and deduplicated: replacing a shorter value that is a
    // prefix of a longer one would otherwise leave the longer one's remainder
    // in the clear (`abcdefgh` before `abcdefgh-suffix` yields `[…]-suffix`).
    let mut ordered: Vec<&str> = known
        .iter()
        .map(String::as_str)
        .filter(|secret| !secret.is_empty())
        .collect();
    ordered.sort_by(|a, b| b.len().cmp(&a.len()).then_with(|| a.cmp(b)));
    ordered.dedup();
    for secret in ordered {
        if output.contains(secret) {
            output = output.replace(secret, "[redacted credential]");
        }
    }
    output = redact_url_userinfo(&output);
    output = redact_pem_blocks(&output);
    let output = output
        .split('\n')
        .map(|line| {
            if line_finding(line, &[]).is_some()
                || secret_assignment(line, assigned_value, false)
                || bearer_value(line)
            {
                "[redacted token-like line]"
            } else {
                line
            }
        })
        .collect::<Vec<_>>()
        .join("\n");
    scrub_remaining(output, known)
}

/// Final guard over redacted text: a configured value that is part of a
/// replacement marker (`redacted`, `credential`), that forms across a marker
/// boundary, or that survives in JSON-escaped form is deleted outright until
/// none remains. Each deletion shortens the text, so the loop terminates, and
/// it ends only when no value (raw or JSON-escaped) occurs anywhere.
pub fn scrub_remaining(mut output: String, known: &[String]) -> String {
    let mut forms: Vec<String> = known
        .iter()
        .filter(|secret| !secret.is_empty())
        .flat_map(|secret| {
            let escaped = serde_json::to_string(secret).unwrap_or_default();
            let escaped = escaped
                .strip_prefix('"')
                .and_then(|inner| inner.strip_suffix('"'))
                .unwrap_or_default()
                .to_owned();
            [secret.clone(), escaped]
        })
        .filter(|form| !form.is_empty())
        .collect();
    forms.sort_by(|a, b| b.len().cmp(&a.len()).then_with(|| a.cmp(b)));
    forms.dedup();
    while let Some(form) = forms.iter().find(|form| output.contains(form.as_str())) {
        output = output.replace(form.as_str(), "");
    }
    output
}

/// Removes every `-----BEGIN … PRIVATE KEY-----` block through its matching
/// `-----END … PRIVATE KEY-----` line, or to the end of the text when the
/// block is cut off by the quoted tail.
pub fn redact_pem_blocks(text: &str) -> String {
    const REPLACEMENT: &str = "[redacted private key]";
    // Line by line, tracking the open block's label: a block closes only at an
    // END line with the same label (`-----BEGIN RSA PRIVATE KEY-----` is not
    // closed by `-----END EC PRIVATE KEY-----` or a certificate's END), and a
    // block still open at the end of the text is removed to the end.
    let mut output = String::with_capacity(text.len());
    let mut open: Option<String> = None;
    let mut seen_begin = false;
    for line in text.split_inclusive('\n') {
        if let Some(label) = &open {
            if let Some((_, end, found)) = pem_marker(line, "END") {
                if &found == label {
                    output.push_str(REPLACEMENT);
                    output.push_str(&line[end..]);
                    open = None;
                }
            }
            continue;
        }
        if let Some((start, _, label)) = pem_marker(line, "BEGIN") {
            output.push_str(&line[..start]);
            open = Some(label);
            seen_begin = true;
            continue;
        }
        // The text starts inside a block whose BEGIN line was cut off: remove
        // everything up to its END line.
        if let Some((_, end, _)) = pem_marker(line, "END") {
            if !seen_begin {
                output.clear();
                output.push_str(REPLACEMENT);
                output.push_str(&line[end..]);
                seen_begin = true;
                continue;
            }
        }
        output.push_str(line);
    }
    if open.is_some() {
        output.push_str(REPLACEMENT);
    }
    output
}

/// A private-key PEM marker of `kind` (`BEGIN` or `END`) in `line`: its start
/// offset, the offset just past its closing dashes, and its label
/// (`RSA PRIVATE KEY`, `PRIVATE KEY`, ...).
pub fn pem_marker(line: &str, kind: &str) -> Option<(usize, usize, String)> {
    let tag = format!("-----{kind} ");
    let start = line.find(&tag)?;
    let rest = &line[start + tag.len()..];
    let close = rest.find("-----")?;
    let label = &rest[..close];
    label
        .ends_with("PRIVATE KEY")
        .then(|| (start, start + tag.len() + close + 5, label.to_owned()))
}

#[cfg(test)]
mod tests {
    use super::*;

    const NONE: &[String] = &[];

    #[test]
    fn the_reviews_examples_are_found_and_redacted() {
        // ADR 0091: each of these passed one of the old, weaker filters.
        for line in [
            r#""client_secret": "s3cr3tvalue1234""#,
            "token=eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMjM0NTY3ODkwIn0.c2lnbmF0dXJl",
            r#"{"apiKey": "abcd1234efgh5678"}"#,
            "Authorization: Bearer ghp_0123456789abcdefghijklmnopqrstuvwxyz0123",
        ] {
            assert!(line_finding(line, NONE).is_some(), "{line}");
            assert_eq!(
                redact(&format!("before\n{line}\nafter"), NONE),
                "before\n[redacted token-like line]\nafter",
                "{line}"
            );
        }
    }

    #[test]
    fn every_shape_the_old_output_filter_found_is_still_found() {
        for line in [
            "aws key AKIAIOSFODNN7EXAMPLE",
            "ASIAIOSFODNN7EXAMPLE",
            "token=ghs_16C7e42F292c6912E7710c838347Ae178B4a",
            "ghu_16C7e42F292c6912E7710c838347Ae178B4a",
            "github_pat_11ABCDEFG0123456789_abcdefghijklmnop",
            "sk_live_4eC39HqLyjWDarjtT1zdp7dc",
            "rk_live_4eC39HqLyjWDarjtT1zdp7dc",
            "npm_aB3dE5gH7jK9mN1pQ3sT5vW7yZ9bC1dE3fG5",
            "hf_aB3dE5gH7jK9mN1pQ3sT5vW7yZ9bC1dE3f",
            "xapp-1-A0123456789-0123456789012-abc",
            "pypi-AgEIcHlwaS5vcmcCJDAwMDAwMDAwLTAwMDAtMDAwMA",
            "token sk-abcdefghijklmnopqrstuvwxyz0123",
            "Authorization: Basic dXNlcjpwYXNz",
            "authorization: token abc",
            "Authorization: Bearer abcdefghijklmnop",
            "\"authorization\": \"Bearer abc123def456ghi789\"",
            "curl -H 'Bearer Xk9f2mQ8vL3pR7wZq1'",
            "aws_secret_access_key = wJalrXUtnFEMI/K7MDENG",
            "//registry.npmjs.org/:_authToken=abc",
        ] {
            assert!(line_finding(line, NONE).is_some(), "{line}");
        }
        for line in [
            "sk-1 is a label",
            "task-abcdefghijklmnopqrstuvwxyz",
            "disk-usage report line for the whole volume",
            "AKIA is a prefix",
            "ASIAN market data",
            "the npm_config_cache setting",
            "test result: ok. 3 passed",
            "unexpected token in JSON at position 3",
            "Error: No API key found for provider \"openai\"; set OPENAI_API_KEY",
            "headers: { Authorization: token }",
            "\"Authorization\": \"Bearer \" + token,",
            "Authorization: Bearer ${GITHUB_TOKEN}",
            "Authorization: Bearer <token>",
            "//registry.npmjs.org/:_authToken=${NPM_TOKEN}",
            "the bearer of this letter",
            "password: changeme-please-now",
        ] {
            assert!(line_finding(line, NONE).is_none(), "{line}");
        }
    }

    #[test]
    fn a_code_read_is_not_a_secret_assignment() {
        // luuna-c843, luuna-3f88, luuna-08e1, luuna-3b99: an unquoted
        // expression after a secret-named key or label is code, not a
        // literal; each line here was refused at publish.
        for line in [
            "let oldToken = model.luunaWorkToken",
            "XCTAssertNil(model.connectLuuna(origin: first.description, token: replacement))",
            "let effective = try settings.save(origin: first, token: supplied).get()",
            "let token = config.api_token",
            "api_token = config.api_token",
            "connect(token=config.api_token)",
            "    token: config.api_token,",
            "    token: settings.storedToken.clone(),",
            "store(token: self.storedToken!)",
            "let secret = model.token?.value ?? fallback",
            "let token = makeSessionToken()",
            "unmatched.key = \"fixture-old\"",
            "tokens(second).key = \"fixture-b\"",
            "token = \"fixture-old\"",
            "token = \"fixture-access-token\"",
        ] {
            assert!(line_finding(line, NONE).is_none(), "{line}");
        }
    }

    #[test]
    fn a_credential_that_looks_partly_like_code_is_still_found() {
        // The review of PR #149: main finds each of these, and a fix for
        // code reads must keep finding them.
        for line in [
            "password: admin:Pa55w0rd99",
            "password=Summer!2024xyzQ",
            "API_TOKEN=prod,Xk9f2mQ8vL3pR7wZa1b2",
            "token: Bearer:Xk9f2mQ8vL3pR7wZa1b2",
            "token = \"mockA8f9k2l3m4n5p6q7\"",
            "secret = \"Xk9fake2mQ8vL3pR7wZa\"",
            "client_secret=Correct.Horse.Battery.Staple",
            "token: \"Xk9f2mQ8vL3pR7wZa1b2\"",
            "token = \"fixture-Xk9f2mQ8vL3pR7wZa1b2\"",
            // Unquoted, shaped like identifiers or calls, but credentials.
            "password=correct.horse.battery.staple",
            "PASSWORD=summer!2024xyzq",
            "token = xk9f2mQ8vL3pR7wZa1b2",
            "token: config.Xk9f2mQ8vL3pR7wZa1b2",
            "token: abc)Xk9f2mQ8vL3pR7",
            "api_key: Xk9f2mQ8vL3pR7wZa1b2",
            "password = hunter2hunter2xx",
            "token = r30dlxc_.l2Tn",
            "secret: zDgA.er9zjI6sV!",
        ] {
            assert!(line_finding(line, NONE).is_some(), "{line}");
        }
    }

    #[test]
    fn redaction_removes_known_values_userinfo_and_key_blocks() {
        let known = vec!["configured-provider-value".to_owned()];
        let text = "ok line\nkey=configured-provider-value\nproxy=https://user:hunter22@proxy.invalid:8080/path\n-----BEGIN RSA PRIVATE KEY-----\nMIIE\n-----END RSA PRIVATE KEY-----\ndone";
        assert_eq!(
            redact(text, &known),
            "ok line\nkey=[redacted credential]\nproxy=https://[redacted userinfo]@proxy.invalid:8080/path\n[redacted private key]\ndone"
        );
        assert_eq!(
            redact("x\n-----BEGIN PRIVATE KEY-----\nMIIE", NONE),
            "x\n[redacted private key]"
        );
        // Short or plain secret-named values a push would allow are still
        // removed from text that is stored or sent.
        for line in [
            "password=hunter22",
            "client_secret=abcdefgh123",
            "password=CorrectHorseBatteryStaple",
            "request failed: Bearer abcdefghijklmnop rejected",
            "Error: login failed with {\"token\": \"abcdefgh\"}",
        ] {
            assert_eq!(
                redact(&format!("{line}\nok"), NONE),
                "[redacted token-like line]\nok",
                "{line}"
            );
        }
        for kept in [
            "password=${PASSWORD}",
            "token: string;",
            "set OPENAI_API_KEY",
            "password=short",
        ] {
            assert_eq!(redact(kept, NONE), kept);
        }
        // What redaction leaves never carries a finding.
        let out = redact("a\napi_key = \"Xk9f2mQ8vL3pR7wZ\"\nb", NONE);
        assert!(
            out.lines().all(|line| line_finding(line, NONE).is_none()),
            "{out}"
        );
    }
}
