//! Claude inserts control messages alongside real user and assistant messages.
use serde_json::Value;

pub(crate) fn nonempty_field<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value
        .get(key)?
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn noise_marker(value: &Value) -> bool {
    [
        "isMeta",
        "isSynthetic",
        "synthetic",
        "isCompactSummary",
        "isCompact",
        "isCompactBoundary",
    ]
    .iter()
    .any(|key| value.get(*key).and_then(Value::as_bool) == Some(true))
        || value.get("compactMetadata").is_some_and(Value::is_object)
        || matches!(
            nonempty_field(value, "model"),
            Some("<synthetic>" | "synthetic")
        )
        || ["type", "subtype"].iter().any(|key| {
            matches!(
                nonempty_field(value, key),
                Some(
                    "synthetic"
                        | "compact"
                        | "compact_boundary"
                        | "compact_summary"
                        | "compact-boundary"
                        | "compact-summary"
                        | "microcompact_boundary"
                )
            )
        })
}

pub(crate) fn is_noise_event(value: &Value) -> bool {
    noise_marker(value) || value.get("message").is_some_and(noise_marker)
}

pub(crate) fn assistant_blocks(content: &Value) -> impl Iterator<Item = (&str, &Value)> {
    let blocks = content
        .as_array()
        .map_or_else(|| std::slice::from_ref(content), Vec::as_slice);
    blocks
        .iter()
        .filter(|v| !is_noise_event(v))
        .filter_map(|block| {
            let kind = if block.is_string() {
                "text"
            } else {
                nonempty_field(block, "type")?
            };
            Some((kind, block))
        })
}

pub(crate) fn is_noise_text(text: &str) -> bool {
    let text = text.trim_start();
    text.starts_with(
        "This session is being continued from a previous conversation that ran out of context",
    ) || text.starts_with("[Request interrupted by user")
        || text.starts_with("[Conversation compacted")
        || text.starts_with("<synthetic>")
        || text.starts_with("<compact-summary>")
}

const INJECTED_TAGS: &[&str] = &[
    "system-reminder",
    "ide_opened_file",
    "ide_selection",
    "command-name",
    "command-message",
    "command-args",
    "local-command-caveat",
    "local-command-stdout",
    "local-command-stderr",
    "bash-input",
    "bash-stdout",
    "bash-stderr",
    "task-notification",
    "tool_result",
];

/// Remove injected blocks in a forward pass, keeping surrounding user prose.
/// An unterminated wrapper consumes the rest of this message only.
pub(crate) fn clean_message_text(text: &str) -> String {
    if is_noise_text(text) {
        return String::new();
    }
    if !text.contains('<') {
        return text.trim().to_owned();
    }
    let mut rest = text;
    let mut clean = String::new();
    while let Some((before, tag)) = rest.split_once('<') {
        clean.push_str(before);
        let Some(name) = INJECTED_TAGS.iter().find(|name| {
            tag.strip_prefix(**name)
                .is_some_and(|s| s.starts_with(['>', ' ', '\t']))
        }) else {
            clean.push('<');
            rest = tag;
            continue;
        };
        rest = tag
            .split_once(&format!("</{name}>"))
            .map_or("", |(_, tail)| tail);
    }
    clean.push_str(rest);
    let clean = clean.trim();
    if is_noise_text(clean) {
        String::new()
    } else {
        clean.to_owned()
    }
}
