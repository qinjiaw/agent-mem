use once_cell::sync::Lazy;
use regex::Regex;

struct RedactRule {
    re: Regex,
    replacement: &'static str,
}

static REDACT_RULES: Lazy<Vec<RedactRule>> = Lazy::new(|| {
    vec![
        RedactRule {
            re: Regex::new(
                r"-----BEGIN [A-Z0-9 ]+ PRIVATE KEY-----[\s\S]*?-----END [A-Z0-9 ]+ PRIVATE KEY-----",
            )
            .unwrap(),
            replacement: "[REDACTED_PRIVATE_KEY]",
        },
        RedactRule {
            re: Regex::new(r"\b(sk-proj-[A-Za-z0-9_\-]{16,}|sk-ant-[A-Za-z0-9_\-]{16,}|sk-[A-Za-z0-9_\-]{20,})\b")
                .unwrap(),
            replacement: "[REDACTED_API_KEY]",
        },
        RedactRule {
            re: Regex::new(r"\bAIza[0-9A-Za-z_\-]{20,}\b").unwrap(),
            replacement: "[REDACTED_GOOGLE_KEY]",
        },
        RedactRule {
            re: Regex::new(r"\b(ghp_[A-Za-z0-9]{20,}|github_pat_[A-Za-z0-9_]{20,})\b").unwrap(),
            replacement: "[REDACTED_GH_TOKEN]",
        },
        RedactRule {
            re: Regex::new(r"\bxox[baprs]-[A-Za-z0-9\-]{10,}\b").unwrap(),
            replacement: "[REDACTED_SLACK_TOKEN]",
        },
        RedactRule {
            re: Regex::new(r"(?i)(Bearer\s+)[A-Za-z0-9._\-]{20,}").unwrap(),
            replacement: "${1}[REDACTED_TOKEN]",
        },
        RedactRule {
            re: Regex::new(
                r#"(?i)((?:api[_-]?key|access[_-]?token|secret[_-]?key|csrf[_-]?token|password|passwd|auth[_-]?token)\s*[:=]\s*['"]?)([^\s'",;]{12,})"#,
            )
            .unwrap(),
            replacement: "${1}[REDACTED]",
        },
    ]
});

static TAG_CLEANUP: Lazy<Vec<Regex>> = Lazy::new(|| {
    vec![
        Regex::new(r"(?is)<ADDITIONAL_METADATA>[\s\S]*?</ADDITIONAL_METADATA>").unwrap(),
        Regex::new(r"(?is)<USER_SETTINGS_CHANGE>[\s\S]*?</USER_SETTINGS_CHANGE>").unwrap(),
        Regex::new(r"(?is)<SYSTEM_MESSAGE>[\s\S]*?</SYSTEM_MESSAGE>").unwrap(),
        Regex::new(r"(?i)</?USER_REQUEST>").unwrap(),
    ]
});

static MULTI_NEWLINE: Lazy<Regex> = Lazy::new(|| Regex::new(r"\n{3,}").unwrap());

/// Redact obvious secrets; returns (redacted_text, was_redacted).
pub fn redact_text(text: &str) -> (String, bool) {
    let mut out = text.to_string();
    let mut changed = false;
    for rule in REDACT_RULES.iter() {
        let next = rule.re.replace_all(&out, rule.replacement);
        if next != out {
            changed = true;
            out = next.into_owned();
        }
    }
    (out, changed)
}

pub fn clean_user_text(text: &str) -> String {
    let mut out = text.to_string();
    for re in TAG_CLEANUP.iter() {
        out = re.replace_all(&out, "").into_owned();
    }
    out = MULTI_NEWLINE.replace_all(&out, "\n\n").into_owned();
    let (redacted, _) = redact_text(out.trim());
    redacted
}

pub fn truncate_chars(text: &str, max_chars: usize) -> String {
    let chars: Vec<char> = text.chars().collect();
    if chars.len() <= max_chars {
        return text.to_string();
    }
    if max_chars < 64 {
        return chars[..max_chars].iter().collect();
    }
    let head = (max_chars as f64 * 0.72) as usize;
    let tail = max_chars.saturating_sub(head + 28);
    if tail < 20 {
        let mut s: String = chars[..max_chars.saturating_sub(15)].iter().collect();
        s.push_str("\n...[truncated]");
        return s;
    }
    let h: String = chars[..head].iter().collect();
    let t: String = chars[chars.len() - tail..].iter().collect();
    format!("{}\n...[middle truncated]...\n{}", h.trim_end(), t.trim_start())
}

pub fn truncate_single_line(text: &str, max_chars: usize) -> String {
    let flat = text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    let chars: Vec<char> = flat.chars().collect();
    if chars.len() <= max_chars {
        flat
    } else {
        let mut s: String = chars[..max_chars.saturating_sub(3)].iter().collect();
        s.push_str("...");
        s
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redacts_common_secrets_and_preserves_benign_text() {
        let sample = "key=sk-proj-abcdefghijklmnopqrstuvwxyz1234 bearer Bearer tok_abcdefghij1234567890 ok";
        let (out, changed) = redact_text(sample);
        assert!(changed);
        assert!(out.contains("[REDACTED_API_KEY]"));
        assert!(out.contains("Bearer [REDACTED_TOKEN]"));
        assert!(!out.contains("abcdefghijklmnopqrstuvwxyz1234"));

        let benign = "Normal architecture note about SQLite WAL and Tantivy.";
        let (out2, changed2) = redact_text(benign);
        assert!(!changed2);
        assert_eq!(out2, benign);
    }

    #[test]
    fn strips_wrapper_tags_from_user_text() {
        let raw = "<USER_REQUEST>Hello world</USER_REQUEST><ADDITIONAL_METADATA>time=now</ADDITIONAL_METADATA>";
        assert_eq!(clean_user_text(raw), "Hello world");
    }
}
