use crate::cordis_mcp::{
    parse_cordis_mcp_entries, remove_cordis_mcp_entry_bytes, restore_yaml_block_bytes,
};
use crate::paths::{AssetPaths, McpConfigFormat, McpScanTarget};
use crate::types::{
    AdoptMcpRequest, AssetActionPreview, AssetMutationResult, AssetScope, AssetsStashFile,
    DiscoveredMcpGroup, DiscoveredMcpInstance, ManagedMcpServer, McpCacheFile, McpLibraryFile,
    McpStashEntry, McpTransport, RollbackMcpRequest, StashedMcpPayload, is_locked_asset_id,
    is_obsolete_asset_peer, normalize_peer_set, validate_asset_id,
};
use chrono::Utc;
use flock_core::{FlockError, Result};
use flock_installer::guard::{
    build_patched_json_bytes, build_unpatched_json_bytes, build_unpatched_toml_bytes,
    has_flock_block, json_has_key_path, toml_has_table_path, verify_toml_zero_interference,
};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Map as JsonMap, Value as JsonValue};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use toml_edit::{DocumentMut, Item as TomlItem, Table as TomlTable};

pub(crate) fn write_atomic_bytes(path: &Path, bytes: &[u8], secret_0600: bool) -> Result<()> {
    flock_core::fs_util::atomic_write_bytes(path, bytes, None, secret_0600)
}

pub(crate) fn paths_match(candidate: &Path, requested: &str) -> bool {
    let trimmed = requested.trim();
    if trimmed.is_empty() {
        return false;
    }
    if candidate.display().to_string() == trimmed {
        return true;
    }
    let req_path = Path::new(trimmed);
    if candidate == req_path {
        return true;
    }
    match (fs::canonicalize(candidate), fs::canonicalize(req_path)) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

pub(crate) fn load_json_or_default<T: DeserializeOwned + Default>(path: &Path) -> Result<T> {
    let raw = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(T::default()),
        Err(e) => return Err(e.into()),
    };
    if raw.iter().all(|b| b.is_ascii_whitespace()) {
        return Ok(T::default());
    }
    serde_json::from_slice(&raw)
        .map_err(|e| FlockError::Storage(format!("failed to parse {}: {e}", path.display())))
}

pub(crate) fn save_json_atomic<T: Serialize>(
    path: &Path,
    value: &T,
    secret_0600: bool,
) -> Result<()> {
    let mut bytes = serde_json::to_vec_pretty(value)?;
    bytes.push(b'\n');
    write_atomic_bytes(path, &bytes, secret_0600)
}

pub fn load_mcp_library(paths: &AssetPaths) -> Result<McpLibraryFile> {
    let mut lib: McpLibraryFile = load_json_or_default(&paths.mcp_library_path())?;
    for server in lib.servers.values_mut() {
        server.enabled_peers.retain(|p| !is_obsolete_asset_peer(p));
    }
    Ok(lib)
}

pub fn save_mcp_library(paths: &AssetPaths, lib: &McpLibraryFile) -> Result<()> {
    save_json_atomic(&paths.mcp_library_path(), lib, true)
}

pub fn load_mcp_cache(paths: &AssetPaths) -> Result<McpCacheFile> {
    load_json_or_default(&paths.mcp_cache_path())
}

pub fn save_mcp_cache(paths: &AssetPaths, cache: &McpCacheFile) -> Result<()> {
    save_json_atomic(&paths.mcp_cache_path(), cache, false)
}

pub(crate) fn load_assets_stash(paths: &AssetPaths) -> Result<AssetsStashFile> {
    load_json_or_default(&paths.assets_stash_path())
}

pub(crate) fn save_assets_stash(paths: &AssetPaths, stash: &AssetsStashFile) -> Result<()> {
    save_json_atomic(&paths.assets_stash_path(), stash, true)
}

fn json_string_map(val: Option<&JsonValue>) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    let Some(obj) = val.and_then(JsonValue::as_object) else {
        return map;
    };
    for (k, v) in obj {
        if let Some(s) = v.as_str() {
            map.insert(k.clone(), s.to_string());
        } else if !v.is_null() {
            map.insert(k.clone(), v.to_string());
        }
    }
    map
}

fn parse_json_mcp_entry(val: &JsonValue, format: McpConfigFormat) -> Option<McpTransport> {
    let obj = val.as_object()?;
    match format {
        McpConfigFormat::JsonOpenCodeMcp => {
            let kind = obj.get("type").and_then(JsonValue::as_str).unwrap_or("");
            if kind == "remote" || obj.contains_key("url") {
                let url = obj.get("url").and_then(JsonValue::as_str)?.to_string();
                let headers = json_string_map(obj.get("headers"));
                return Some(McpTransport::Http { url, headers });
            }
            let cmd_arr = obj.get("command").and_then(JsonValue::as_array)?;
            let mut parts = cmd_arr
                .iter()
                .filter_map(|v| v.as_str().map(str::to_string));
            let command = parts.next()?;
            let args: Vec<String> = parts.collect();
            let env = json_string_map(obj.get("environment").or_else(|| obj.get("env")));
            let cwd = obj
                .get("cwd")
                .and_then(JsonValue::as_str)
                .map(str::to_string);
            Some(McpTransport::Stdio {
                command,
                args,
                env,
                cwd,
            })
        }
        McpConfigFormat::JsonMcpServers => {
            if let Some(url) = obj
                .get("url")
                .or_else(|| obj.get("serverUrl"))
                .or_else(|| obj.get("httpUrl"))
                .and_then(JsonValue::as_str)
            {
                let headers = json_string_map(obj.get("headers"));
                let kind = obj
                    .get("type")
                    .or_else(|| obj.get("transport"))
                    .and_then(JsonValue::as_str)
                    .unwrap_or("")
                    .to_ascii_lowercase();
                if kind == "sse" {
                    return Some(McpTransport::Sse {
                        url: url.to_string(),
                        headers,
                    });
                }
                return Some(McpTransport::Http {
                    url: url.to_string(),
                    headers,
                });
            }
            let command = obj.get("command").and_then(JsonValue::as_str)?.to_string();
            let args = obj
                .get("args")
                .and_then(JsonValue::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(|v| v.as_str().map(str::to_string))
                        .collect()
                })
                .unwrap_or_default();
            let env = json_string_map(obj.get("env"));
            let cwd = obj
                .get("cwd")
                .and_then(JsonValue::as_str)
                .map(str::to_string);
            Some(McpTransport::Stdio {
                command,
                args,
                env,
                cwd,
            })
        }
        McpConfigFormat::TomlMcpServers | McpConfigFormat::DshCordisPatch => None,
        McpConfigFormat::AutoJson => {
            if obj.contains_key("command") && obj.get("command").is_some_and(JsonValue::is_array)
            {
                parse_json_mcp_entry(val, McpConfigFormat::JsonOpenCodeMcp)
            } else {
                parse_json_mcp_entry(val, McpConfigFormat::JsonMcpServers)
            }
        }
    }
}

fn json_entry_requires_host_auth(val: &JsonValue) -> bool {
    let Some(obj) = val.as_object() else {
        return false;
    };
    for key in ["authProviderType", "authProvider", "oauthProvider"] {
        if obj
            .get(key)
            .and_then(JsonValue::as_str)
            .is_some_and(|s| !s.trim().is_empty())
        {
            return true;
        }
    }
    if obj.get("oauth").and_then(JsonValue::as_bool) == Some(true) {
        let has_auth_header = obj
            .get("headers")
            .and_then(JsonValue::as_object)
            .is_some_and(|h| h.keys().any(|k| k.eq_ignore_ascii_case("authorization")));
        if !has_auth_header {
            return true;
        }
    }
    false
}

fn is_host_bound_non_portable_transport(transport: &McpTransport) -> bool {
    let McpTransport::Stdio { command, env, .. } = transport else {
        return false;
    };
    let trimmed = command.trim();
    if trimmed.starts_with("./")
        || trimmed.starts_with("../")
        || trimmed.starts_with(".\\")
        || trimmed.starts_with("..\\")
    {
        return true;
    }
    let norm = trimmed.replace('\\', "/").to_ascii_lowercase();
    const HOST_BUNDLE_MARKERS: [&str; 12] = [
        "chatgpt.app/contents/resources/",
        "codex computer use.app",
        "skycomputeruseclient",
        "claude.app/contents/",
        "cursor.app/contents/",
        "grok build.app/contents/",
        "windsurf.app/contents/",
        "antigravity.app/contents/",
        "workbuddy.app/contents/",
        "workbuddy ai.app/contents/",
        "codebuddy.app/contents/",
        "codebuddy cn.app/contents/",
    ];
    if HOST_BUNDLE_MARKERS.iter().any(|m| norm.contains(m)) {
        return true;
    }
    const HOST_ENV_MARKERS: [&str; 4] = [
        "SKY_CUA_SERVICE_PATH",
        "BROWSER_USE_CODEX_APP_VERSION",
        "CODEX_APP_BUILD_FLAVOR",
        "NODE_REPL_TRUSTED_SERVICES",
    ];
    HOST_ENV_MARKERS.iter().any(|k| env.contains_key(*k))
}

fn parse_auto_json_entries(
    paths: &AssetPaths,
    harness: &str,
    val: &JsonValue,
) -> Vec<(String, McpTransport)> {
    let mut out = Vec::new();
    let Some(root) = val.as_object() else {
        return out;
    };

    for key in ["mcpServers", "servers", "mcp"] {
        let Some(container) = root.get(key) else {
            continue;
        };
        if let Some(obj) = container.as_object() {
            for (id, entry) in obj {
                if json_entry_requires_host_auth(entry) {
                    continue;
                }
                if let Some(t) = parse_json_mcp_entry(entry, McpConfigFormat::AutoJson)
                    && !is_host_bound_non_portable_transport(&t)
                    && !paths.is_provider_host_bound_mcp(harness, &t, Some(entry))
                {
                    out.push((id.clone(), t));
                }
            }
        } else if let Some(arr) = container.as_array() {
            for entry in arr {
                let Some(obj) = entry.as_object() else {
                    continue;
                };
                let Some(id) = obj
                    .get("id")
                    .or_else(|| obj.get("name"))
                    .and_then(JsonValue::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                else {
                    continue;
                };
                let inner = obj
                    .get("config")
                    .or_else(|| obj.get("transport"))
                    .filter(|v| v.is_object())
                    .unwrap_or(entry);
                if json_entry_requires_host_auth(entry) || json_entry_requires_host_auth(inner) {
                    continue;
                }
                if let Some(t) = parse_json_mcp_entry(inner, McpConfigFormat::AutoJson)
                    && !is_host_bound_non_portable_transport(&t)
                    && !paths.is_provider_host_bound_mcp(harness, &t, Some(inner))
                {
                    out.push((id.to_string(), t));
                }
            }
        }
    }
    out
}

fn toml_string_map(item: Option<&TomlItem>) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    let Some(tbl) = item.and_then(TomlItem::as_table_like) else {
        return map;
    };
    for (k, v) in tbl.iter() {
        if let Some(s) = v.as_str() {
            map.insert(k.to_string(), s.to_string());
        } else if let Some(val) = v.as_value() {
            map.insert(k.to_string(), val.to_string());
        }
    }
    map
}

fn parse_toml_mcp_entry(tbl: &TomlTable) -> Option<McpTransport> {
    if let Some(url) = tbl.get("url").and_then(|i| i.as_str()) {
        let mut headers = toml_string_map(tbl.get("http_headers").or_else(|| tbl.get("headers")));
        if let Some(env_var) = tbl.get("bearer_token_env_var").and_then(|i| i.as_str())
            && let Ok(token) = std::env::var(env_var)
            && !token.is_empty()
            && !headers.contains_key("Authorization")
        {
            headers.insert("Authorization".to_string(), format!("Bearer {token}"));
        }
        return Some(McpTransport::Http {
            url: url.to_string(),
            headers,
        });
    }
    let command = tbl.get("command").and_then(|i| i.as_str())?.to_string();
    let args = tbl
        .get("args")
        .and_then(|i| i.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    let env = toml_string_map(tbl.get("env"));
    let cwd = tbl
        .get("cwd")
        .and_then(|i| i.as_str())
        .map(str::to_string);
    Some(McpTransport::Stdio {
        command,
        args,
        env,
        cwd,
    })
}

fn is_magpie_hub_stub(transport: &McpTransport) -> bool {
    let url = match transport {
        McpTransport::Http { url, .. } | McpTransport::Sse { url, .. } => url,
        McpTransport::Stdio { .. } => return false,
    };
    let lower = url.trim().to_ascii_lowercase();
    let is_local = lower.starts_with("http://127.0.0.1:")
        || lower.starts_with("http://localhost:")
        || lower.starts_with("https://127.0.0.1:")
        || lower.starts_with("https://localhost:")
        || lower.starts_with("http://127.0.0.1/")
        || lower.starts_with("http://localhost/");
    is_local && lower.contains("/mcp/magpie/hub/")
}

fn split_root_key_segments(root_key: &str) -> Vec<&str> {
    root_key
        .split('.')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect()
}

fn json_object_at_key_path<'a>(
    val: &'a JsonValue,
    path: &[&str],
) -> Option<&'a JsonMap<String, JsonValue>> {
    let mut cur = val;
    for seg in path {
        cur = cur.as_object()?.get(*seg)?;
    }
    cur.as_object()
}

fn scan_target_entries_from_bytes(
    paths: &AssetPaths,
    target: &McpScanTarget,
    bytes: &[u8],
) -> Vec<(String, McpTransport)> {
    let mut out = Vec::new();
    if bytes.iter().all(|b| b.is_ascii_whitespace()) {
        return out;
    }

    match target.format {
        McpConfigFormat::JsonMcpServers | McpConfigFormat::JsonOpenCodeMcp => {
            let Ok(val) = serde_json::from_slice::<JsonValue>(bytes) else {
                return out;
            };
            let root_segments = split_root_key_segments(&target.root_key);
            let Some(servers) = json_object_at_key_path(&val, &root_segments) else {
                return out;
            };
            for (id, entry) in servers {
                if json_entry_requires_host_auth(entry) {
                    continue;
                }
                if let Some(transport) = parse_json_mcp_entry(entry, target.format)
                    && !is_host_bound_non_portable_transport(&transport)
                    && !paths.is_provider_host_bound_mcp(
                        &target.harness,
                        &transport,
                        Some(entry),
                    )
                {
                    out.push((id.clone(), transport));
                }
            }
        }
        McpConfigFormat::AutoJson => {
            let Ok(val) = serde_json::from_slice::<JsonValue>(bytes) else {
                return out;
            };
            out.extend(parse_auto_json_entries(paths, &target.harness, &val));
        }
        McpConfigFormat::TomlMcpServers => {
            let Ok(text) = std::str::from_utf8(bytes) else {
                return out;
            };
            let Ok(doc) = text.parse::<DocumentMut>() else {
                return out;
            };
            let Some(servers) = doc.get(&target.root_key).and_then(TomlItem::as_table) else {
                return out;
            };
            for (id, item) in servers.iter() {
                if let Some(tbl) = item.as_table()
                    && let Some(transport) = parse_toml_mcp_entry(tbl)
                    && !is_host_bound_non_portable_transport(&transport)
                    && !paths.is_provider_host_bound_mcp(&target.harness, &transport, None)
                {
                    out.push((id.to_string(), transport));
                }
            }
        }
        McpConfigFormat::DshCordisPatch => {
            let Ok(text) = std::str::from_utf8(bytes) else {
                return out;
            };
            for entry in parse_cordis_mcp_entries(text) {
                if json_entry_requires_host_auth(&entry.raw_config_json) {
                    continue;
                }
                if !is_host_bound_non_portable_transport(&entry.transport)
                    && !paths.is_provider_host_bound_mcp(
                        &target.harness,
                        &entry.transport,
                        Some(&entry.raw_config_json),
                    )
                {
                    out.push((entry.server_id, entry.transport));
                }
            }
        }
    }
    out
}

fn scan_target_entries(paths: &AssetPaths, target: &McpScanTarget) -> Vec<(String, McpTransport)> {
    if !target.config_path.is_file() {
        return Vec::new();
    }
    let Ok(bytes) = fs::read(&target.config_path) else {
        return Vec::new();
    };
    let mut out = scan_target_entries_from_bytes(paths, target, &bytes);
    // Do not expose competing/dead local Magpie hub stubs as normal upstream MCP servers.
    out.retain(|(_, t)| !is_magpie_hub_stub(t));
    out
}

pub fn scan_unmanaged_mcps(paths: &AssetPaths) -> Result<Vec<DiscoveredMcpGroup>> {
    let managed_ids: BTreeSet<String> = load_mcp_library(paths)
        .map(|l| l.servers.into_keys().collect())
        .unwrap_or_default();
    let mut grouped: BTreeMap<String, Vec<DiscoveredMcpInstance>> = BTreeMap::new();

    for target in paths.mcp_scan_targets() {
        // Any read-only target (`!takeover_supported`, including read-only plugin configs and
        // external read-only sources) cannot be removed from disk upon adoption, so hide entries
        // that are already adopted into Flock's managed MCP library.
        let is_readonly = !target.takeover_supported;
        for (id, transport) in scan_target_entries(paths, &target) {
            if is_readonly && managed_ids.contains(&id) {
                continue;
            }
            let lock_reason = is_locked_asset_id(&id).map(str::to_string);
            let locked = lock_reason.is_some();
            let masked = transport.masked();
            let raw_summary = match &target.source_note {
                Some(note) => format!("{} — {note}", masked.summary()),
                None => masked.summary(),
            };
            grouped
                .entry(id)
                .or_default()
                .push(DiscoveredMcpInstance {
                    harness: target.harness.clone(),
                    config_path: target.config_path.display().to_string(),
                    transport: masked,
                    takeover_supported: target.takeover_supported && !locked,
                    locked,
                    lock_reason,
                    raw_summary,
                });
        }
    }

    let mut groups = Vec::with_capacity(grouped.len());
    for (id, instances) in grouped {
        let lock_reason = is_locked_asset_id(&id).map(str::to_string);
        let locked = lock_reason.is_some();
        let mut unique_transports: BTreeSet<String> = BTreeSet::new();
        for inst in &instances {
            if let Ok(s) = serde_json::to_string(&inst.transport) {
                unique_transports.insert(s);
            }
        }
        let has_conflict = !locked && unique_transports.len() > 1;
        let diff_summary = if has_conflict {
            instances
                .iter()
                .map(|inst| {
                    format!(
                        "{} ({}): [{}] {}",
                        inst.harness,
                        inst.config_path,
                        inst.transport.kind_label(),
                        inst.transport.summary()
                    )
                })
                .collect()
        } else {
            Vec::new()
        };

        groups.push(DiscoveredMcpGroup {
            id,
            instances,
            has_conflict,
            diff_summary,
            locked,
            lock_reason,
        });
    }

    Ok(groups)
}

pub fn upsert_managed_mcp(
    paths: &AssetPaths,
    mut server: ManagedMcpServer,
) -> Result<ManagedMcpServer> {
    let id = validate_asset_id(&server.id)?;
    if let Some(reason) = is_locked_asset_id(&id) {
        return Err(FlockError::InvalidRequest(reason.to_string()));
    }
    server.id = id.clone();
    server.enabled_peers = normalize_peer_set(&server.enabled_peers)?;

    let mut lib = load_mcp_library(paths)?;
    let now = Utc::now().timestamp();
    let existing = lib.servers.get(&id);
    server.transport = server
        .transport
        .merge_masked_secrets(existing.map(|s| &s.transport));
    server.created_at = existing.map(|s| s.created_at).unwrap_or(now);
    server.updated_at = now;

    lib.servers.insert(id, server.clone());
    save_mcp_library(paths, &lib)?;
    Ok(server)
}

pub fn delete_managed_mcp(paths: &AssetPaths, id: &str) -> Result<bool> {
    let id = validate_asset_id(id)?;
    if let Some(reason) = is_locked_asset_id(&id) {
        return Err(FlockError::InvalidRequest(reason.to_string()));
    }
    let existing_lib = load_mcp_library(paths)?;
    if !existing_lib.servers.contains_key(&id) {
        return Ok(false);
    }

    // Delete means rollback: restore any stashed original harness/manager entries before removing
    // from Flock's library so failure to restore never orphans the managed entry.
    rollback_mcp(
        paths,
        RollbackMcpRequest {
            server_id: Some(id.clone()),
            harness: None,
            source_config_path: None,
            dry_run: false,
        },
    )?;

    // Reload library because `rollback_mcp` mutates `enabled_peers` on `mcp-library.json`.
    let mut lib = load_mcp_library(paths)?;
    let removed = lib.servers.remove(&id).is_some();
    if removed {
        save_mcp_library(paths, &lib)?;
    }
    let mut cache = load_mcp_cache(paths)?;
    if cache.servers.remove(&id).is_some() {
        let _ = save_mcp_cache(paths, &cache);
    }
    Ok(removed)
}

pub fn set_mcp_peers(
    paths: &AssetPaths,
    id: &str,
    peers: BTreeSet<String>,
) -> Result<ManagedMcpServer> {
    let id = validate_asset_id(id)?;
    let peers = normalize_peer_set(&peers)?;
    let mut lib = load_mcp_library(paths)?;
    let server = lib
        .servers
        .get_mut(&id)
        .ok_or_else(|| FlockError::NotFound(format!("managed MCP server `{id}` not found")))?;
    server.enabled_peers = peers;
    server.updated_at = Utc::now().timestamp();
    let updated = server.clone();
    save_mcp_library(paths, &lib)?;
    Ok(updated)
}

fn serialize_toml_table_fragment(server_id: &str, tbl: &TomlTable) -> String {
    let mut doc = DocumentMut::new();
    let mut outer = TomlTable::new();
    outer.set_implicit(true);
    outer.insert(server_id, TomlItem::Table(tbl.clone()));
    doc.insert("mcp_servers", TomlItem::Table(outer));
    doc.to_string()
}

fn deserialize_toml_table_fragment(server_id: &str, fragment: &str) -> Result<TomlTable> {
    let doc = fragment
        .parse::<DocumentMut>()
        .map_err(|e| FlockError::Storage(format!("corrupt stashed TOML fragment: {e}")))?;
    let tbl = doc
        .get("mcp_servers")
        .and_then(TomlItem::as_table)
        .and_then(|t| t.get(server_id))
        .and_then(TomlItem::as_table)
        .ok_or_else(|| {
            FlockError::Storage(format!(
                "stashed TOML fragment missing `[mcp_servers.{server_id}]`"
            ))
        })?;
    Ok(tbl.clone())
}

fn restore_toml_table_bytes(
    current_bytes: &[u8],
    table_path: &[&str],
    restored_tbl: TomlTable,
) -> Result<Vec<u8>> {
    let text = std::str::from_utf8(current_bytes)
        .map_err(|e| FlockError::InvalidRequest(format!("non-UTF-8 TOML config: {e}")))?;
    let mut doc = text
        .parse::<DocumentMut>()
        .map_err(|e| FlockError::InvalidRequest(format!("invalid TOML config: {e}")))?;

    let mut cur = doc.as_table_mut();
    for &seg in &table_path[..table_path.len() - 1] {
        if !cur.contains_key(seg) {
            let mut parent = TomlTable::new();
            parent.set_implicit(true);
            cur.insert(seg, TomlItem::Table(parent));
        }
        match cur.get_mut(seg) {
            Some(TomlItem::Table(t)) => cur = t,
            _ => {
                return Err(FlockError::InvalidRequest(format!(
                    "TOML key `{seg}` is not a table; refusing to overwrite"
                )));
            }
        }
    }
    let leaf = table_path[table_path.len() - 1];
    cur.insert(leaf, TomlItem::Table(restored_tbl));

    let mut out = doc.to_string();
    if !out.is_empty() && !out.ends_with('\n') {
        out.push('\n');
    }
    let proposed = out.into_bytes();
    verify_toml_zero_interference(current_bytes, &proposed, table_path)?;
    Ok(proposed)
}

fn remove_json_array_item_bytes(
    orig_bytes: &[u8],
    array_key: &str,
    index: usize,
) -> Result<Vec<u8>> {
    let mut val: JsonValue = serde_json::from_slice(orig_bytes).map_err(|e| {
        FlockError::InvalidRequest(format!("invalid JSON config for array removal: {e}"))
    })?;
    let arr = val
        .as_object_mut()
        .and_then(|o| o.get_mut(array_key))
        .and_then(JsonValue::as_array_mut)
        .ok_or_else(|| {
            FlockError::InvalidRequest(format!("JSON config missing array key `{array_key}`"))
        })?;
    if index >= arr.len() {
        return Err(FlockError::InvalidRequest(format!(
            "array index {index} out of bounds for `{array_key}`"
        )));
    }
    arr.remove(index);
    let mut out = serde_json::to_vec_pretty(&val)?;
    out.push(b'\n');
    Ok(out)
}

fn restore_json_array_item_bytes(
    current_bytes: &[u8],
    array_key: &str,
    match_field: &str,
    match_value: &str,
    index: usize,
    value: JsonValue,
) -> Result<Vec<u8>> {
    let mut val: JsonValue = if current_bytes.iter().all(|b| b.is_ascii_whitespace()) {
        JsonValue::Object(serde_json::Map::new())
    } else {
        serde_json::from_slice(current_bytes).map_err(|e| {
            FlockError::InvalidRequest(format!("invalid JSON config for array restore: {e}"))
        })?
    };
    let root = val.as_object_mut().ok_or_else(|| {
        FlockError::InvalidRequest("expected JSON root object for array restore".to_string())
    })?;
    let slot = root
        .entry(array_key.to_string())
        .or_insert_with(|| JsonValue::Array(Vec::new()));
    let arr = slot.as_array_mut().ok_or_else(|| {
        FlockError::InvalidRequest(format!("JSON key `{array_key}` is not an array"))
    })?;
    let already_present = arr.iter().any(|item| {
        item.as_object()
            .and_then(|o| o.get(match_field))
            .and_then(JsonValue::as_str)
            .map(str::trim)
            == Some(match_value)
    });
    if !already_present {
        let pos = index.min(arr.len());
        arr.insert(pos, value);
    }
    let mut out = serde_json::to_vec_pretty(&val)?;
    out.push(b'\n');
    Ok(out)
}

// The action already identifies the exact MCP and file. Config lines could
// include credentials, unrelated siblings or even a whole minified document.
fn mcp_entry_preview(server_id: &str, sign: char, before: &[u8], after: &[u8]) -> String {
    if before == after {
        return String::new();
    }
    let server_id = validate_asset_id(server_id).unwrap_or_else(|_| "(unlisted)".to_string());
    if sign == '~' {
        format!(
            "~MCP {server_id} (overwrite existing, {} -> {} bytes, values hidden)\n",
            before.len(),
            after.len()
        )
    } else {
        format!(
            "{sign}MCP {server_id} ({} -> {} bytes, values hidden)\n",
            before.len(),
            after.len()
        )
    }
}

fn stashed_entry_exists_in_bytes(current_bytes: &[u8], payload: &StashedMcpPayload) -> bool {
    if current_bytes.is_empty() {
        return false;
    }
    match payload {
        StashedMcpPayload::Json { key_path, .. } => {
            let key_refs: Vec<&str> = key_path.iter().map(String::as_str).collect();
            json_has_key_path(current_bytes, &key_refs)
        }
        StashedMcpPayload::JsonArrayItem {
            array_key,
            match_field,
            match_value,
            ..
        } => serde_json::from_slice::<JsonValue>(current_bytes)
            .ok()
            .and_then(|v| v.get(array_key).and_then(JsonValue::as_array).cloned())
            .is_some_and(|arr| {
                arr.iter().any(|item| {
                    item.get(match_field)
                        .and_then(JsonValue::as_str)
                        .is_some_and(|s| s == match_value)
                })
            }),
        StashedMcpPayload::Toml { table_path, .. } => {
            let table_refs: Vec<&str> = table_path.iter().map(String::as_str).collect();
            toml_has_table_path(current_bytes, &table_refs)
        }
        StashedMcpPayload::YamlBlock { raw_block } => {
            let trimmed = raw_block.trim();
            has_flock_block(current_bytes)
                || (!trimmed.is_empty()
                    && String::from_utf8_lossy(current_bytes).contains(trimmed))
        }
    }
}

fn read_raw_mcp_from_bytes(
    target: &McpScanTarget,
    orig_bytes: &[u8],
    server_id: &str,
) -> Result<Option<(McpTransport, StashedMcpPayload, Vec<u8>)>> {
    if orig_bytes.iter().all(|b| b.is_ascii_whitespace()) {
        return Ok(None);
    }

    match target.format {
        McpConfigFormat::JsonMcpServers | McpConfigFormat::JsonOpenCodeMcp => {
            let Ok(val) = serde_json::from_slice::<JsonValue>(orig_bytes) else {
                return Ok(None);
            };
            let root_segments = split_root_key_segments(&target.root_key);
            let Some(entry) = json_object_at_key_path(&val, &root_segments)
                .and_then(|m| m.get(server_id))
            else {
                return Ok(None);
            };
            let Some(transport) = parse_json_mcp_entry(entry, target.format) else {
                return Ok(None);
            };
            let mut key_refs = root_segments;
            key_refs.push(server_id);
            let key_path: Vec<String> = key_refs.iter().map(|s| (*s).to_string()).collect();
            let (unpatched, _) = build_unpatched_json_bytes(orig_bytes, &key_refs, false)?;
            Ok(Some((
                transport,
                StashedMcpPayload::Json {
                    key_path,
                    value: entry.clone(),
                },
                unpatched,
            )))
        }
        McpConfigFormat::AutoJson => {
            let Ok(val) = serde_json::from_slice::<JsonValue>(orig_bytes) else {
                return Ok(None);
            };
            let Some(root) = val.as_object() else {
                return Ok(None);
            };
            for key in ["mcpServers", "servers", "mcp"] {
                let Some(container) = root.get(key) else {
                    continue;
                };
                if let Some(obj) = container.as_object() {
                    if let Some(entry) = obj.get(server_id)
                        && let Some(transport) =
                            parse_json_mcp_entry(entry, McpConfigFormat::AutoJson)
                    {
                        let key_path = vec![key.to_string(), server_id.to_string()];
                        let key_refs = [key, server_id];
                        let (unpatched, _) =
                            build_unpatched_json_bytes(orig_bytes, &key_refs, false)?;
                        return Ok(Some((
                            transport,
                            StashedMcpPayload::Json {
                                key_path,
                                value: entry.clone(),
                            },
                            unpatched,
                        )));
                    }
                } else if let Some(arr) = container.as_array() {
                    for (idx, entry) in arr.iter().enumerate() {
                        let Some(obj) = entry.as_object() else {
                            continue;
                        };
                        let matched_field = if obj
                            .get("id")
                            .and_then(JsonValue::as_str)
                            .map(str::trim)
                            == Some(server_id)
                        {
                            Some("id")
                        } else if obj
                            .get("name")
                            .and_then(JsonValue::as_str)
                            .map(str::trim)
                            == Some(server_id)
                        {
                            Some("name")
                        } else {
                            None
                        };
                        let Some(match_field) = matched_field else {
                            continue;
                        };
                        let inner = obj
                            .get("config")
                            .or_else(|| obj.get("transport"))
                            .filter(|v| v.is_object())
                            .unwrap_or(entry);
                        let Some(transport) =
                            parse_json_mcp_entry(inner, McpConfigFormat::AutoJson)
                        else {
                            continue;
                        };
                        let unpatched = remove_json_array_item_bytes(orig_bytes, key, idx)?;
                        return Ok(Some((
                            transport,
                            StashedMcpPayload::JsonArrayItem {
                                array_key: key.to_string(),
                                match_field: match_field.to_string(),
                                match_value: server_id.to_string(),
                                index: idx,
                                value: entry.clone(),
                            },
                            unpatched,
                        )));
                    }
                }
            }
            Ok(None)
        }
        McpConfigFormat::TomlMcpServers => {
            let Ok(text) = std::str::from_utf8(orig_bytes) else {
                return Ok(None);
            };
            let Ok(doc) = text.parse::<DocumentMut>() else {
                return Ok(None);
            };
            let Some(tbl) = doc
                .get(&target.root_key)
                .and_then(TomlItem::as_table)
                .and_then(|t| t.get(server_id))
                .and_then(TomlItem::as_table)
            else {
                return Ok(None);
            };
            let Some(transport) = parse_toml_mcp_entry(tbl) else {
                return Ok(None);
            };
            let table_path = vec![target.root_key.clone(), server_id.to_string()];
            let table_refs = [target.root_key.as_str(), server_id];
            let (unpatched, _) = build_unpatched_toml_bytes(orig_bytes, &table_refs, false)?;
            let fragment = serialize_toml_table_fragment(server_id, tbl);
            Ok(Some((
                transport,
                StashedMcpPayload::Toml {
                    table_path,
                    fragment,
                },
                unpatched,
            )))
        }
        McpConfigFormat::DshCordisPatch => {
            let Ok(text) = std::str::from_utf8(orig_bytes) else {
                return Ok(None);
            };
            let Some(entry) = parse_cordis_mcp_entries(text)
                .into_iter()
                .find(|e| e.server_id == server_id)
            else {
                return Ok(None);
            };
            let (payload, unpatched) = remove_cordis_mcp_entry_bytes(orig_bytes, &entry)?;
            Ok(Some((entry.transport, payload, unpatched)))
        }
    }
}

type RawMcpRead = (McpTransport, StashedMcpPayload, Vec<u8>, Vec<u8>);
type AdoptedMcpCandidate<'a> = (&'a McpScanTarget, McpTransport, StashedMcpPayload, Vec<u8>, Vec<u8>);

fn read_raw_mcp_for_target(
    paths: &AssetPaths,
    target: &McpScanTarget,
    server_id: &str,
) -> Result<Option<RawMcpRead>> {
    if !target.config_path.is_file() {
        return Ok(None);
    }
    if !target.takeover_supported {
        let matched = scan_target_entries(paths, target)
            .into_iter()
            .find(|(id, _)| id == server_id)
            .map(|(_, t)| t);
        return Ok(matched.map(|t| {
            (
                t,
                StashedMcpPayload::Json {
                    key_path: Vec::new(),
                    value: JsonValue::Null,
                },
                Vec::new(),
                Vec::new(),
            )
        }));
    }
    let orig_bytes = fs::read(&target.config_path)?;
    let Some((transport, payload, unpatched)) =
        read_raw_mcp_from_bytes(target, &orig_bytes, server_id)?
    else {
        return Ok(None);
    };
    Ok(Some((transport, payload, orig_bytes, unpatched)))
}

pub fn adopt_mcp(paths: &AssetPaths, req: AdoptMcpRequest) -> Result<AssetMutationResult> {
    let server_id = validate_asset_id(&req.server_id)?;
    if let Some(reason) = is_locked_asset_id(&server_id) {
        return Err(FlockError::InvalidRequest(reason.to_string()));
    }

    let targets = paths.mcp_scan_targets();
    let mut found: Vec<AdoptedMcpCandidate<'_>> = Vec::new();
    for target in &targets {
        if let Some((transport, payload, orig_bytes, unpatched_bytes)) =
            read_raw_mcp_for_target(paths, target, &server_id)?
        {
            found.push((target, transport, payload, orig_bytes, unpatched_bytes));
        }
    }

    let wanted_path = req
        .source_config_path
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let chosen = found
        .iter()
        .find(|(t, ..)| {
            t.harness == req.source_harness
                && wanted_path.is_none_or(|p| paths_match(&t.config_path, p))
        })
        .ok_or_else(|| {
            if let Some(p) = wanted_path {
                FlockError::NotFound(format!(
                    "MCP `{server_id}` was not found in source harness `{}` at `{p}`",
                    req.source_harness
                ))
            } else {
                FlockError::NotFound(format!(
                    "MCP `{server_id}` was not found in source harness `{}`",
                    req.source_harness
                ))
            }
        })?;
    let canonical_transport = chosen.1.clone();

    let take_over_set: BTreeSet<String> = if req.take_over_harnesses.is_empty() {
        found
            .iter()
            .filter(|(t, ..)| t.takeover_supported)
            .map(|(t, ..)| t.harness.clone())
            .collect()
    } else {
        req.take_over_harnesses.iter().cloned().collect()
    };

    let enabled_peers = if req.enabled_peers.is_empty() {
        found
            .iter()
            .filter(|(t, ..)| crate::types::ALL_ASSET_PEERS.contains(&t.harness.as_str()))
            .map(|(t, ..)| t.harness.clone())
            .collect()
    } else {
        normalize_peer_set(&req.enabled_peers)?
    };

    let peers_label = enabled_peers
        .iter()
        .cloned()
        .collect::<Vec<_>>()
        .join(", ");
    let mut actions = vec![AssetActionPreview {
        action: "import_mcp".to_string(),
        harness: req.source_harness.clone(),
        path: paths.mcp_library_path().display().to_string(),
        summary: format!(
            "Import [{server_id}] ({}) into Flock MCP library (enabled: {peers_label})",
            canonical_transport.kind_label(),
        ),
        diff_preview: String::new(),
    }];

    struct PendingWrite<'a> {
        server_id: String,
        target: &'a McpScanTarget,
        payload: StashedMcpPayload,
    }
    let mut pending_writes: Vec<PendingWrite<'_>> = Vec::new();
    let mut latest_bytes_by_path: HashMap<PathBuf, Vec<u8>> = HashMap::new();

    for (target, _, payload, orig_bytes, unpatched_bytes) in &found {
        if !target.takeover_supported || !take_over_set.contains(&target.harness) {
            continue;
        }
        let label = target.config_path.display().to_string();
        let diff = mcp_entry_preview(&server_id, '-', orig_bytes, unpatched_bytes);
        actions.push(AssetActionPreview {
            action: "takeover_remove_direct".to_string(),
            harness: target.harness.clone(),
            path: label,
            summary: format!(
                "Stash original `{server_id}` entry and remove direct entry from {} config",
                target.harness
            ),
            diff_preview: diff,
        });
        latest_bytes_by_path.insert(target.config_path.clone(), unpatched_bytes.clone());
        pending_writes.push(PendingWrite {
            server_id: server_id.clone(),
            target,
            payload: payload.clone(),
        });
    }

    // When taking over from `external:magpie`, automatically stash & remove competing/dead
    // local Magpie hub client stubs (e.g. `http://127.0.0.1:3425/mcp/magpie/hub/...`)
    // from native harnesses (DSH `cordis.patch.yml`, Antigravity `mcp_config.json`, etc.).
    if take_over_set.contains("external:magpie") {
        let existing_stash = load_assets_stash(paths).unwrap_or_default();
        for target in &targets {
            if !target.takeover_supported
                || target.harness.starts_with("external:")
                || target.harness.starts_with("custom:")
                || !target.config_path.is_file()
            {
                continue;
            }
            let Ok(mut cur_bytes) = latest_bytes_by_path
                .get(&target.config_path)
                .cloned()
                .map(Ok)
                .unwrap_or_else(|| fs::read(&target.config_path))
            else {
                continue;
            };
            let stub_ids: Vec<String> = scan_target_entries_from_bytes(paths, target, &cur_bytes)
                .into_iter()
                .filter(|(sid, transport)| {
                    sid != &server_id && is_magpie_hub_stub(transport)
                })
                .map(|(sid, _)| sid)
                .collect();
            for stub_id in stub_ids {
                let cfg_str = target.config_path.display().to_string();
                let already_stashed = existing_stash.mcp.iter().any(|e| {
                    e.server_id == stub_id && e.harness == target.harness && e.config_path == cfg_str
                });
                let Ok(Some((_, payload, next_bytes))) =
                    read_raw_mcp_from_bytes(target, &cur_bytes, &stub_id)
                else {
                    continue;
                };
                if already_stashed && pending_writes.iter().any(|p| p.server_id == stub_id && p.target.config_path == target.config_path) {
                    continue;
                }
                let diff = mcp_entry_preview(&stub_id, '-', &cur_bytes, &next_bytes);
                actions.push(AssetActionPreview {
                    action: "takeover_remove_direct".to_string(),
                    harness: target.harness.clone(),
                    path: cfg_str,
                    summary: format!(
                        "Stash and retire local Magpie hub stub `{stub_id}` from {} config",
                        target.harness
                    ),
                    diff_preview: diff,
                });
                cur_bytes = next_bytes.clone();
                latest_bytes_by_path.insert(target.config_path.clone(), cur_bytes.clone());
                pending_writes.push(PendingWrite {
                    server_id: stub_id,
                    target,
                    payload,
                });
            }
        }
    }

    if req.dry_run {
        return Ok(AssetMutationResult {
            dry_run: true,
            actions,
            message: format!("Dry-run preview for adopting MCP `{server_id}`"),
        });
    }

    let now = Utc::now().timestamp();
    let mut lib = load_mcp_library(paths)?;
    let created_at = lib
        .servers
        .get(&server_id)
        .map(|s| s.created_at)
        .unwrap_or(now);
    lib.servers.insert(
        server_id.clone(),
        ManagedMcpServer {
            id: server_id.clone(),
            scope: AssetScope::Global,
            description: None,
            transport: canonical_transport,
            enabled_peers,
            keep_alive: false,
            idle_timeout_secs: 600,
            call_timeout_secs: 60,
            created_at,
            updated_at: now,
        },
    );
    let mut stash = load_assets_stash(paths)?;
    let mut by_file: BTreeMap<PathBuf, Vec<McpStashEntry>> = BTreeMap::new();
    for pw in pending_writes {
        let cfg_str = pw.target.config_path.display().to_string();
        by_file
            .entry(pw.target.config_path.clone())
            .or_default()
            .push(McpStashEntry {
                server_id: pw.server_id,
                harness: pw.target.harness.clone(),
                config_path: cfg_str,
                payload: pw.payload,
                stashed_at: now,
            });
    }
    // A single rewrite can remove several entries, including competing hub stubs.
    // Persist every pre-image for this file before publishing its final bytes.
    for (path, entries) in by_file {
        let bytes = latest_bytes_by_path.get(&path).ok_or_else(|| {
            FlockError::Internal(format!("missing proposed config for {}", path.display()))
        })?;
        stash.mcp.retain(|old| {
            !entries.iter().any(|new| {
                old.server_id == new.server_id
                    && old.harness == new.harness
                    && old.config_path == new.config_path
            })
        });
        stash.mcp.extend(entries);
        save_assets_stash(paths, &stash)?;
        write_atomic_bytes(&path, bytes, false)?;
    }
    save_mcp_library(paths, &lib)?;

    Ok(AssetMutationResult {
        dry_run: false,
        actions,
        message: format!("Adopted MCP `{server_id}` into Flock gateway"),
    })
}

pub fn rollback_mcp(paths: &AssetPaths, req: RollbackMcpRequest) -> Result<AssetMutationResult> {
    if let Some(ref sid) = req.server_id {
        validate_asset_id(sid)?;
    }
    let mut stash = load_assets_stash(paths)?;
    let mut matching_indices = Vec::new();
    let wanted_path = req
        .source_config_path
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    for (idx, entry) in stash.mcp.iter().enumerate() {
        let match_server = req
            .server_id
            .as_ref()
            .is_none_or(|sid| sid == &entry.server_id);
        let match_harness = req.harness.as_ref().is_none_or(|h| h == &entry.harness);
        let match_path =
            wanted_path.is_none_or(|p| paths_match(Path::new(&entry.config_path), p));
        if match_server && match_harness && match_path {
            matching_indices.push(idx);
        }
    }

    if matching_indices.is_empty() {
        return Ok(AssetMutationResult {
            dry_run: req.dry_run,
            actions: Vec::new(),
            message: "No stashed MCP takeover entries matched rollback filter".to_string(),
        });
    }

    let mut actions = Vec::new();
    let mut working_bytes: HashMap<PathBuf, Vec<u8>> = HashMap::new();
    let mut file_order: Vec<PathBuf> = Vec::new();
    let mut indices_by_file: HashMap<PathBuf, Vec<usize>> = HashMap::new();

    for &idx in &matching_indices {
        let entry = &stash.mcp[idx];
        let cfg_path = PathBuf::from(&entry.config_path);
        let current_bytes = if let Some(prev) = working_bytes.get(&cfg_path) {
            prev.clone()
        } else {
            let initial = if cfg_path.is_file() {
                fs::read(&cfg_path)?
            } else {
                Vec::new()
            };
            file_order.push(cfg_path.clone());
            working_bytes.insert(cfg_path.clone(), initial.clone());
            initial
        };

        let restored_bytes = match &entry.payload {
            StashedMcpPayload::Json { key_path, value } => {
                let key_refs: Vec<&str> = key_path.iter().map(String::as_str).collect();
                build_patched_json_bytes(&current_bytes, &key_refs, value.clone())?
            }
            StashedMcpPayload::JsonArrayItem {
                array_key,
                match_field,
                match_value,
                index,
                value,
            } => restore_json_array_item_bytes(
                &current_bytes,
                array_key,
                match_field,
                match_value,
                *index,
                value.clone(),
            )?,
            StashedMcpPayload::Toml {
                table_path,
                fragment,
            } => {
                let tbl = deserialize_toml_table_fragment(&entry.server_id, fragment)?;
                let table_refs: Vec<&str> = table_path.iter().map(String::as_str).collect();
                restore_toml_table_bytes(&current_bytes, &table_refs, tbl)?
            }
            StashedMcpPayload::YamlBlock { raw_block } => {
                restore_yaml_block_bytes(&current_bytes, raw_block)?
            }
        };

        let existed_before = stashed_entry_exists_in_bytes(&current_bytes, &entry.payload);
        let unchanged = current_bytes == restored_bytes;
        let (diff, summary) = if unchanged {
            (
                String::new(),
                format!(
                    "Original `{}` entry already matches {} config",
                    entry.server_id, entry.harness
                ),
            )
        } else if existed_before {
            (
                mcp_entry_preview(&entry.server_id, '~', &current_bytes, &restored_bytes),
                format!(
                    "Restore original `{}` entry back into {} config (overwrites existing)",
                    entry.server_id, entry.harness
                ),
            )
        } else {
            (
                mcp_entry_preview(&entry.server_id, '+', &current_bytes, &restored_bytes),
                format!(
                    "Restore original `{}` entry back into {} config",
                    entry.server_id, entry.harness
                ),
            )
        };
        actions.push(AssetActionPreview {
            action: "rollback_restore_direct".to_string(),
            harness: entry.harness.clone(),
            path: entry.config_path.clone(),
            summary,
            diff_preview: diff,
        });
        working_bytes.insert(cfg_path.clone(), restored_bytes);
        indices_by_file.entry(cfg_path).or_default().push(idx);
    }

    if req.dry_run {
        let count = actions.len();
        return Ok(AssetMutationResult {
            dry_run: true,
            actions,
            message: format!("Dry-run preview for rolling back {count} MCP entry(s)"),
        });
    }

    let mut lib = load_mcp_library(paths)?;
    // Apply each target file once using the merged bytes; on partial failure,
    // persist only entries whose file writes actually succeeded so failed ones stay retryable.
    let mut succeeded_indices: BTreeSet<usize> = BTreeSet::new();
    let mut rolled_back_pairs: Vec<(String, String)> = Vec::new();
    let mut write_err: Option<FlockError> = None;
    for cfg_path in file_order {
        let Some(final_bytes) = working_bytes.remove(&cfg_path) else {
            continue;
        };
        if let Err(err) = write_atomic_bytes(&cfg_path, &final_bytes, false) {
            write_err = Some(err);
            break;
        }
        if let Some(indices) = indices_by_file.remove(&cfg_path) {
            for idx in indices {
                let entry = &stash.mcp[idx];
                rolled_back_pairs.push((entry.server_id.clone(), entry.harness.clone()));
                succeeded_indices.insert(idx);
            }
        }
    }

    if !succeeded_indices.is_empty() {
        let mut idx = 0usize;
        stash.mcp.retain(|_| {
            let keep = !succeeded_indices.contains(&idx);
            idx += 1;
            keep
        });
        // Preserve retry records until the managed library reflects each restored file.
        let mut lib_changed = false;
        for (server_id, harness) in rolled_back_pairs {
            if let Some(srv) = lib.servers.get_mut(&server_id)
                && srv.enabled_peers.remove(&harness)
            {
                srv.updated_at = Utc::now().timestamp();
                lib_changed = true;
            }
        }
        if lib_changed {
            save_mcp_library(paths, &lib)?;
        }
        save_assets_stash(paths, &stash)?;
    }

    if let Some(err) = write_err {
        return Err(err);
    }

    Ok(AssetMutationResult {
        dry_run: false,
        actions,
        message: "Rolled back MCP takeover entries cleanly".to_string(),
    })
}

#[cfg(test)]
mod audit_mcp {
    use super::*;

    fn setup() -> (tempfile::TempDir, AssetPaths, PathBuf, AdoptMcpRequest) {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let paths = AssetPaths::for_sandbox(
            root.join("home"),
            root.join("flock"),
            root.join("dsh"),
            root.join("gemini"),
            root.join("repo"),
        );
        let config = paths.installer.dsh_home.join("mcp.json");
        fs::create_dir_all(config.parent().unwrap()).unwrap();
        fs::create_dir_all(paths.flock_home()).unwrap();
        fs::write(&config, r#"{"mcpServers":{"demo":{"command":"demo"}}}"#).unwrap();
        let request = AdoptMcpRequest {
            server_id: "demo".into(),
            source_harness: "dsh".into(),
            source_config_path: None,
            enabled_peers: BTreeSet::new(),
            take_over_harnesses: vec![],
            dry_run: false,
        };
        (tmp, paths, config, request)
    }

    #[test]
    fn invalid_stash_prevents_adoption_and_library_write() {
        let (_tmp, paths, config, request) = setup();
        let original = fs::read(&config).unwrap();
        fs::write(paths.assets_stash_path(), "{").unwrap();
        assert!(adopt_mcp(&paths, request).is_err());
        assert!(!paths.mcp_library_path().exists());
        assert_eq!(fs::read(config).unwrap(), original);
    }

    #[test]
    fn shared_config_stashes_all_entries_before_removal() {
        let (_tmp, paths, config, mut request) = setup();
        let magpie = paths.installer.home_dir.join(".config/magpie/library.json");
        fs::create_dir_all(magpie.parent().unwrap()).unwrap();
        fs::copy(&config, &magpie).unwrap();
        fs::write(
            &config,
            r#"{"mcpServers":{
            "demo":{"command":"demo"},
            "other":{"url":"http://localhost:3425/mcp/magpie/hub/other"},
            "keep":{"command":"keep"}}}"#,
        )
        .unwrap();
        request.take_over_harnesses = vec!["dsh".into(), "external:magpie".into()];
        adopt_mcp(&paths, request).unwrap();
        let stash = load_assets_stash(&paths).unwrap();
        assert_eq!(stash.mcp.iter().filter(|e| e.harness == "dsh").count(), 2);
        let raw: JsonValue = serde_json::from_slice(&fs::read(&config).unwrap()).unwrap();
        assert_eq!(raw["mcpServers"].as_object().unwrap().len(), 1);
        rollback_mcp(&paths, RollbackMcpRequest::default()).unwrap();
        let raw: JsonValue = serde_json::from_slice(&fs::read(config).unwrap()).unwrap();
        assert_eq!(raw["mcpServers"].as_object().unwrap().len(), 3);
    }

    #[test]
    fn failed_library_read_keeps_rollback_retryable() {
        let (_tmp, paths, config, request) = setup();
        adopt_mcp(&paths, request).unwrap();
        let before = fs::read(&config).unwrap();
        let lib = fs::read(paths.mcp_library_path()).unwrap();
        fs::write(paths.mcp_library_path(), "{").unwrap();
        assert!(rollback_mcp(&paths, RollbackMcpRequest::default()).is_err());
        assert_eq!(fs::read(&config).unwrap(), before);
        assert_eq!(load_assets_stash(&paths).unwrap().mcp.len(), 1);
        fs::write(paths.mcp_library_path(), lib).unwrap();
        rollback_mcp(&paths, RollbackMcpRequest::default()).unwrap();
        assert!(load_assets_stash(&paths).unwrap().mcp.is_empty());
        assert!(
            load_mcp_library(&paths).unwrap().servers["demo"]
                .enabled_peers
                .is_empty()
        );
        assert!(
            rollback_mcp(&paths, RollbackMcpRequest::default())
                .unwrap()
                .actions
                .is_empty()
        );
    }
}
