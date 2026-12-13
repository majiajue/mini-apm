//! Normalize application log records at the collector boundary, independently of the shipper.
use regex::Regex;
use serde_json::{Value, json};
use std::{borrow::Cow, sync::LazyLock};

const MASK: &str = "[REDACTED]";
const STORED_MESSAGE_BYTES: usize = 2048;

static HEADERS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?im)(\b(?:authorization|proxy-authorization|cookie|set-cookie)\b["']?\s*[:=][ \t]*)[^\r\n]+"#).unwrap()
});

static FIELDS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r#"(?i)((?:\b(?:password|passwd|pwd|token|(?:access|refresh|id)[_-]?token|api[_-]?key|"#,
        r#"client[_-]?secret|secret|session[_-]?id|credit[_-]?card|card[_-]?number|"#,
        r#"bank[_-]?account|email|phone|mobile|national[_-]?id)\b|密码|口令|令牌|手机号|邮箱|身份证号|银行卡号)"#,
        r#"["']?\s*[:=]\s*)(?:\[REDACTED\]|"(?:\\.|[^"\\])*(?:"|$)|'(?:\\.|[^'\\])*(?:'|$)|[^\s,;&}\]]+)"#,
    )).unwrap()
});

static CREDENTIALS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\b(?:bearer|basic)[ \t]+[A-Za-z0-9._~+/-]{4,}=*|\beyJ[A-Za-z0-9_-]+\.[A-Za-z0-9_-]+\.[A-Za-z0-9_-]+").unwrap()
});

static URL_USERINFO: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)(\b[a-z][a-z0-9+.-]*://)[^/@\s]+@").unwrap());

static EMAIL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)[A-Z0-9.!#$%&'*+/=?^`{|}~-]+@[A-Z0-9-]+(?:\.[A-Z0-9-]+)+").unwrap()
});

static CHINESE_PII: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\b(?:1[3-9][0-9]{9}|[0-9]{17}[0-9Xx])\b").unwrap());

pub(super) fn sensitive_key(key: &str) -> bool {
    let key: String = key
        .chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect();
    matches!(
        key.as_str(),
        "password"
            | "passwd"
            | "pwd"
            | "token"
            | "accesstoken"
            | "refreshtoken"
            | "idtoken"
            | "apikey"
            | "clientsecret"
            | "secret"
            | "sessionid"
            | "authorization"
            | "proxyauthorization"
            | "cookie"
            | "setcookie"
            | "creditcard"
            | "cardnumber"
            | "bankaccount"
            | "email"
            | "phone"
            | "mobile"
            | "nationalid"
            | "密码"
            | "口令"
            | "令牌"
            | "手机号"
            | "邮箱"
            | "身份证号"
            | "银行卡号"
    )
}

fn text(input: &str) -> String {
    let mut text = input.to_owned();
    for (pattern, replacement) in [
        (&*HEADERS, "${1}[REDACTED]"),
        (&*FIELDS, "${1}[REDACTED]"),
        (&*URL_USERINFO, "${1}[REDACTED]@"),
        (&*CREDENTIALS, MASK),
        (&*EMAIL, MASK),
        (&*CHINESE_PII, MASK),
    ] {
        if let Cow::Owned(next) = pattern.replace_all(&text, replacement) {
            text = next;
        }
    }
    text
}

fn scrub_json(value: &mut Value) {
    match value {
        Value::Object(map) => {
            for (name, value) in map {
                if sensitive_key(name) {
                    *value = json!(MASK);
                } else {
                    scrub_json(value);
                }
            }
        }
        Value::Array(values) => values.iter_mut().for_each(scrub_json),
        Value::String(s) => *s = text(s),
        _ => {}
    }
}

fn bounded(mut value: String, limit: usize) -> String {
    value.truncate(value.floor_char_boundary(limit.min(value.len())));
    value
}

pub fn message(input: &str) -> String {
    if input.trim_start().starts_with(['{', '['])
        && let Ok(mut value) = serde_json::from_str::<Value>(input)
    {
        scrub_json(&mut value);
        return bounded(value.to_string(), STORED_MESSAGE_BYTES);
    }
    bounded(text(input), STORED_MESSAGE_BYTES)
}

pub fn logger(input: &str) -> String {
    bounded(text(input), 256)
}

pub fn span_text(input: &str, limit: usize) -> String {
    bounded(text(input), limit)
}

pub fn application_batch(input: &Value) -> Value {
    // Input has already passed validation. Persist only the fields of the application log contract.
    let entries: Vec<_> = input["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| {
            json!({
                "traceId":row["traceId"],"spanId":row["spanId"],"eventId":row["eventId"],
                "timestamp":row["timestamp"],"level":row["level"],
                "service":row["service"].as_str().map(logger),"instance":row["instance"].as_str().map(logger),
                "logger":logger(row["logger"].as_str().unwrap()),
                "message":message(row["message"].as_str().unwrap())
            })
        })
        .collect();
    json!({"entries":entries})
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redacts_nested_and_text_credentials_before_truncation() {
        let structured = message(
            r#"{"message":"contact qa@example.test","ctx":{"access_token":"mock-access","手机号":13800138000},"status":500}"#,
        );
        assert!(structured.contains("status"));
        assert!(!structured.contains("qa@example.test"));
        assert!(!structured.contains("mock-access"));
        assert!(!structured.contains("13800138000"));
        let line = message(
            "failed password='fixture secret' api_key=fixture-key user=qa@example.test 手机号=13800138000 Authorization: Bearer demo-header",
        );
        for value in [
            "fixture secret",
            "fixture-key",
            "qa@example.test",
            "13800138000",
            "demo-header",
        ] {
            assert!(!line.contains(value));
        }
        assert!(line.starts_with("failed password=[REDACTED]"));
        assert_eq!(message(&line), line);
        assert_eq!(
            message("Order processing failed for order 1"),
            "Order processing failed for order 1"
        );
    }
}
