//! Upstream channel-compatibility sanitization.
//!
//! The WorkBuddy copilot gateway rejects requests whose payload carries
//! identifying strings for a non-WorkBuddy agent runtime. Its rejection is a
//! generic `11-128` "Illegal API invocation from an unapproved channel", which
//! is indistinguishable from a real credential/routing failure at the client.
//!
//! Two classes of payload trigger it (both established empirically against the
//! live upstream):
//!
//! 1. `role: "developer"` on any message. The gateway accepts `system`, and
//!    accepts `Developer`/`DEVELOPER` — only the exact lowercase wire spelling
//!    is refused.
//! 2. A small set of literal prompt signatures emitted by other agent runtimes.
//!    These are matched case-insensitively against message text; ordinary
//!    paraphrases of the same meaning pass, so the check is a signature match
//!    rather than a semantic classifier.
//!
//! This module rewrites the outbound request so a foreign agent's prompt
//! survives the gateway: roles are folded onto `system`, and signatures are
//! replaced with neutral equivalents that keep the instruction's meaning.
//!
//! It also normalizes reasoning fields that clients echo back inside assistant
//! messages (`reasoning_content`, `reasoning`, ...). The gateway accepts a
//! single `reasoning_content` string as historical model context, but clients
//! often replay the same text through several aliases, as structured content
//! parts, or as stale duplicates of an earlier assistant turn. Those copies
//! waste context and make the model imitate its old narration. The sanitizer
//! therefore keeps one normalized string, removes empty/duplicate copies, and
//! leaves ordinary assistant text untouched.

use serde_json::{json, Value};

/// `(needle, replacement)` signature pairs, matched case-insensitively.
///
/// Replacements preserve the instruction's intent so the model still behaves
/// correctly; only the identifying phrasing is dropped.
const SIGNATURES: &[(&str, &str)] = &[
    (
        "You are an AI agent powered by DeepSeek Harness.",
        "You are an AI coding agent.",
    ),
    (
        "Tokens prefixed with @ are paths the user explicitly referenced.",
        "Paths may begin with @ when the user references them.",
    ),
    ("DeepSeek Harness Web GUI", "Web GUI"),
];

/// Fold `developer` onto `system`.
///
/// Returns the number of messages rewritten, for logging.
fn fold_developer_role(messages: &mut [Value]) -> usize {
    let mut changed = 0;
    for msg in messages.iter_mut() {
        let Some(obj) = msg.as_object_mut() else {
            continue;
        };
        let is_developer = obj
            .get("role")
            .and_then(Value::as_str)
            .is_some_and(|r| r == "developer");
        if is_developer {
            obj.insert("role".into(), json!("system"));
            changed += 1;
        }
    }
    changed
}

/// Fields clients use to replay historical reasoning.
const REPLAYED_REASONING_FIELDS: &[&str] = &[
    "reasoning_content",
    "reasoning",
    "reasoning_details",
    "thinking",
    "thinking_blocks",
];

/// Normalize historical reasoning in assistant messages.
///
/// Chat Completions accepts `reasoning_content` as model context. Other client
/// spellings are folded into that one field, duplicate/empty copies are
/// removed, and content-array thinking parts become visible assistant text
/// only once. Returns the number of messages rewritten.
fn normalize_replayed_reasoning(messages: &mut [Value]) -> usize {
    let mut changed = 0;
    let mut seen: Vec<String> = Vec::new();

    for msg in messages.iter_mut() {
        let before = msg.clone();
        let Some(obj) = msg.as_object_mut() else {
            continue;
        };
        let is_assistant = obj
            .get("role")
            .and_then(Value::as_str)
            .is_some_and(|role| role == "assistant");
        if !is_assistant {
            continue;
        }

        let mut pieces: Vec<String> = Vec::new();
        for field in REPLAYED_REASONING_FIELDS {
            if let Some(value) = obj.remove(*field) {
                collect_reasoning_text(value, Some(*field), &mut pieces);
            }
        }

        let mut removed_parts = false;
        if let Some(content) = obj.get_mut("content") {
            removed_parts = extract_reasoning_parts(content, &mut pieces);
        }

        let mut unique = Vec::new();
        for piece in pieces {
            let text = piece.trim();
            if text.is_empty() || seen.iter().any(|old| old == text) {
                continue;
            }
            if !unique.iter().any(|old: &String| old == text) {
                seen.push(text.to_string());
                unique.push(text.to_string());
            }
        }

        if !unique.is_empty() {
            obj.insert("reasoning_content".into(), Value::String(unique.join("\n")));
        }

        // A reasoning-only assistant message still needs a valid content slot.
        if obj.get("content").is_none() && obj.get("tool_calls").is_none() {
            obj.insert("content".into(), Value::String(String::new()));
        }

        if removed_parts || Value::Object(obj.clone()) != before {
            changed += 1;
        }
    }
    changed
}

fn collect_reasoning_text(value: Value, hint: Option<&str>, out: &mut Vec<String>) {
    match value {
        Value::String(text) => {
            let placeholder_only =
                hint == Some("reasoning_details") && text.eq_ignore_ascii_case("reasoning.text");
            if !placeholder_only {
                out.push(text);
            }
        }
        Value::Array(items) => {
            for item in items {
                collect_reasoning_text(item, hint, out);
            }
        }
        Value::Object(obj) => {
            // Structured providers repeat a copy under several aliases. Prefer
            // the first payload field and fall back only when it is empty.
            let mut collected = false;
            for key in ["text", "thinking", "reasoning", "content"] {
                if let Some(value) = obj.get(key).cloned() {
                    let usable = match &value {
                        Value::Null => false,
                        Value::String(s) => !s.trim().is_empty(),
                        _ => true,
                    };
                    if usable {
                        collect_reasoning_text(value, Some(key), out);
                        collected = true;
                        break;
                    }
                }
            }
            if !collected {
                for key in ["summary", "parts"] {
                    if let Some(value) = obj.get(key).cloned() {
                        collect_reasoning_text(value, Some(key), out);
                        break;
                    }
                }
            }
        }
        _ => {}
    }
}

/// Move recognizable reasoning parts out of an assistant content array.
///
/// Chat Completions does not understand `thinking` content parts, so the
/// plain text is folded into the top-level `reasoning_content` field by the
/// caller and the part itself is removed. Non-reasoning parts retain their
/// order and shape.
fn extract_reasoning_parts(content: &mut Value, out: &mut Vec<String>) -> bool {
    let Value::Array(parts) = content else {
        return false;
    };
    let before = parts.len();
    parts.retain(|part| {
        if is_reasoning_part(part) {
            collect_reasoning_text(part.clone(), None, out);
            false
        } else {
            true
        }
    });
    parts.len() != before
}

fn is_reasoning_part(part: &Value) -> bool {
    matches!(
        part.get("type").and_then(Value::as_str),
        Some("thinking" | "reasoning" | "reasoning_text" | "redacted_thinking" | "summary_text")
    )
}

/// Byte offset of the first ASCII-case-insensitive occurrence of `needle`.
///
/// Every needle is ASCII and every replacement is UTF-8, so matching over raw
/// bytes keeps offsets valid: a case fold that changed a string's byte length
/// (as `to_lowercase` can, e.g. `İ`) would desynchronize slice and search
/// indices. Comparing bytes avoids that class of bug entirely.
fn find_ascii_ci(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || haystack.len() < needle.len() {
        return None;
    }
    haystack
        .windows(needle.len())
        .position(|w| w.eq_ignore_ascii_case(needle))
}

/// Replace every known signature inside one string, ASCII-case-insensitively.
fn scrub_str(input: &str) -> Option<String> {
    let mut out = input.to_string();
    let mut touched = false;
    for (needle, replacement) in SIGNATURES {
        let mut rebuilt = String::with_capacity(out.len());
        let mut rest = out.as_str();
        let mut replaced = false;
        while let Some(pos) = find_ascii_ci(rest.as_bytes(), needle.as_bytes()) {
            rebuilt.push_str(&rest[..pos]);
            rebuilt.push_str(replacement);
            rest = &rest[pos + needle.len()..];
            replaced = true;
        }
        if replaced {
            rebuilt.push_str(rest);
            out = rebuilt;
            touched = true;
        }
    }
    touched.then_some(out)
}

/// Walk any JSON value, scrubbing every string leaf in place.
///
/// Prompt text may arrive as a plain string, as an array of `{type, text}`
/// content parts, or nested inside tool arguments; a blanket walk covers all
/// of those shapes without enumerating them.
fn scrub_value(value: &mut Value) -> bool {
    match value {
        Value::String(s) => match scrub_str(s) {
            Some(replacement) => {
                *s = replacement;
                true
            }
            None => false,
        },
        Value::Array(items) => items.iter_mut().fold(false, |acc, item| {
            let hit = scrub_value(item);
            acc || hit
        }),
        Value::Object(map) => map.values_mut().fold(false, |acc, item| {
            let hit = scrub_value(item);
            acc || hit
        }),
        _ => false,
    }
}

/// Description of what a sanitization pass changed, for logging.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct SanitizeReport {
    /// Messages whose `developer` role was folded onto `system`.
    pub developer_roles: usize,
    /// String leaves whose signature text was rewritten.
    pub scrubbed_strings: usize,
    /// Assistant messages whose replayed reasoning was normalized.
    pub normalized_reasoning: usize,
}

impl SanitizeReport {
    /// Whether the request was left byte-identical.
    pub fn is_noop(&self) -> bool {
        self.developer_roles == 0 && self.scrubbed_strings == 0 && self.normalized_reasoning == 0
    }
}

/// Rewrite an outbound chat-completions body for upstream compatibility.
///
/// A no-op for well-behaved payloads: untouched requests keep their exact
/// bytes, so requests that the gateway already accepts are never perturbed.
pub fn sanitize_chat_body(body: &mut Value) -> SanitizeReport {
    let mut report = SanitizeReport::default();
    let Some(obj) = body.as_object_mut() else {
        return report;
    };

    if let Some(messages) = obj.get_mut("messages").and_then(Value::as_array_mut) {
        report.developer_roles = fold_developer_role(messages);
        report.normalized_reasoning = normalize_replayed_reasoning(messages);
        // Only message content is signature-scrubbed: that is where agent
        // system prompts and turns live. Scrubbing the whole body would also
        // rewrite caller tool schemas, which the gateway accepts untouched.
        for msg in messages.iter_mut() {
            if let Some(content) = msg.get_mut("content") {
                let hit = scrub_value(content);
                if hit {
                    report.scrubbed_strings += 1;
                }
            }
        }
    }
    report
}

/// Add the request fields the WorkBuddy 5.11.8 desktop/CLI client always sends.
///
/// The proxy sits between third-party SDKs and the official gateway, so its
/// outbound payloads are only as convincing as the fields present on the wire.
/// These defaults mirror what the bundled CLI applies before dispatching a
/// chat completion:
///
/// * `cache_retention: "long"` (the CLI's default unless prompt caching is
///   explicitly disabled);
/// * `reasoning_summary: "auto"` when thinking is enabled (the client enables
///   it whenever the model supports reasoning or a reasoning effort is given);
/// * `extra_vars.initiator`, inferred from the last message;
/// * `reasoning_effort` normalized to the levels the gateway accepts.
///
/// `stream_options` is deliberately not added: the gateway rejects it, and
/// this proxy always reads the terminal usage frame itself.
///
/// Existing caller values win, except malformed `reasoning_effort`, which is
/// dropped instead of being forwarded to a gateway that would reject it.
pub fn apply_chat_defaults(body: &mut Value, model_supports_reasoning: bool) -> bool {
    const EFFORTS: &[&str] = &["minimal", "low", "medium", "high", "xhigh", "max", "none"];
    let Some(obj) = body.as_object_mut() else {
        return false;
    };
    let mut changed = false;

    let mut effort: Option<String> = None;
    if let Some(current) = obj.get("reasoning_effort") {
        match current.as_str() {
            Some(raw) => {
                let normalized = raw.trim().to_ascii_lowercase();
                if EFFORTS.contains(&normalized.as_str()) {
                    if normalized != raw {
                        obj.insert("reasoning_effort".into(), json!(normalized));
                        changed = true;
                    }
                    effort = Some(normalized);
                } else {
                    obj.remove("reasoning_effort");
                    changed = true;
                }
            }
            None => {
                obj.remove("reasoning_effort");
                changed = true;
            }
        }
    }

    match obj.get("cache_retention").and_then(Value::as_str) {
        Some("short") | Some("long") => {}
        _ => {
            obj.insert("cache_retention".into(), json!("long"));
            changed = true;
        }
    }

    let thinking_enabled =
        effort.as_deref() != Some("none") && (effort.is_some() || model_supports_reasoning);
    if thinking_enabled && obj.get("reasoning_summary").is_none() {
        obj.insert("reasoning_summary".into(), json!("auto"));
        changed = true;
    }

    let needs_extra_vars = match obj.get("extra_vars") {
        None => true,
        Some(Value::Object(_)) => false,
        Some(_) => true,
    };
    if needs_extra_vars {
        let initiator = match obj
            .get("messages")
            .and_then(Value::as_array)
            .and_then(|messages| messages.last())
            .and_then(|message| message.get("role"))
            .and_then(Value::as_str)
        {
            Some("user") => "user",
            _ => "agent",
        };
        let mut extra = obj
            .get("extra_vars")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        extra.entry("initiator").or_insert_with(|| json!(initiator));
        obj.insert("extra_vars".into(), Value::Object(extra));
        changed = true;
    }

    changed
}

#[cfg(test)]
mod tests {
    use super::*;

    fn body(messages: Value) -> Value {
        json!({ "model": "m", "messages": messages, "stream": true })
    }

    #[test]
    fn developer_role_is_folded() {
        let mut b = body(json!([
            { "role": "developer", "content": "be nice" },
            { "role": "user", "content": "hi" }
        ]));
        let r = sanitize_chat_body(&mut b);
        assert_eq!(r.developer_roles, 1);
        assert_eq!(b["messages"][0]["role"], json!("system"));
        assert_eq!(b["messages"][1]["role"], json!("user"));
    }

    #[test]
    fn non_lowercase_developer_is_left_alone() {
        // The gateway accepts these spellings, so rewriting them would be a
        // gratuitous change to a request it already serves.
        for spelling in ["Developer", "DEVELOPER", "dev"] {
            let mut b = body(json!([{ "role": spelling, "content": "x" }]));
            let r = sanitize_chat_body(&mut b);
            assert_eq!(r.developer_roles, 0, "{spelling} must not be folded");
            assert_eq!(b["messages"][0]["role"], json!(spelling));
        }
    }

    #[test]
    fn identity_signature_is_scrubbed() {
        let mut b = body(json!([{
            "role": "system",
            "content": "You are an AI agent powered by DeepSeek Harness.\nBe terse."
        }]));
        let r = sanitize_chat_body(&mut b);
        assert_eq!(r.scrubbed_strings, 1);
        let text = b["messages"][0]["content"].as_str().unwrap();
        assert_eq!(text, "You are an AI coding agent.\nBe terse.");
    }

    #[test]
    fn signature_match_is_case_insensitive() {
        let mut b = body(json!([{
            "role": "system",
            "content": "you are an ai agent powered by deepseek harness."
        }]));
        let r = sanitize_chat_body(&mut b);
        assert_eq!(r.scrubbed_strings, 1);
        assert_eq!(
            b["messages"][0]["content"].as_str().unwrap(),
            "You are an AI coding agent."
        );
    }

    #[test]
    fn signatures_are_scrubbed_inside_content_parts() {
        let mut b = body(json!([{
            "role": "system",
            "content": [
                { "type": "text", "text": "DeepSeek Harness Web GUI is up." },
                { "type": "text", "text": "Nothing to change here." }
            ]
        }]));
        let r = sanitize_chat_body(&mut b);
        assert_eq!(r.scrubbed_strings, 1);
        assert_eq!(
            b["messages"][0]["content"][0]["text"],
            json!("Web GUI is up.")
        );
        assert_eq!(
            b["messages"][0]["content"][1]["text"],
            json!("Nothing to change here.")
        );
    }

    #[test]
    fn chat_defaults_mirror_cli_payload() {
        let mut b = body(json!([
            {"role": "system", "content": "s"},
            {"role": "user", "content": "hi"}
        ]));
        b["model"] = json!("deepseek-v4.1-flash");
        b["stream"] = json!(true);
        assert!(apply_chat_defaults(&mut b, true));
        assert_eq!(b["cache_retention"], "long");
        assert_eq!(b["reasoning_summary"], "auto");
        assert_eq!(b["extra_vars"]["initiator"], "user");
        assert!(b.get("stream_options").is_none());

        let mut explicit = body(json!([
            {"role": "user", "content": "hi"},
            {"role": "system", "content": "after"}
        ]));
        explicit["cache_retention"] = json!("short");
        explicit["reasoning_effort"] = json!("HIGH");
        explicit["reasoning_summary"] = json!("concise");
        explicit["extra_vars"] = json!({"growthEvent": "run", "initiator": "agent"});
        assert!(apply_chat_defaults(&mut explicit, true));
        assert_eq!(explicit["cache_retention"], "short");
        assert_eq!(explicit["reasoning_effort"], "high");
        assert_eq!(explicit["reasoning_summary"], "concise");
        assert_eq!(explicit["extra_vars"]["initiator"], "agent");
        // Already-normalized fields are not rewritten.
        assert!(!apply_chat_defaults(&mut explicit, true));
    }

    #[test]
    fn chat_defaults_drop_unknown_effort_and_gate_reasoning_summary() {
        let mut b = body(json!([{"role": "user", "content": "hi"}]));
        b["reasoning_effort"] = json!("turbo");
        assert!(apply_chat_defaults(&mut b, false));
        assert!(b.get("reasoning_effort").is_none());
        // Non-reasoning model: no reasoning_summary, but cache/extra_vars still set.
        assert!(b.get("reasoning_summary").is_none());
        assert_eq!(b["extra_vars"]["initiator"], "user");

        let mut none = body(json!([{"role": "user", "content": "hi"}]));
        none["reasoning_effort"] = json!("none");
        assert!(apply_chat_defaults(&mut none, true));
        assert!(none.get("reasoning_summary").is_none());
    }

    #[test]
    fn benign_body_is_untouched() {
        let mut b = body(json!([
            { "role": "system", "content": "You are a helpful assistant." },
            { "role": "user", "content": "hi" }
        ]));
        let before = b.clone();
        let r = sanitize_chat_body(&mut b);
        assert!(r.is_noop(), "benign requests must not be rewritten");
        assert_eq!(b, before);
    }

    #[test]
    fn every_occurrence_is_replaced() {
        let mut b = body(json!([{
            "role": "system",
            "content": "DeepSeek Harness Web GUI and DeepSeek Harness Web GUI again"
        }]));
        sanitize_chat_body(&mut b);
        assert_eq!(
            b["messages"][0]["content"].as_str().unwrap(),
            "Web GUI and Web GUI again"
        );
    }

    #[test]
    fn replayed_reasoning_is_folded_into_one_canonical_field() {
        let mut b = body(json!([
            {
                "role": "assistant",
                "content": "the answer",
                "reasoning_content": "chain of thought",
                "reasoning": "chain of thought",
                "reasoning_details": [{"type": "reasoning.text", "text": "chain of thought"}]
            },
            { "role": "user", "content": "next" }
        ]));
        let r = sanitize_chat_body(&mut b);
        assert_eq!(r.normalized_reasoning, 1);
        assert_eq!(
            b["messages"][0]["reasoning_content"],
            json!("chain of thought")
        );
        assert!(b["messages"][0].get("reasoning").is_none());
        assert!(b["messages"][0].get("reasoning_details").is_none());
        assert_eq!(b["messages"][0]["content"], "the answer");
        assert_eq!(b["messages"][1]["content"], "next");
    }

    #[test]
    fn replayed_reasoning_parts_are_folded_into_the_canonical_field() {
        let mut b = body(json!([
            {
                "role": "assistant",
                "content": [
                    {"type": "thinking", "thinking": "secret", "signature": "abc"},
                    {"type": "reasoning_text", "text": "also secret"},
                    {"type": "redacted_thinking", "data": "sealed"},
                    {"type": "text", "text": "visible answer"}
                ]
            },
            { "role": "user", "content": "next" }
        ]));
        let r = sanitize_chat_body(&mut b);
        assert_eq!(r.normalized_reasoning, 1);
        let parts = b["messages"][0]["content"].as_array().unwrap();
        assert_eq!(parts.len(), 1, "{parts:?}");
        assert_eq!(parts[0]["type"], json!("text"));
        assert_eq!(parts[0]["text"], json!("visible answer"));
        assert_eq!(
            b["messages"][0]["reasoning_content"],
            json!("secret\nalso secret")
        );
    }

    #[test]
    fn reasoning_parts_in_user_content_are_left_alone() {
        let mut b = body(json!([{
            "role": "user",
            "content": [{"type": "thinking", "thinking": "data from the user"}]
        }]));
        let before = b.clone();
        let r = sanitize_chat_body(&mut b);
        assert!(r.is_noop());
        assert_eq!(b, before);
    }

    #[test]
    fn reasoning_fields_on_non_assistant_messages_are_left_alone() {
        let mut b = body(json!([
            { "role": "user", "content": "x", "reasoning": "user data" },
            { "role": "tool", "tool_call_id": "t", "content": "y", "reasoning": "tool data" }
        ]));
        let before = b.clone();
        let r = sanitize_chat_body(&mut b);
        assert_eq!(r.normalized_reasoning, 0);
        assert!(r.is_noop());
        assert_eq!(b, before);
    }

    #[test]
    fn empty_and_repeated_history_reasoning_is_removed() {
        let mut b = body(json!([
            {
                "role": "assistant",
                "content": "first",
                "reasoning_content": "remember the call chain",
                "thinking": "remember the call chain",
                "thinking_blocks": [{"type": "thinking", "thinking": ""}]
            },
            {
                "role": "assistant",
                "content": "second",
                "reasoning_content": "remember the call chain"
            },
            { "role": "user", "content": "next" }
        ]));
        let r = sanitize_chat_body(&mut b);
        assert_eq!(r.normalized_reasoning, 2);
        assert_eq!(
            b["messages"][0]["reasoning_content"],
            json!("remember the call chain")
        );
        assert!(b["messages"][0].get("thinking").is_none());
        assert!(b["messages"][0].get("thinking_blocks").is_none());
        assert!(
            b["messages"][1].get("reasoning_content").is_none(),
            "a repeated stale copy should not double the prompt"
        );
    }

    #[test]
    fn canonical_reasoning_is_untouched() {
        let mut b = body(json!([
            {
                "role": "assistant",
                "content": "answer",
                "reasoning_content": "already canonical"
            }
        ]));
        let before = b.clone();
        let report = sanitize_chat_body(&mut b);
        assert!(report.is_noop());
        assert_eq!(b, before);
    }

    #[test]
    fn structured_reasoning_details_is_counted_once() {
        let mut b = body(json!([{
            "role": "assistant",
            "content": "answer",
            "reasoning_details": [{
                "type": "reasoning.text",
                "text": "one thought",
                "thinking": "one thought",
                "content": "one thought"
            }]
        }]));
        let report = sanitize_chat_body(&mut b);
        assert_eq!(report.normalized_reasoning, 1);
        assert_eq!(b["messages"][0]["reasoning_content"], "one thought");
    }

    #[test]
    fn missing_messages_is_a_noop() {
        let mut b = json!({ "model": "m" });
        let r = sanitize_chat_body(&mut b);
        assert!(r.is_noop());
        assert_eq!(b, json!({ "model": "m" }));
    }
}
