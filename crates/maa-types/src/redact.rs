//! Token/secret redaction shared by logs, traces, errors and CLI output.
//!
//! The daemon discovery bearer token must never appear in logs, traces, events or
//! CLI output. We redact both structured fields and free-form strings (including
//! `Bearer <token>` fragments and JSON-like `"token": "..."` patterns).

use serde_json::Value;

pub const REDACTED: &str = "***";

pub fn is_sensitive_key(key: &str) -> bool {
    let k = key.to_ascii_lowercase();
    let compact: String = k.chars().filter(|&c| c != '_' && c != '-').collect();
    k.contains("token")
        || k.contains("authorization")
        || k.contains("password")
        || compact.contains("writekey")
        || compact == "leaseid"
        || compact.ends_with("leaseid")
        || k.contains("secret")
}

/// Recursively redacts sensitive object keys and inline secret strings in a JSON value.
pub fn redact_value(value: &Value) -> Value {
    match value {
        Value::Object(map) => {
            let mut out = serde_json::Map::with_capacity(map.len());
            for (k, v) in map {
                if is_sensitive_key(k) {
                    out.insert(k.clone(), Value::String(REDACTED.to_string()));
                } else {
                    out.insert(k.clone(), redact_value(v));
                }
            }
            Value::Object(out)
        }
        Value::Array(items) => Value::Array(items.iter().map(redact_value).collect()),
        Value::String(s) => Value::String(redact_text(s)),
        other => other.clone(),
    }
}

fn is_boundary(b: u8) -> bool {
    b.is_ascii_whitespace() || matches!(b, b'"' | b'\'' | b',' | b'}' | b']' | b';' | b'&')
}

/// Redacts `Bearer <token>` fragments and `"token"/"authorization"` key/value snippets in text.
pub fn redact_text(input: &str) -> String {
    let mut s = redact_bearer(input);
    for key in [
        "token",
        "authorization",
        "password",
        "secret",
        "write_key",
        "write-key",
        "writekey",
        "lease_id",
        "lease-id",
        "leaseid",
    ] {
        s = redact_key_snippets(&s, key);
    }
    s
}

fn redact_bearer(input: &str) -> String {
    let bytes = input.as_bytes();
    let lower = input.to_ascii_lowercase();
    let needle = "bearer";
    let mut out = String::with_capacity(input.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if let Some(pos) = lower[i..].find(needle) {
            let start = i + pos;
            let after = start + needle.len();
            let before_ok = start == 0 || !bytes[start - 1].is_ascii_alphanumeric();
            let mut ws = after;
            while ws < bytes.len() && matches!(bytes[ws], b' ' | b'\t') {
                ws += 1;
            }
            if !before_ok || ws == after {
                out.push_str(&input[i..after]);
                i = after;
                continue;
            }
            out.push_str(&input[i..ws]);
            out.push_str(REDACTED);
            let mut j = ws;
            while j < bytes.len() && !is_boundary(bytes[j]) {
                j += 1;
            }
            i = j;
        } else {
            out.push_str(&input[i..]);
            break;
        }
    }
    out
}

fn redact_key_snippets(input: &str, key: &str) -> String {
    let bytes = input.as_bytes();
    let lower = input.to_ascii_lowercase();
    let mut out = String::with_capacity(input.len());
    let mut i = 0usize;
    while i < bytes.len() {
        let Some(pos) = lower[i..].find(key) else {
            out.push_str(&input[i..]);
            break;
        };
        let kstart = i + pos;
        let kend = kstart + key.len();
        let before_ok = kstart == 0
            || !bytes[kstart - 1].is_ascii_alphanumeric()
            || (bytes[kstart - 1].is_ascii_lowercase() && bytes[kstart].is_ascii_uppercase());
        // Skip an optional closing quote for `"key": ...` or `'key': ...` style.
        let mut p = kend;
        if p < bytes.len() && matches!(bytes[p], b'"' | b'\'') {
            p += 1;
        }
        while p < bytes.len() && bytes[p].is_ascii_whitespace() {
            p += 1;
        }
        let sep = p < bytes.len() && matches!(bytes[p], b':' | b'=');
        if !before_ok || !sep {
            out.push_str(&input[i..kend]);
            i = kend;
            continue;
        }
        p += 1;
        while p < bytes.len() && bytes[p].is_ascii_whitespace() {
            p += 1;
        }
        // Copy key + optional quote + separator + whitespace verbatim.
        out.push_str(&input[i..p]);
        if p >= bytes.len() {
            out.push_str(REDACTED);
            i = p;
            continue;
        }
        if matches!(bytes[p], b'"' | b'\'') {
            let quote = bytes[p];
            let vstart = p + 1;
            let mut vend = vstart;
            while vend < bytes.len() && bytes[vend] != quote {
                vend += 1;
            }
            out.push(quote as char);
            out.push_str(REDACTED);
            if vend < bytes.len() {
                out.push(quote as char);
                i = vend + 1;
            } else {
                i = bytes.len();
            }
        } else if input[p..].to_ascii_lowercase().starts_with("bearer")
            && p + 6 < bytes.len()
            && matches!(bytes[p + 6], b' ' | b'\t')
        {
            // The bearer pass already rewrote `Bearer <token>` to `Bearer ***`;
            // keep that informative form instead of redacting the word `Bearer`.
            let mut ws = p + 6;
            while ws < bytes.len() && matches!(bytes[ws], b' ' | b'\t') {
                ws += 1;
            }
            out.push_str(&input[p..ws]);
            p = ws;
            let vstart = p;
            while p < bytes.len() && !is_boundary(bytes[p]) {
                p += 1;
            }
            out.push_str(&input[vstart..p]);
            i = p;
        } else {
            let vstart = p;
            while p < bytes.len() && !is_boundary(bytes[p]) {
                p += 1;
            }
            let _had = p > vstart;
            out.push_str(REDACTED);
            i = p;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn redacts_bearer_and_json_fields() {
        let token = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
        let s = format!("Authorization: Bearer {token} failed");
        let r = redact_text(&s);
        assert!(!r.contains(token), "{r}");
        assert_eq!(r, "Authorization: Bearer *** failed");

        let v = json!({"token": token, "nested": {"authorization": format!("Bearer {token}")}, "ok": 1});
        let rv = redact_value(&v);
        let text = rv.to_string();
        assert!(!text.contains(token), "{text}");
        assert_eq!(rv["token"], "***");
        assert_eq!(rv["nested"]["authorization"], "***");
        assert_eq!(rv["ok"], 1);

        let s2 = format!(r#"{{"token": "{token}", "x": 1}}"#);
        let r2 = redact_text(&s2);
        assert!(!r2.contains(token), "{r2}");
        assert_eq!(r2, r#"{"token": "***", "x": 1}"#);

        let v2 = json!({"write_key": token, "lease_id": "lease-secret", "ok": 1});
        let text2 = redact_value(&v2).to_string();
        assert!(
            !text2.contains(token) && !text2.contains("lease-secret"),
            "{text2}"
        );
        let s3 = format!("write_key={token} lease_id=lease-secret");
        let r3 = redact_text(&s3);
        assert!(!r3.contains(token) && !r3.contains("lease-secret"), "{r3}");
    }

    #[test]
    fn redacts_prefixed_write_key_and_token_names() {
        for text in [
            "ai_write_key=sk-ai-secret-123",
            "MAA_RS_AI_WRITE_KEY=sk-env-secret-456",
            "access_token=tok-access-secret-789",
        ] {
            let r = redact_text(text);
            assert!(r.contains("***"), "{r}");
            for secret in [
                "sk-ai-secret-123",
                "sk-env-secret-456",
                "tok-access-secret-789",
            ] {
                assert!(!r.contains(secret), "{r}");
            }
            assert!(
                r.starts_with(text.split('=').next().unwrap()),
                "keeps the key name: {r}"
            );
        }
    }

    #[test]
    fn redacts_multispace_bearer_single_quoted_keys_and_camelcase_keys() {
        let s1 = "Authorization: Bearer   secret-multi-space failed";
        let r1 = redact_text(s1);
        assert!(!r1.contains("secret-multi-space"), "{r1}");
        assert_eq!(r1, "Authorization: Bearer   *** failed");

        let s2 = "Bearer\tsecret-tab-tok done";
        let r2 = redact_text(s2);
        assert!(!r2.contains("secret-tab-tok"), "{r2}");
        assert_eq!(r2, "Bearer\t*** done");

        let s3 = "{'token': 'sq-tok-1', 'password': 'sq-pw-2'}";
        let r3 = redact_text(s3);
        assert!(!r3.contains("sq-tok-1") && !r3.contains("sq-pw-2"), "{r3}");

        for (text, secret) in [
            ("accessToken=camel-tok-1", "camel-tok-1"),
            ("writeKey=camel-wk-2", "camel-wk-2"),
            ("aiWriteKey=camel-wk-3", "camel-wk-3"),
            ("leaseId=camel-lease-4", "camel-lease-4"),
            (r#"{"apiSecret": "camel-sec-5"}"#, "camel-sec-5"),
        ] {
            let r = redact_text(text);
            assert!(!r.contains(secret), "leaked secret in {r}");
            assert!(r.contains("***"), "missing redaction in {r}");
        }

        let v = json!({
            "writeKey": "wk-val",
            "aiWriteKey": "wk-val-2",
            "leaseId": "lease-val",
            "ok": 42
        });
        let rv = redact_value(&v);
        assert_eq!(rv["writeKey"], "***");
        assert_eq!(rv["aiWriteKey"], "***");
        assert_eq!(rv["leaseId"], "***");
        assert_eq!(rv["ok"], 42);
    }
}
