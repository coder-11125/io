//! Secret redaction: credentials found in tool output are replaced before
//! the model sees them, before the turn is saved to the session database,
//! and before anything reaches the audit log.
//!
//! Detection is by shape: provider key prefixes (`sk-ant-…`, `AKIA…`,
//! `ghp_…`, `xoxb-…`, `AIza…`, `sk_live_…`, …), PEM private-key blocks, JWTs,
//! and `UPPER_CASE_NAME=value` assignments whose name says key, secret, token
//! or password and whose value looks like one (mixed letters and digits, at
//! least 8 characters). Each match becomes `[REDACTED <kind>]`; for an
//! assignment the name stays so the model knows what was there.
//!
//! The model therefore cannot quote a secret back in an `edit` — an
//! `old_string` containing the marker simply won't match the file. That is
//! the intended trade: it can still edit around the secret.
//!
//! On by default; `[security] redact_secrets = false` turns it off.

use regex::Regex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::OnceLock;

static ENABLED: AtomicBool = AtomicBool::new(true);

/// Turn redaction on or off for the whole process (agents and sub-agents
/// alike).
pub fn set_enabled(on: bool) {
    ENABLED.store(on, Ordering::Relaxed);
}

pub fn enabled() -> bool {
    ENABLED.load(Ordering::Relaxed)
}

struct Pattern {
    kind: &'static str,
    re: Regex,
    /// For assignments: the capture group holding the name, which is kept.
    keep_group: Option<usize>,
}

fn patterns() -> &'static [Pattern] {
    static P: OnceLock<Vec<Pattern>> = OnceLock::new();
    P.get_or_init(|| {
        let p = |kind, re: &str| Pattern {
            kind,
            re: Regex::new(re).expect("valid redaction pattern"),
            keep_group: None,
        };
        vec![
            p(
                "private key",
                r"-----BEGIN [A-Z0-9 ]*PRIVATE KEY-----[\s\S]*?(?:-----END [A-Z0-9 ]*PRIVATE KEY-----|\z)",
            ),
            p("anthropic key", r"\bsk-ant-[A-Za-z0-9_\-]{20,}"),
            p("openai key", r"\bsk-(?:proj-|svcacct-|admin-)?[A-Za-z0-9_\-]{20,}"),
            p("aws access key", r"\b(?:AKIA|ASIA)[0-9A-Z]{16}\b"),
            p("github token", r"\b(?:gh[pousr]_[A-Za-z0-9]{36,}|github_pat_[A-Za-z0-9_]{40,})"),
            p("gitlab token", r"\bglpat-[A-Za-z0-9_\-]{20,}"),
            p("slack token", r"\bxox[abposr]-[A-Za-z0-9\-]{10,}"),
            p("google api key", r"\bAIza[0-9A-Za-z_\-]{35}"),
            p("stripe key", r"\b(?:sk|rk)_(?:live|test)_[0-9A-Za-z]{16,}"),
            p("huggingface token", r"\bhf_[A-Za-z0-9]{30,}"),
            p("npm token", r"\bnpm_[A-Za-z0-9]{36}\b"),
            p(
                "jwt",
                r"\beyJ[A-Za-z0-9_\-]{10,}\.eyJ[A-Za-z0-9_\-]{10,}\.[A-Za-z0-9_\-]{10,}",
            ),
            p(
                "password in url",
                r"\b[a-z][a-z0-9+.\-]*://[^\s:/@]+:[^\s@/]{3,}@",
            ),
            Pattern {
                kind: "secret",
                // NAME=value, NAME: value, NAME = "value" — names in upper
                // case only, so code like `let token = get_token();` stays.
                re: Regex::new(
                    r#"\b([A-Z][A-Z0-9_]*(?:API_KEY|APIKEY|SECRET|TOKEN|PASSWORD|PASSWD|PRIVATE_KEY|ACCESS_KEY)[A-Z0-9_]*)(\s*[=:]\s*["']?)([A-Za-z0-9_\-./+=~]{8,})"#,
                )
                .expect("valid redaction pattern"),
                keep_group: Some(1),
            },
        ]
    })
}

/// A value from a `NAME=value` match that really looks like a credential:
/// letters and digits mixed, not a variable reference or placeholder.
fn looks_secret(value: &str) -> bool {
    let has_digit = value.chars().any(|c| c.is_ascii_digit());
    let has_alpha = value.chars().any(|c| c.is_ascii_alphabetic());
    let lower = value.to_ascii_lowercase();
    has_digit
        && has_alpha
        && !lower.starts_with("your")
        && !lower.contains("xxxx")
        && !lower.contains("example")
        && !lower.contains("changeme")
}

/// `text` with secrets replaced, and how many were found.
pub fn redact(text: &str) -> (String, usize) {
    let mut out = text.to_string();
    let mut count = 0;
    for pat in patterns() {
        if !pat.re.is_match(&out) {
            continue;
        }
        let replaced = pat.re.replace_all(&out, |caps: &regex::Captures| {
            let whole = &caps[0];
            if whole.starts_with("[REDACTED") {
                return whole.to_string();
            }
            match pat.keep_group {
                Some(name) => {
                    let value = &caps[3];
                    if !looks_secret(value) {
                        return whole.to_string();
                    }
                    count += 1;
                    format!("{}{}[REDACTED {}]", &caps[name], &caps[2], pat.kind)
                }
                None if pat.kind == "password in url" => {
                    // Keep the scheme and user, drop the password.
                    count += 1;
                    let colon = whole.rfind(':').unwrap_or(whole.len());
                    format!("{}:[REDACTED password]@", &whole[..colon])
                }
                None => {
                    count += 1;
                    format!("[REDACTED {}]", pat.kind)
                }
            }
        });
        out = replaced.into_owned();
    }
    (out, count)
}

/// [`redact`] when redaction is on, appending a note for the model when
/// anything was hidden.
pub fn redact_tool_output(text: String) -> String {
    if !enabled() {
        return text;
    }
    let (out, n) = redact(&text);
    if n == 0 {
        return text;
    }
    format!(
        "{out}\n\n[io hid {n} secret value(s) in this output. The real file or output is \
         unchanged; edit around the [REDACTED …] markers rather than quoting them.]"
    )
}

/// Redact every string inside a JSON value (for the audit log).
pub fn redact_json(value: &serde_json::Value) -> serde_json::Value {
    match value {
        serde_json::Value::String(s) => serde_json::Value::String(redact(s).0),
        serde_json::Value::Array(a) => a.iter().map(redact_json).collect(),
        serde_json::Value::Object(m) => m
            .iter()
            .map(|(k, v)| (k.clone(), redact_json(v)))
            .collect::<serde_json::Map<_, _>>()
            .into(),
        other => other.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn r(s: &str) -> String {
        redact(s).0
    }

    #[test]
    fn provider_keys_are_hidden() {
        let cases = [
            (
                "sk-ant-api03-abcdefghijklmnopqrstuvwxyz0123",
                "anthropic key",
            ),
            ("sk-proj-abcdefghijklmnopqrstuv0123456789", "openai key"),
            ("AKIAIOSFODNN7EXAMPLE", "aws access key"),
            ("ghp_abcdefghijklmnopqrstuvwxyz0123456789AB", "github token"),
            ("xoxb-1234567890-abcdefghij", "slack token"),
            ("AIzaSyA1234567890abcdefghijklmnopqrstuv", "google api key"),
            ("sk_live_abcdefghijklmnop1234", "stripe key"),
            ("glpat-abcdefghij1234567890", "gitlab token"),
        ];
        for (secret, kind) in cases {
            let text = format!("key: {secret} end");
            assert_eq!(r(&text), format!("key: [REDACTED {kind}] end"), "{secret}");
        }
    }

    #[test]
    fn private_keys_and_jwts_are_hidden() {
        let pem = "a\n-----BEGIN OPENSSH PRIVATE KEY-----\nb3BlbnNzaC1rZXk\nAAAA\n-----END OPENSSH PRIVATE KEY-----\nz";
        assert_eq!(r(pem), "a\n[REDACTED private key]\nz");
        let jwt = "Bearer eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMjM0NTY3ODkwIn0.dozjgNryP4J3jVmNHl0w5N_XgL0n3I9PlFUP0THsR8U";
        assert_eq!(r(jwt), "Bearer [REDACTED jwt]");
    }

    #[test]
    fn assignments_keep_the_name_and_hide_the_value() {
        assert_eq!(
            r("DATABASE_PASSWORD=hunter2hunter2\nPORT=5432"),
            "DATABASE_PASSWORD=[REDACTED secret]\nPORT=5432"
        );
        assert_eq!(
            r("export STRIPE_SECRET = \"abc123def456ghi\""),
            "export STRIPE_SECRET = \"[REDACTED secret]\""
        );
        assert_eq!(
            r("postgres://app:s3cretpw@db:5432/x"),
            "postgres://app:[REDACTED password]@db:5432/x"
        );
    }

    #[test]
    fn code_and_placeholders_are_left_alone() {
        for text in [
            "let token = get_token();",
            "api_key_env = \"ANTHROPIC_API_KEY\"",
            "const API_KEY_ENV: &str = \"OPENAI_API_KEY\";",
            "OPENAI_API_KEY=your-key-here",
            "GITHUB_TOKEN=${{ secrets.GITHUB_TOKEN }}",
            "SECRET_KEY=changeme123",
            "API_TOKEN=xxxxxxxx1",
            "the sk-learn library",
            "https://example.com/path",
        ] {
            assert_eq!(r(text), text);
        }
    }

    #[test]
    fn redaction_counts_and_is_idempotent() {
        let text = "A=1 sk-ant-api03-abcdefghijklmnopqrstuvwxyz0123 and AKIAIOSFODNN7EXAMPLE";
        let (once, n) = redact(text);
        assert_eq!(n, 2);
        let (twice, m) = redact(&once);
        assert_eq!((twice, m), (once, 0));
    }

    #[test]
    fn tool_output_gets_a_note_only_when_something_was_hidden() {
        assert_eq!(redact_tool_output("plain".into()), "plain");
        let out = redact_tool_output("AKIAIOSFODNN7EXAMPLE".into());
        assert!(out.starts_with("[REDACTED aws access key]"));
        assert!(out.contains("hid 1 secret"));
    }

    #[test]
    fn json_strings_are_redacted_recursively() {
        let v = serde_json::json!({"command": "curl -H 'x: sk-ant-api03-abcdefghijklmnopqrstuvwxyz0123'", "n": 1, "a": ["AKIAIOSFODNN7EXAMPLE"]});
        let out = redact_json(&v);
        assert_eq!(out["command"], "curl -H 'x: [REDACTED anthropic key]'");
        assert_eq!(out["a"][0], "[REDACTED aws access key]");
        assert_eq!(out["n"], 1);
    }
}
