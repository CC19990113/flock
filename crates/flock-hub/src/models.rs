use flock_core::{HarnessKind, HarnessModelOption, PeerModelsResponse};
use serde_json::Value;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;
use tokio::process::Command;

const CLI_TIMEOUT: Duration = Duration::from_secs(15);
pub const MODEL_CACHE_TTL: Duration = Duration::from_secs(60);

/// Returns `true` for local harnesses whose runtime adapter accepts per-call `model` overrides.
pub fn supports_model_override(kind: HarnessKind) -> bool {
    !matches!(
        kind,
        HarnessKind::DshDesktop | HarnessKind::ZCode | HarnessKind::Cloud | HarnessKind::Remote
    )
}

/// Discovers real available models for `peer_id` without modifying any config or reading secrets.
pub async fn discover_peer_models(peer_id: &str, kind: HarnessKind) -> PeerModelsResponse {
    if !supports_model_override(kind) {
        return PeerModelsResponse {
            peer_id: peer_id.to_string(),
            harness_kind: kind,
            supports_model_override: false,
            models: Vec::new(),
            default_model: None,
            source: None,
        };
    }

    let home = home_dir();
    match kind {
        HarnessKind::Antigravity => discover_antigravity(peer_id).await,
        HarnessKind::Pi => discover_pi(peer_id, home.as_deref()).await,
        HarnessKind::ChatGpt => discover_codex(peer_id, home.as_deref()),
        HarnessKind::Grok => discover_grok(peer_id).await,
        HarnessKind::Claude => discover_claude(peer_id, home.as_deref()),
        HarnessKind::Kimi => discover_kimi(peer_id, home.as_deref()),
        HarnessKind::CodeBuddyCn => discover_settings_json_models(
            peer_id,
            kind,
            home.as_deref().map(|h| h.join(".codebuddy").join("settings.json")),
            "codebuddy/settings.json",
        ),
        HarnessKind::Qoder => discover_settings_json_models(
            peer_id,
            kind,
            home.as_deref().map(|h| h.join(".qoder").join("settings.json")),
            "qoder/settings.json",
        ),
        HarnessKind::DshDesktop | HarnessKind::ZCode | HarnessKind::Cloud | HarnessKind::Remote => {
            unreachable!()
        }
    }
}

fn home_dir() -> Option<PathBuf> {
    if cfg!(windows) {
        std::env::var_os("USERPROFILE")
            .or_else(|| std::env::var_os("HOME"))
            .map(PathBuf::from)
    } else {
        std::env::var_os("HOME").map(PathBuf::from)
    }
}

async fn run_cli_capture(program: &str, args: &[&str]) -> Option<String> {
    let mut cmd = if cfg!(windows) {
        let mut c = Command::from(flock_core::subprocess::background_command("cmd"));
        c.arg("/C").arg(program).args(args);
        c
    } else {
        let mut c = Command::new(program);
        c.args(args);
        c
    };
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);

    let output = tokio::time::timeout(CLI_TIMEOUT, cmd.output()).await.ok()?.ok()?;
    if !output.status.success() {
        return None;
    }
    String::from_utf8(output.stdout).ok()
}

fn push_unique(
    out: &mut Vec<HarnessModelOption>,
    seen: &mut HashSet<String>,
    id: impl Into<String>,
    label: Option<String>,
    provider: Option<String>,
) {
    let id = id.into().trim().to_string();
    if id.is_empty() || flock_core::validate_model_override(Some(&id)).is_err() {
        return;
    }
    if seen.insert(id.clone()) {
        out.push(HarnessModelOption {
            label: label.map(|l| l.trim().to_string()).filter(|l| !l.is_empty()),
            provider: provider.map(|p| p.trim().to_string()).filter(|p| !p.is_empty()),
            id,
        });
    }
}

fn promote_default(models: &mut Vec<HarnessModelOption>, default_model: Option<&str>) {
    let Some(default_id) = default_model.map(str::trim).filter(|s| !s.is_empty()) else {
        return;
    };
    if let Some(pos) = models.iter().position(|m| m.id == default_id) {
        if pos > 0 {
            let item = models.remove(pos);
            models.insert(0, item);
        }
    } else if flock_core::validate_model_override(Some(default_id)).is_ok() {
        models.insert(
            0,
            HarnessModelOption {
                id: default_id.to_string(),
                label: Some(default_id.to_string()),
                provider: None,
            },
        );
    }
}

async fn discover_antigravity(peer_id: &str) -> PeerModelsResponse {
    let models = match run_cli_capture("agy", &["models"]).await {
        Some(stdout) => parse_agy_models(&stdout),
        None => Vec::new(),
    };
    PeerModelsResponse {
        peer_id: peer_id.to_string(),
        harness_kind: HarnessKind::Antigravity,
        supports_model_override: true,
        default_model: None,
        source: (!models.is_empty()).then(|| "agy models".to_string()),
        models,
    }
}

async fn discover_pi(peer_id: &str, home: Option<&Path>) -> PeerModelsResponse {
    let mut models = match run_cli_capture("pi", &["--list-models"]).await {
        Some(stdout) => parse_pi_list_models(&stdout),
        None => Vec::new(),
    };
    let mut source = (!models.is_empty()).then(|| "pi --list-models".to_string());
    let mut default_model: Option<String> = None;

    let agent_dir = std::env::var_os("PI_CODING_AGENT_DIR")
        .map(PathBuf::from)
        .or_else(|| home.map(|h| h.join(".pi").join("agent")));

    if let Some(dir) = agent_dir {
        if let Ok(raw_settings) = std::fs::read_to_string(dir.join("settings.json"))
            && let Ok(val) = serde_json::from_str::<Value>(&raw_settings)
        {
            default_model = val
                .get("defaultModel")
                .or_else(|| val.get("model"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
        }

        if models.is_empty()
            && let Ok(raw_models) = std::fs::read_to_string(dir.join("models.json"))
        {
            models = parse_pi_models_json(&raw_models);
            if !models.is_empty() {
                source = Some("pi/models.json".to_string());
            }
        }
    }

    promote_default(&mut models, default_model.as_deref());

    PeerModelsResponse {
        peer_id: peer_id.to_string(),
        harness_kind: HarnessKind::Pi,
        supports_model_override: true,
        models,
        default_model,
        source,
    }
}

fn discover_codex(peer_id: &str, home: Option<&Path>) -> PeerModelsResponse {
    let codex_home = std::env::var_os("CODEX_HOME")
        .map(PathBuf::from)
        .or_else(|| home.map(|h| h.join(".codex")));

    let mut models = Vec::new();
    let mut seen = HashSet::new();
    let mut default_model: Option<String> = None;
    let mut sources: Vec<&str> = Vec::new();

    if let Some(dir) = codex_home {
        if let Ok(raw_toml) = std::fs::read_to_string(dir.join("config.toml")) {
            let (def, profile_models) = parse_codex_config_toml_models(&raw_toml);
            if def.is_some() {
                default_model = def.clone();
                if let Some(d) = def {
                    push_unique(&mut models, &mut seen, d, None, Some("codex".to_string()));
                }
            }
            for pm in profile_models {
                push_unique(&mut models, &mut seen, pm, None, Some("codex".to_string()));
            }
            if !models.is_empty() {
                sources.push("codex/config.toml");
            }
        }

        if let Ok(raw_cache) = std::fs::read_to_string(dir.join("models_cache.json")) {
            let cached = parse_codex_models_cache(&raw_cache);
            if !cached.is_empty() {
                sources.push("codex/models_cache.json");
                for m in cached {
                    push_unique(&mut models, &mut seen, m.id, m.label, m.provider);
                }
            }
        }
    }

    promote_default(&mut models, default_model.as_deref());

    PeerModelsResponse {
        peer_id: peer_id.to_string(),
        harness_kind: HarnessKind::ChatGpt,
        supports_model_override: true,
        models,
        default_model,
        source: (!sources.is_empty()).then(|| sources.join(", ")),
    }
}

async fn discover_grok(peer_id: &str) -> PeerModelsResponse {
    let (models, source) = if let Some(stdout) = run_cli_capture("agent", &["--list-models"]).await {
        (parse_grok_list_models(&stdout), Some("agent --list-models".to_string()))
    } else if let Some(stdout) = run_cli_capture("cursor-agent", &["--list-models"]).await {
        (
            parse_grok_list_models(&stdout),
            Some("cursor-agent --list-models".to_string()),
        )
    } else {
        (Vec::new(), None)
    };

    PeerModelsResponse {
        peer_id: peer_id.to_string(),
        harness_kind: HarnessKind::Grok,
        supports_model_override: true,
        default_model: None,
        source: source.filter(|_| !models.is_empty()),
        models,
    }
}

fn discover_claude(peer_id: &str, home: Option<&Path>) -> PeerModelsResponse {
    let mut models = Vec::new();
    let mut seen = HashSet::new();
    let mut default_model: Option<String> = None;
    let mut sources: Vec<&str> = Vec::new();

    if let Some(dir) = home.map(|h| h.join(".claude")) {
        if let Ok(raw_settings) = std::fs::read_to_string(dir.join("settings.json")) {
            let (def, avail) = parse_json_model_settings(&raw_settings);
            if def.is_some() {
                default_model = def.clone();
                if let Some(d) = def {
                    push_unique(&mut models, &mut seen, d, None, Some("claude".to_string()));
                }
            }
            for m in avail {
                push_unique(&mut models, &mut seen, m, None, Some("claude".to_string()));
            }
            if !models.is_empty() {
                sources.push("claude/settings.json");
            }
        }

        if let Ok(raw_stats) = std::fs::read_to_string(dir.join("stats-cache.json")) {
            let usage_models = parse_claude_stats_models(&raw_stats);
            if !usage_models.is_empty() {
                sources.push("claude/stats-cache.json");
                for m in usage_models {
                    push_unique(&mut models, &mut seen, m, None, Some("claude".to_string()));
                }
            }
        }
    }

    promote_default(&mut models, default_model.as_deref());

    PeerModelsResponse {
        peer_id: peer_id.to_string(),
        harness_kind: HarnessKind::Claude,
        supports_model_override: true,
        models,
        default_model,
        source: (!sources.is_empty()).then(|| sources.join(", ")),
    }
}

fn discover_kimi(peer_id: &str, home: Option<&Path>) -> PeerModelsResponse {
    let mut models = Vec::new();
    let mut seen = HashSet::new();
    let mut default_model: Option<String> = None;
    let mut source: Option<String> = None;

    if let Some(home) = home {
        for rel in [".kimi/config.toml", ".kimi-code/config.toml"] {
            let path = home.join(rel);
            if let Ok(raw_toml) = std::fs::read_to_string(&path) {
                let (def, keys) = parse_kimi_config_toml_models(&raw_toml);
                if default_model.is_none() {
                    default_model = def.clone();
                }
                if let Some(d) = def {
                    push_unique(&mut models, &mut seen, d, None, Some("kimi".to_string()));
                }
                for k in keys {
                    push_unique(&mut models, &mut seen, k, None, Some("kimi".to_string()));
                }
                if !models.is_empty() {
                    source = Some(rel.to_string());
                    break;
                }
            }
        }
    }

    promote_default(&mut models, default_model.as_deref());

    PeerModelsResponse {
        peer_id: peer_id.to_string(),
        harness_kind: HarnessKind::Kimi,
        supports_model_override: true,
        models,
        default_model,
        source,
    }
}

fn discover_settings_json_models(
    peer_id: &str,
    kind: HarnessKind,
    path: Option<PathBuf>,
    label: &str,
) -> PeerModelsResponse {
    let mut models = Vec::new();
    let mut seen = HashSet::new();
    let mut default_model: Option<String> = None;

    if let Some(path) = path
        && let Ok(raw) = std::fs::read_to_string(&path)
    {
        let (def, avail) = parse_json_model_settings(&raw);
        default_model = def.clone();
        if let Some(d) = def {
            push_unique(&mut models, &mut seen, d, None, None);
        }
        for m in avail {
            push_unique(&mut models, &mut seen, m, None, None);
        }
    }

    promote_default(&mut models, default_model.as_deref());

    PeerModelsResponse {
        peer_id: peer_id.to_string(),
        harness_kind: kind,
        supports_model_override: true,
        source: (!models.is_empty()).then(|| label.to_string()),
        default_model,
        models,
    }
}

// ---------- Pure parsers (unit-tested) ----------

fn strip_ansi(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\x1b' {
            if matches!(chars.peek(), Some('[')) {
                chars.next();
                for c in chars.by_ref() {
                    if c.is_ascii_alphabetic() {
                        break;
                    }
                }
            }
            continue;
        }
        out.push(ch);
    }
    out
}

pub fn parse_agy_models(stdout: &str) -> Vec<HarnessModelOption> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for line in stdout.lines() {
        let clean = strip_ansi(line);
        let trimmed = clean.trim();
        if trimmed.is_empty()
            || trimmed.to_ascii_lowercase().starts_with("fetching")
            || trimmed.to_ascii_lowercase().starts_with("available models")
        {
            continue;
        }
        if let Some((id, label)) = trimmed.split_once('\t') {
            push_unique(
                &mut out,
                &mut seen,
                id,
                Some(label.to_string()),
                Some("antigravity".to_string()),
            );
        }
    }
    out
}

pub fn parse_pi_list_models(stdout: &str) -> Vec<HarnessModelOption> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    let mut saw_header = false;
    for line in stdout.lines() {
        let clean = strip_ansi(line);
        let trimmed = clean.trim();
        if trimmed.is_empty() {
            continue;
        }
        let parts: Vec<&str> = trimmed.split_whitespace().collect();
        if parts.len() < 2 {
            continue;
        }
        if parts[0].eq_ignore_ascii_case("provider") && parts[1].eq_ignore_ascii_case("model") {
            saw_header = true;
            continue;
        }
        if !saw_header && trimmed.chars().all(|c| c == '-' || c.is_whitespace()) {
            continue;
        }
        let provider = parts[0];
        let model = parts[1];
        if provider.chars().all(|c| c == '-') || model.chars().all(|c| c == '-') {
            continue;
        }
        let id = format!("{provider}/{model}");
        push_unique(
            &mut out,
            &mut seen,
            id,
            Some(model.to_string()),
            Some(provider.to_string()),
        );
    }
    out
}

pub fn parse_pi_models_json(raw: &str) -> Vec<HarnessModelOption> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    let Ok(val) = serde_json::from_str::<Value>(raw) else {
        return out;
    };
    if let Some(providers) = val.get("providers").and_then(Value::as_object) {
        for (provider, pval) in providers {
            if let Some(arr) = pval.get("models").and_then(Value::as_array) {
                for item in arr {
                    let Some(id) = item.get("id").and_then(Value::as_str) else {
                        continue;
                    };
                    let full_id = if id.contains('/') {
                        id.to_string()
                    } else {
                        format!("{provider}/{id}")
                    };
                    let label = item
                        .get("name")
                        .and_then(Value::as_str)
                        .unwrap_or(id)
                        .to_string();
                    push_unique(
                        &mut out,
                        &mut seen,
                        full_id,
                        Some(label),
                        Some(provider.clone()),
                    );
                }
            }
        }
    }
    out
}

pub fn parse_grok_list_models(stdout: &str) -> Vec<HarnessModelOption> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for line in stdout.lines() {
        let clean = strip_ansi(line);
        let trimmed = clean.trim();
        if trimmed.is_empty()
            || trimmed.eq_ignore_ascii_case("available models")
            || trimmed.to_ascii_lowercase().starts_with("fetching")
        {
            continue;
        }
        if let Some((id, label)) = trimmed.split_once(" - ") {
            let id_trim = id.trim();
            if id_trim.is_empty() || id_trim.contains(' ') {
                continue;
            }
            let clean_label = label
                .trim()
                .trim_end_matches("(current, default)")
                .trim_end_matches("(default)")
                .trim()
                .to_string();
            push_unique(
                &mut out,
                &mut seen,
                id_trim,
                (!clean_label.is_empty()).then_some(clean_label),
                Some("grok".to_string()),
            );
        }
    }
    out
}

pub fn parse_codex_models_cache(raw: &str) -> Vec<HarnessModelOption> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    let Ok(val) = serde_json::from_str::<Value>(raw) else {
        return out;
    };
    if let Some(arr) = val.get("models").and_then(Value::as_array) {
        for item in arr {
            let Some(id) = item
                .get("slug")
                .or_else(|| item.get("id"))
                .and_then(Value::as_str)
            else {
                continue;
            };
            let label = item
                .get("display_name")
                .or_else(|| item.get("name"))
                .and_then(Value::as_str)
                .map(str::to_string);
            push_unique(&mut out, &mut seen, id, label, Some("codex".to_string()));
        }
    }
    out
}

pub fn parse_claude_stats_models(raw: &str) -> Vec<String> {
    let Ok(val) = serde_json::from_str::<Value>(raw) else {
        return Vec::new();
    };
    let Some(map) = val.get("modelUsage").and_then(Value::as_object) else {
        return Vec::new();
    };
    let mut keys: Vec<String> = map.keys().map(|k| k.trim().to_string()).filter(|k| !k.is_empty()).collect();
    keys.sort();
    keys
}

pub fn parse_json_model_settings(raw: &str) -> (Option<String>, Vec<String>) {
    let Ok(val) = serde_json::from_str::<Value>(raw) else {
        return (None, Vec::new());
    };
    let default_model = val
        .get("model")
        .or_else(|| val.get("defaultModel"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let mut available = Vec::new();
    for field in ["availableModels", "models"] {
        if let Some(arr) = val.get(field).and_then(Value::as_array) {
            for item in arr {
                if let Some(s) = item.as_str() {
                    let t = s.trim();
                    if !t.is_empty() {
                        available.push(t.to_string());
                    }
                } else if let Some(s) = item.get("id").and_then(Value::as_str) {
                    let t = s.trim();
                    if !t.is_empty() {
                        available.push(t.to_string());
                    }
                }
            }
        }
    }
    (default_model, available)
}

fn unquote_toml_value(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.starts_with('"') {
        let rest = &trimmed[1..];
        let end = rest.find('"')?;
        return Some(rest[..end].trim().to_string());
    }
    if trimmed.starts_with('\'') {
        let rest = &trimmed[1..];
        let end = rest.find('\'')?;
        return Some(rest[..end].trim().to_string());
    }
    None
}

fn parse_toml_key_value<'a>(line: &'a str, key: &str) -> Option<String> {
    let (lhs, rhs) = line.split_once('=')?;
    if lhs.trim() != key {
        return None;
    }
    unquote_toml_value(rhs)
}

/// Safely extracts ONLY `model = "..."` at root and inside `[profiles.*]` sections.
/// Never reads env vars or credentials.
pub fn parse_codex_config_toml_models(raw: &str) -> (Option<String>, Vec<String>) {
    let mut default_model: Option<String> = None;
    let mut profile_models: Vec<String> = Vec::new();
    let mut section = String::new();

    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            section = trimmed[1..trimmed.len() - 1].trim().to_string();
            continue;
        }
        if section.is_empty() {
            if let Some(m) = parse_toml_key_value(trimmed, "model") {
                default_model = Some(m);
            }
        } else if section.starts_with("profiles.")
            && !section[9..].contains('.')
            && let Some(m) = parse_toml_key_value(trimmed, "model")
        {
            profile_models.push(m);
        }
    }
    (default_model, profile_models)
}

/// Safely extracts ONLY `default_model = "..."` at root and `[models.<name>]` table names.
/// Never reads any value inside `[models.<name>]` tables (such as API keys).
pub fn parse_kimi_config_toml_models(raw: &str) -> (Option<String>, Vec<String>) {
    let mut default_model: Option<String> = None;
    let mut model_keys: Vec<String> = Vec::new();
    let mut in_root = true;

    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            in_root = false;
            let header = trimmed[1..trimmed.len() - 1].trim();
            if let Some(rest) = header.strip_prefix("models.") {
                let name = rest
                    .trim()
                    .trim_matches('"')
                    .trim_matches('\'')
                    .trim();
                if !name.is_empty() && !name.contains('.') {
                    model_keys.push(name.to_string());
                }
            }
            continue;
        }
        if in_root && let Some(m) = parse_toml_key_value(trimmed, "default_model") {
            default_model = Some(m);
        }
    }
    (default_model, model_keys)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_agy_models_output() {
        let sample = "Fetching available models...\ngemini-4-neon-high\tGemini Neon (High)\nclaude-sonnet-5-5-medium\tClaude Sonnet 5.5 (Medium)\n";
        let models = parse_agy_models(sample);
        assert_eq!(models.len(), 2);
        assert_eq!(models[0].id, "gemini-4-neon-high");
        assert_eq!(models[0].label.as_deref(), Some("Gemini Neon (High)"));
        assert_eq!(models[1].id, "claude-sonnet-5-5-medium");
    }

    #[test]
    fn parses_pi_list_models_table() {
        let sample = "\
provider         model                context  max-out  thinking  images
anthropic        claude-sonnet-4-6    1M       128K     yes       yes
pirten           gpt-6.3-astra        250K     128K     yes       yes
";
        let models = parse_pi_list_models(sample);
        assert_eq!(models.len(), 2);
        assert_eq!(models[0].id, "anthropic/claude-sonnet-4-6");
        assert_eq!(models[0].provider.as_deref(), Some("anthropic"));
        assert_eq!(models[0].label.as_deref(), Some("claude-sonnet-4-6"));
        assert_eq!(models[1].id, "pirten/gpt-6.3-astra");
    }

    #[test]
    fn parses_pi_models_json_without_reading_keys() {
        let sample = r#"{
            "providers": {
                "demo": {
                    "models": [
                        { "id": "alpha-1", "name": "Alpha 1" },
                        { "id": "demo/beta-2" }
                    ]
                }
            }
        }"#;
        let models = parse_pi_models_json(sample);
        assert_eq!(models.len(), 2);
        assert_eq!(models[0].id, "demo/alpha-1");
        assert_eq!(models[0].label.as_deref(), Some("Alpha 1"));
        assert_eq!(models[1].id, "demo/beta-2");
    }

    #[test]
    fn parses_grok_list_models_with_ansi() {
        let sample = "\x1b[1mAvailable models\x1b[0m\n\nauto - Auto (current, default)\ngpt-5.3-codex - Codex 5.3\ngrok-4 - Grok 4\n";
        let models = parse_grok_list_models(sample);
        assert_eq!(models.len(), 3);
        assert_eq!(models[0].id, "auto");
        assert_eq!(models[0].label.as_deref(), Some("Auto"));
        assert_eq!(models[1].id, "gpt-5.3-codex");
    }

    #[test]
    fn parses_codex_config_and_cache() {
        let toml_sample = r#"
model = "gpt-6.3-astra"
[profiles.fast]
model = "gpt-5.6-luna"
[mcp_servers.flock]
command = "flock"
"#;
        let (def, profiles) = parse_codex_config_toml_models(toml_sample);
        assert_eq!(def.as_deref(), Some("gpt-6.3-astra"));
        assert_eq!(profiles, vec!["gpt-5.6-luna".to_string()]);

        let cache = r#"{"models":[{"slug":"gpt-reserve","display_name":"Reserve"}]}"#;
        let parsed = parse_codex_models_cache(cache);
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].id, "gpt-reserve");
        assert_eq!(parsed[0].label.as_deref(), Some("Reserve"));
    }

    #[test]
    fn parses_claude_settings_and_stats() {
        let settings = r#"{"model":"claude-sonnet-4-6","availableModels":["claude-opus-4-6"]}"#;
        let (def, avail) = parse_json_model_settings(settings);
        assert_eq!(def.as_deref(), Some("claude-sonnet-4-6"));
        assert_eq!(avail, vec!["claude-opus-4-6".to_string()]);

        let stats = r#"{"modelUsage":{"claude-haiku-4-5":{},"claude-sonnet-4-6":{}}}"#;
        let used = parse_claude_stats_models(stats);
        assert_eq!(used, vec!["claude-haiku-4-5".to_string(), "claude-sonnet-4-6".to_string()]);
    }

    #[test]
    fn parses_kimi_config_table_names_only() {
        let sample = r#"
default_model = "kimi-k2"
[models.kimi-k2]
model = "kimi-k2"
[models."kimi-k2-turbo"]
model = "kimi-k2-turbo"
"#;
        let (def, keys) = parse_kimi_config_toml_models(sample);
        assert_eq!(def.as_deref(), Some("kimi-k2"));
        assert_eq!(keys, vec!["kimi-k2".to_string(), "kimi-k2-turbo".to_string()]);
    }

    #[tokio::test]
    async fn unsupported_harnesses_report_no_override() {
        for kind in [HarnessKind::DshDesktop, HarnessKind::ZCode, HarnessKind::Cloud] {
            let res = discover_peer_models("peer-x", kind).await;
            assert!(!res.supports_model_override);
            assert!(res.models.is_empty());
        }
    }
}
