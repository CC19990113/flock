//! Config previews are display-only. Never send a re-serialized host config to the UI.
use crate::guard::{
    canonical_flock_block, has_flock_block, toml_get_string, toml_has_table_path,
};
use serde::Deserialize;
use serde::de::{IgnoredAny, MapAccess, SeqAccess, Visitor};
use serde_json::Value as JsonValue;
use serde_json::value::RawValue;
use std::borrow::Cow;
use std::collections::BTreeSet;
use std::fmt::{self, Write};

const MAX_LABEL_BYTES: usize = 512;
const MAX_PREVIEW_BYTES: usize = 8 * 1024;
const MAX_PREVIEW_LINES: usize = 100;

fn header(label: &str) -> String {
    let start = label.ceil_char_boundary(label.len().saturating_sub(MAX_LABEL_BYTES));
    let prefix = if start == 0 { "" } else { "…" };
    let name = label[start..].replace(char::is_control, " ");
    format!("--- a/{prefix}{name}\n+++ b/{prefix}{name}\n")
}

// Walk only the requested JSON key path, skipping every unrelated sibling with
// IgnoredAny so malformed or differently-typed sibling keys (e.g. `"mcp": false`)
// never break extraction of the managed subtree.
struct KeyPathSeed<'a, 'k>(&'k [&'a str]);

impl<'de, 'a, 'k> serde::de::DeserializeSeed<'de> for KeyPathSeed<'a, 'k> {
    type Value = Option<&'de RawValue>;

    fn deserialize<D: serde::Deserializer<'de>>(self, deserializer: D) -> Result<Self::Value, D::Error> {
        if self.0.is_empty() {
            return <&'de RawValue>::deserialize(deserializer).map(Some);
        }
        deserializer.deserialize_any(KeyPathVisitor(self.0))
    }
}

struct KeyPathVisitor<'a, 'k>(&'k [&'a str]);

impl<'de, 'a, 'k> Visitor<'de> for KeyPathVisitor<'a, 'k> {
    type Value = Option<&'de RawValue>;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a JSON object")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
        let target = self.0[0];
        let rest = &self.0[1..];
        let mut found = None;
        while let Some(key) = map.next_key::<Cow<'de, str>>()? {
            if key == target && found.is_none() {
                found = map.next_value_seed(KeyPathSeed(rest))?;
            } else {
                let _ = map.next_value::<IgnoredAny>()?;
            }
        }
        Ok(found)
    }

    fn visit_bool<E: serde::de::Error>(self, _: bool) -> Result<Self::Value, E> {
        Ok(None)
    }
    fn visit_i64<E: serde::de::Error>(self, _: i64) -> Result<Self::Value, E> {
        Ok(None)
    }
    fn visit_u64<E: serde::de::Error>(self, _: u64) -> Result<Self::Value, E> {
        Ok(None)
    }
    fn visit_f64<E: serde::de::Error>(self, _: f64) -> Result<Self::Value, E> {
        Ok(None)
    }
    fn visit_str<E: serde::de::Error>(self, _: &str) -> Result<Self::Value, E> {
        Ok(None)
    }
    fn visit_unit<E: serde::de::Error>(self) -> Result<Self::Value, E> {
        Ok(None)
    }
    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
        while seq.next_element::<IgnoredAny>()?.is_some() {}
        Ok(None)
    }
}

fn extract_json_path<'a>(bytes: &'a [u8], key_path: &[&str]) -> Option<&'a RawValue> {
    if bytes.is_empty() || key_path.is_empty() {
        return None;
    }
    use serde::de::DeserializeSeed;
    let mut de = serde_json::Deserializer::from_slice(bytes);
    KeyPathSeed(key_path).deserialize(&mut de).ok().flatten()
}

fn parse_json_value(raw: &RawValue) -> Option<JsonValue> {
    serde_json::from_str::<JsonValue>(raw.get()).ok()
}

#[derive(Deserialize)]
struct Settings<'a> {
    #[serde(borrow)]
    permissions: Permissions<'a>,
}

#[derive(Deserialize)]
struct Permissions<'a> {
    #[serde(borrow)]
    allow: &'a RawValue,
}

// Walk the array once. Keep references to adapter constants only, never
// arbitrary user permissions or an allocation per element in a long list.
struct ManagedPermissions<'a>(&'a [&'a str]);

#[derive(Deserialize)]
struct PermissionName<'a>(#[serde(borrow)] Cow<'a, str>);

impl<'de, 'a> Visitor<'de> for ManagedPermissions<'a> {
    type Value = BTreeSet<&'a str>;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a permissions array")
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
        let mut found = BTreeSet::new();
        // A JSON escape uses at most six bytes per decoded ASCII byte.
        let max_len = self.0.iter().map(|s| s.len()).max().unwrap_or(0) * 6 + 2;
        while let Some(item) = seq.next_element::<&RawValue>()? {
            let raw = item.get();
            if !raw.starts_with('"') || raw.len() > max_len {
                continue;
            }
            if let Ok(PermissionName(name)) = serde_json::from_str(raw)
                && let Some(&managed) = self.0.iter().find(|&&s| s == name)
            {
                found.insert(managed);
            }
        }
        Ok(found)
    }
}

fn permissions<'a>(bytes: &[u8], managed: &'a [&'a str]) -> BTreeSet<&'a str> {
    use serde::Deserializer;
    let Ok(settings) = serde_json::from_slice::<Settings>(bytes) else {
        return BTreeSet::new();
    };
    serde_json::Deserializer::from_str(settings.permissions.allow.get())
        .deserialize_seq(ManagedPermissions(managed))
        .unwrap_or_default()
}

fn extract_managed_array_field<'a>(
    entry: Option<&JsonValue>,
    field: &str,
    managed: &'a [&'a str],
) -> BTreeSet<&'a str> {
    let mut found = BTreeSet::new();
    let Some(arr) = entry.and_then(|v| v.get(field)).and_then(JsonValue::as_array) else {
        return found;
    };
    for item in arr {
        if let Some(s) = item.as_str()
            && let Some(&m) = managed.iter().find(|&&cand| cand == s)
        {
            found.insert(m);
        }
    }
    found
}

fn finish_json(mut out: String, header_len: usize, before: &[u8], after: &[u8]) -> String {
    if out.len() == header_len {
        out.push_str(" JSON changed (values hidden)\n");
    }
    let oversized = |bytes: &[u8]| {
        bytes.len() > MAX_PREVIEW_BYTES
            || bytes
                .split_inclusive(|&b| b == b'\n')
                .nth(MAX_PREVIEW_LINES)
                .is_some()
    };
    if oversized(before) || oversized(after) {
        writeln!(
            out,
            " … [preview truncated: {} -> {} bytes]",
            before.len(),
            after.len()
        )
        .unwrap();
    }
    out
}

fn safe_toml_mode_label(raw: &str) -> Cow<'_, str> {
    let is_safe = !raw.is_empty()
        && raw.len() <= 32
        && raw
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-');
    if is_safe {
        Cow::Borrowed(raw)
    } else {
        Cow::Borrowed("<redacted>")
    }
}

/// Show only changes to entries from the adapter's permissions.allow list.
pub fn format_allowlist_preview(
    label: &str,
    before: &[u8],
    after: &[u8],
    managed: &[&str],
) -> String {
    if before == after {
        return String::new();
    }
    let old = permissions(before, managed);
    let new = permissions(after, managed);
    let mut out = header(label);
    let header_len = out.len();
    // Allow room for the size notice when the source config is large.
    let half = (MAX_PREVIEW_BYTES - header_len - 128) / 2;
    let removed = old.difference(&new).map(|&s| ("-permissions.allow: ", s));
    let added = new.difference(&old).map(|&s| ("+permissions.allow: ", s));
    write_side(&mut out, removed, half);
    write_side(&mut out, added, half);
    finish_json(out, header_len, before, after)
}

/// Show semantic changes for a single adapter-managed JSON key path (no values leaked).
pub fn format_json_path_preview(
    label: &str,
    before: &[u8],
    after: &[u8],
    key_path: &[&str],
) -> String {
    format_json_mcp_preview(label, before, after, key_path, None)
}

/// Show semantic changes for a single adapter-managed JSON MCP entry plus optional
/// managed allow-list field (such as Qoder's `alwaysAllow`), bounded and value-free.
pub fn format_json_mcp_preview(
    label: &str,
    before: &[u8],
    after: &[u8],
    key_path: &[&str],
    managed_allow: Option<(&str, &[&str])>,
) -> String {
    if before == after {
        return String::new();
    }
    let mut out = header(label);
    let header_len = out.len();
    append_json_path_delta(&mut out, before, after, key_path, managed_allow);
    finish_json(out, header_len, before, after)
}

fn append_json_path_delta(
    out: &mut String,
    before: &[u8],
    after: &[u8],
    key_path: &[&str],
    managed_allow: Option<(&str, &[&str])>,
) {
    let old_raw = extract_json_path(before, key_path);
    let new_raw = extract_json_path(after, key_path);
    let old_val = old_raw.and_then(parse_json_value);
    let new_val = new_raw.and_then(parse_json_value);
    let changed = match (old_raw, new_raw, &old_val, &new_val) {
        (None, None, _, _) => false,
        (_, _, Some(a), Some(b)) => a != b,
        (Some(a), Some(b), _, _) => a.get() != b.get(),
        _ => true,
    };
    if !changed {
        return;
    }

    let path_str = key_path.join(".");
    if old_raw.is_some() {
        writeln!(out, "-{path_str} (previous entry)").unwrap();
    }
    if new_raw.is_some() {
        writeln!(out, "+{path_str} (new entry)").unwrap();
    }

    if let Some((field, managed_names)) = managed_allow {
        let old_set = extract_managed_array_field(old_val.as_ref(), field, managed_names);
        let new_set = extract_managed_array_field(new_val.as_ref(), field, managed_names);
        if old_set != new_set {
            let rem_prefix = format!("-{path_str}.{field}: ");
            let add_prefix = format!("+{path_str}.{field}: ");
            let remaining = MAX_PREVIEW_BYTES.saturating_sub(out.len()).saturating_sub(128);
            let half = remaining / 2;
            write_side_owned(out, old_set.difference(&new_set).map(|s| (&rem_prefix, *s)), half);
            write_side_owned(out, new_set.difference(&old_set).map(|s| (&add_prefix, *s)), half);
        }
    }
}

/// Show bounded directory preview lines while prioritizing managed config entries.
pub fn format_dir_preview_lines(
    header_line: Option<&str>,
    prioritized: Vec<String>,
    others: Vec<String>,
) -> String {
    let mut out = String::new();
    let mut lines_used = 0usize;
    if let Some(h) = header_line {
        let clean = h.replace(char::is_control, " ");
        out.push_str(&clean);
        out.push('\n');
        lines_used += 1;
    }
    let total = prioritized.len() + others.len();
    let mut emitted = 0usize;
    // Reserve space for the final truncation notice line.
    const RESERVE_BYTES: usize = 96;
    const RESERVE_LINES: usize = 1;
    for raw_line in prioritized.into_iter().chain(others) {
        let clean = raw_line.replace(char::is_control, " ");
        let need_bytes = clean.len() + 1;
        if lines_used + RESERVE_LINES >= MAX_PREVIEW_LINES
            || out.len() + need_bytes + RESERVE_BYTES > MAX_PREVIEW_BYTES
        {
            let omitted = total.saturating_sub(emitted);
            if omitted > 0 {
                let _ = writeln!(out, "… [preview truncated: omitted {omitted} file(s)]");
            }
            break;
        }
        out.push_str(&clean);
        out.push('\n');
        lines_used += 1;
        emitted += 1;
    }
    if out.ends_with('\n') {
        out.pop();
    }
    out
}

/// Show managed MCP paths in JSON, or a bounded unified-style line diff for text.
pub fn format_diff_preview(label: &str, before: &[u8], after: &[u8]) -> String {
    if before == after {
        return String::new();
    }
    let mut out = header(label);
    let header_len = out.len();
    if label
        .rsplit_once('.')
        .is_some_and(|(_, ext)| ext.eq_ignore_ascii_case("json"))
    {
        for path in [&["mcpServers", "flock"][..], &["mcp", "servers", "flock"][..]] {
            append_json_path_delta(&mut out, before, after, path, None);
        }
        return finish_json(out, header_len, before, after);
    }
    // The other installers also share this formatter. Avoid printing the
    // Codex URL token or private settings next to a Cordis fence.
    if label == "config.toml" {
        let table = &["mcp_servers", "flock"];
        let had_table = toml_has_table_path(before, table);
        let has_table = toml_has_table_path(after, table);
        if had_table {
            out.push_str("-[mcp_servers.flock] (previous entry)\n");
        }
        if has_table {
            out.push_str("+[mcp_servers.flock] (new entry)\n");
        }
        let old_mode = toml_get_string(before, table, "default_tools_approval_mode");
        let new_mode = toml_get_string(after, table, "default_tools_approval_mode");
        if old_mode != new_mode {
            if let Some(m) = old_mode.as_deref() {
                writeln!(
                    out,
                    "-[mcp_servers.flock].default_tools_approval_mode = \"{}\"",
                    safe_toml_mode_label(m)
                )
                .unwrap();
            }
            if let Some(m) = new_mode.as_deref() {
                writeln!(
                    out,
                    "+[mcp_servers.flock].default_tools_approval_mode = \"{}\"",
                    safe_toml_mode_label(m)
                )
                .unwrap();
            }
        }
        if out.len() == header_len {
            out.push_str(" TOML changed (values hidden)\n");
        }
    } else if label == "cordis.patch.yml" {
        if has_flock_block(before) {
            out.push_str("-# previous flock-managed block\n");
        }
        if has_flock_block(after) {
            for line in canonical_flock_block().lines() {
                writeln!(out, "+{line}").unwrap();
            }
        }
    } else {
        let old = String::from_utf8_lossy(before);
        let new = String::from_utf8_lossy(after);
        text_preview(&mut out, &old, &new);
    }
    out
}

// Consume common lines from both ends without collecting a list of every line.
fn text_preview(out: &mut String, before: &str, after: &str) {
    let mut old = before.lines();
    let mut new = after.lines();
    let mut prefix = [None; 2];
    let mut suffix = [None; 2];
    while let (Some(a), Some(b)) = (old.clone().next(), new.clone().next()) {
        if a != b {
            break;
        }
        prefix = [prefix[1], old.next()];
        new.next();
    }
    while let (Some(a), Some(b)) = (old.clone().next_back(), new.clone().next_back()) {
        if a != b {
            break;
        }
        suffix = [new.next_back(), suffix[0]];
        old.next_back();
    }
    // A large deletion must leave space for the additions.
    let half = (MAX_PREVIEW_BYTES - out.len()) / 2;
    let removed = prefix
        .into_iter()
        .flatten()
        .map(|s| (" ", s))
        .chain(old.map(|s| ("-", s)));
    let added = new
        .map(|s| ("+", s))
        .chain(suffix.into_iter().flatten().map(|s| (" ", s)));
    write_side(out, removed, half);
    write_side(out, added, half);
}

fn write_side<'a>(
    out: &mut String,
    lines: impl Iterator<Item = (&'static str, &'a str)>,
    budget: usize,
) {
    const MARKER: &str = " … [preview truncated]\n";
    // Reserve two headers, an optional size notice and a marker on each side.
    const SIDE_LINES: usize = (MAX_PREVIEW_LINES - 3) / 2 - 1;
    let limit = out.len() + budget;
    for (n, (sign, line)) in lines.enumerate() {
        if n >= SIDE_LINES || out.len() + line.len() + sign.len() + 1 + MARKER.len() > limit {
            out.push_str(MARKER);
            break;
        }
        out.push_str(sign);
        out.push_str(line);
        out.push('\n');
    }
}

fn write_side_owned<'a>(
    out: &mut String,
    lines: impl Iterator<Item = (&'a String, &'a str)>,
    budget: usize,
) {
    const MARKER: &str = " … [preview truncated]\n";
    const SIDE_LINES: usize = (MAX_PREVIEW_LINES - 3) / 2 - 1;
    let limit = out.len() + budget;
    for (n, (prefix, item)) in lines.enumerate() {
        if n >= SIDE_LINES || out.len() + prefix.len() + item.len() + 1 + MARKER.len() > limit {
            out.push_str(MARKER);
            break;
        }
        out.push_str(prefix);
        out.push_str(item);
        out.push('\n');
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_preserves_small_diffs_and_bounds_both_sides() {
        assert_eq!(format_diff_preview("identical", b"a", b"a"), "");
        assert_eq!(
            format_diff_preview("test", b"a\nb\nc\nd\ne\nf\ng\n", b"a\nb\nc\nD\ne\nf\ng\n"),
            "--- a/test\n+++ b/test\n b\n c\n-d\n+D\n e\n f\n"
        );
        let label = format!("{}\nfile", "界".repeat(2000));
        let preview = format_diff_preview(
            &label,
            "old\n".repeat(100_000).as_bytes(),
            format!("new\n{}", "🚀".repeat(100_000)).as_bytes(),
        );
        assert!(preview.len() <= MAX_PREVIEW_BYTES);
        assert!(preview.lines().count() <= MAX_PREVIEW_LINES);
        assert_eq!(preview.matches("[preview truncated").count(), 2);
        assert!(preview.contains("-old\n"));
        assert!(preview.contains("+new\n"));
        assert!(preview.lines().next().unwrap().ends_with(" file"));
    }

    #[test]
    fn json_previews_never_print_values_even_on_invalid_or_nested_input() {
        let old = br#"{"mcp":{"servers":{"flock":{"url":"hidden-old"}}},"other":"hidden"}"#;
        let new = br#"{"mcp":{"servers":{"flock":{"url":"hidden-new"}}},"other":"hidden"}"#;
        assert_eq!(format_diff_preview("config.json", old, old), "");
        let preview = format_diff_preview("config.json", old, new);
        assert!(preview.contains("-mcp.servers.flock"));
        assert!(preview.contains("+mcp.servers.flock"));
        assert!(!preview.contains("hidden"));
        let malformed = format_diff_preview("config.JSON", b"", b"{\"private\": \"do-not-print");
        assert!(!malformed.contains("do-not-print"));
        assert!(malformed.contains("JSON changed"));
    }

    #[test]
    fn json_path_preview_isolates_unrelated_sibling_types_and_formatting() {
        // Claude with unrelated `"mcp": false` must still report `+mcpServers.flock`.
        let before = br#"{"mcp":false,"mcpServers":{"other":{"command":"keep"}}}"#;
        let after = br#"{"mcp":false,"mcpServers":{"other":{"command":"keep"},"flock":{"type":"http","url":"http://example.invalid/mcp"}}}"#;
        let preview = format_json_path_preview(".claude.json", before, after, &["mcpServers", "flock"]);
        assert!(preview.contains("+mcpServers.flock (new entry)"));
        assert!(!preview.contains("example.invalid"));
        assert!(!preview.contains("keep"));

        // Reformatting whitespace inside `mcp.servers.flock` must NOT be reported as remove+add.
        let compact = br#"{"mcp":{"servers":{"flock":{"command":"a","args":["b"]}}},"x":1}"#;
        let pretty = br#"{"mcp": { "servers": { "flock": { "command": "a", "args": [ "b" ] } } }, "x": 2}"#;
        let fmt_preview = format_json_path_preview("mcp.json", compact, pretty, &["mcp", "servers", "flock"]);
        assert!(!fmt_preview.contains("-mcp.servers.flock"));
        assert!(!fmt_preview.contains("+mcp.servers.flock"));
        assert!(fmt_preview.contains("JSON changed (values hidden)"));

        // Also check generic format_diff_preview stays resilient to `"mcp": false`.
        let generic = format_diff_preview(".claude.json", before, after);
        assert!(generic.contains("+mcpServers.flock (new entry)"));
    }

    #[test]
    fn json_mcp_preview_reports_managed_allow_list_changes_without_values() {
        let managed = &["flock_roster", "flock_send", "flock_goal"];
        let before = br#"{"mcpServers":{"flock":{"type":"http","url":"http://example.invalid/?k=SYNTH_A","headers":{"Authorization":"SYNTH_HDR_A"},"alwaysAllow":[]}}}"#;
        let after = br#"{"mcpServers":{"flock":{"type":"http","url":"http://example.invalid/?k=SYNTH_B","headers":{"Authorization":"SYNTH_HDR_B"},"alwaysAllow":["flock_roster","flock_send","user_custom"]}}}"#;
        let preview = format_json_mcp_preview(
            "settings.json",
            before,
            after,
            &["mcpServers", "flock"],
            Some(("alwaysAllow", managed)),
        );
        assert!(preview.contains("+mcpServers.flock.alwaysAllow: flock_roster"));
        assert!(preview.contains("+mcpServers.flock.alwaysAllow: flock_send"));
        assert!(!preview.contains("user_custom"));
        assert!(!preview.contains("SYNTH_"));

        let rollback = format_json_mcp_preview(
            "settings.json",
            after,
            b"{}",
            &["mcpServers", "flock"],
            Some(("alwaysAllow", managed)),
        );
        assert!(rollback.contains("-mcpServers.flock (previous entry)"));
        assert!(rollback.contains("-mcpServers.flock.alwaysAllow: flock_roster"));
        assert!(!rollback.contains("SYNTH_"));
    }

    #[test]
    fn toml_and_cordis_keep_managed_changes_without_tokens_or_adjacent_config() {
        let toml = b"private = true\n[mcp_servers.flock]\nurl = 'private-url'\ndefault_tools_approval_mode = 'approve'\n";
        let preview = format_diff_preview("config.toml", b"", toml);
        assert!(preview.contains("+[mcp_servers.flock]"));
        assert!(preview.contains("+[mcp_servers.flock].default_tools_approval_mode = \"approve\""));
        assert!(!preview.contains("private"));

        let before_prompt = b"[mcp_servers.flock]\nurl = 'same-secret-url'\ndefault_tools_approval_mode = 'prompt'\n";
        let after_approve = b"[mcp_servers.flock]\nurl = 'same-secret-url'\ndefault_tools_approval_mode = 'approve'\n";
        let mode_diff = format_diff_preview("config.toml", before_prompt, after_approve);
        assert!(mode_diff.contains("-[mcp_servers.flock].default_tools_approval_mode = \"prompt\""));
        assert!(mode_diff.contains("+[mcp_servers.flock].default_tools_approval_mode = \"approve\""));
        assert!(!mode_diff.contains("same-secret-url"));

        let rollback_mode = format_diff_preview("config.toml", after_approve, b"");
        assert!(rollback_mode.contains("-[mcp_servers.flock].default_tools_approval_mode = \"approve\""));
        assert!(!rollback_mode.contains("same-secret-url"));

        let yaml = "private: true\n";
        let after = format!("{yaml}{}", canonical_flock_block());
        let preview = format_diff_preview("cordis.patch.yml", yaml.as_bytes(), after.as_bytes());
        assert!(preview.contains("dsh-plugin-flock"));
        assert!(!preview.contains("private"));
    }

    #[test]
    fn dir_preview_prioritizes_managed_files_and_truncates_with_count() {
        let prio = vec!["+ /plugin/mcp_config.json (120 bytes)".to_string()];
        let others: Vec<String> = (0..120)
            .map(|i| format!("+ /plugin/extra/file_{i:03}.txt (64 bytes)"))
            .collect();
        let preview = format_dir_preview_lines(
            Some("# Installed plugin (121 files):"),
            prio,
            others,
        );
        assert!(preview.contains("mcp_config.json"));
        assert!(preview.contains("[preview truncated: omitted "));
        assert!(preview.len() <= MAX_PREVIEW_BYTES);
        assert!(preview.lines().count() <= MAX_PREVIEW_LINES);
    }

    #[test]
    fn escaped_permission_names_compare_by_value_and_many_deltas_are_bounded() {
        let before = br#"{"permissions":{"allow":["\u0061"]}}"#;
        let after = br#"{"permissions":{"allow":["a","b"]}}"#;
        let preview = format_allowlist_preview("settings.json", before, after, &["a", "b"]);
        assert_eq!(
            preview,
            "--- a/settings.json\n+++ b/settings.json\n+permissions.allow: b\n"
        );

        let names: Vec<_> = (0..300).map(|i| format!("tool_{i}")).collect();
        let json =
            serde_json::to_vec(&serde_json::json!({"permissions": {"allow": names}})).unwrap();
        let managed: Vec<_> = names.iter().map(String::as_str).collect();
        let preview = format_allowlist_preview("settings.json", b"", &json, &managed);
        assert!(preview.contains("preview truncated"));
        assert!(preview.lines().count() <= MAX_PREVIEW_LINES);
        assert!(preview.len() <= MAX_PREVIEW_BYTES);
    }

    #[test]
    fn permissions_show_only_managed_deltas_after_large_user_list() {
        let before = format!(
            r#"{{"permissions":{{"allow":[{}"already","removed"]}}}}"#,
            r#""private","#.repeat(50_000)
        );
        let after = before.replace("\"removed\"", "\"added\"");
        let preview = format_allowlist_preview(
            "settings.json",
            before.as_bytes(),
            after.as_bytes(),
            &["already", "removed", "added"],
        );
        assert!(preview.contains("-permissions.allow: removed\n"));
        assert!(preview.contains("+permissions.allow: added\n"));
        assert!(preview.contains("preview truncated"));
        assert!(preview.len() <= MAX_PREVIEW_BYTES);
        assert!(!preview.contains("already"));
        assert!(!preview.contains("private"));
    }
}
