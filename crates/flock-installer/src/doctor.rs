use crate::guard::{has_flock_block, strip_flock_block_bytes};
use crate::paths::InstallerPaths;
use crate::registry::{HARNESS_REGISTRY, HarnessDescriptor, HarnessIntegrationKind};
use crate::stash::load_stash;
use flock_core::paths::read_auth_token;
use flock_core::{DoctorCheck, DoctorReport, Result};
use std::fs;
use std::io::{self, Read};
use std::path::Path;
use std::process::Command;
use std::time::{Duration, SystemTime};

/// Runs diagnostic checks across all Flock harnesses, adapters, symlinks, stash state,
/// auth token readiness, and Zero-Interference invariants.
pub fn doctor_with_paths(paths: &InstallerPaths) -> Result<DoctorReport> {
    let mut checks = doctor_global_prefix_checks(paths);
    let mut any_mcp_applied = false;

    // Per-harness checks (Antigravity, DSH Desktop)
    let auth_token = read_auth_token(&paths.flock_home);
    for desc in HARNESS_REGISTRY {
        let (harness_checks, applied) = doctor_descriptor(paths, desc, auth_token.as_deref());
        any_mcp_applied |= applied;
        checks.extend(harness_checks);
    }

    checks.extend(doctor_global_suffix_checks(paths, any_mcp_applied));

    Ok(DoctorReport { checks })
}

fn source_kind(paths: &InstallerPaths) -> String {
    if paths.probe_processes
        && let Some((root, kind)) = crate::paths::environment_source()
        && paths.repo_root.as_ref() == Some(&root)
    {
        return format!("{kind:?}");
    }
    "provided paths".into()
}

// A recorded target is diagnostic evidence, never an alternative truth for drift checks.
pub(crate) fn explain_source(paths: &InstallerPaths, check: &mut DoctorCheck) {
    let kind = source_kind(paths);
    check.message.push_str(&format!(" (source: {kind}"));
    if check.name == "dsh_symlink" {
        let slot = paths.dsh_node_modules_link();
        if let Ok(actual) = fs::canonicalize(&slot) {
            check
                .message
                .push_str(&format!(", actual: {}", actual.display()));
        }
        if let Ok(stash) = load_stash(paths)
            && let Some(record) = stash.dsh_desktop
            && Path::new(&record.symlink_path) == slot
        {
            check
                .message
                .push_str(&format!(", recorded: {}", record.symlink_target));
        }
    }
    check
        .message
        .push_str("). Verify the intended installation source before applying changes.");
}

// Compare both independent expectations. A matching checkout cannot prove ownership.
pub(crate) fn check_dsh_target(paths: &InstallerPaths) -> std::result::Result<String, String> {
    let slot = paths.dsh_node_modules_link();
    let stash = load_stash(paths).map_err(|e| e.to_string())?;
    crate::stash::check_record(&stash, "dsh_desktop", stash.dsh_desktop.as_ref())
        .map_err(|e| e.to_string())?;
    let meta = match fs::symlink_metadata(&slot) {
        Ok(meta) => meta,
        Err(e) if e.kind() == io::ErrorKind::NotFound && stash.dsh_desktop.is_none() => {
            return Ok(format!("DSH symlink not applied at {}", slot.display()));
        }
        Err(e) => return Err(format!("cannot inspect DSH link at {}: {e}", slot.display())),
    };
    if !crate::detect::is_link_or_junction(&meta) {
        return Err(format!("{} exists but is not a symlink", slot.display()));
    }
    let actual = fs::canonicalize(&slot)
        .map_err(|e| format!("broken DSH symlink at {}: {e}", slot.display()))?;
    crate::paths::validate_dsh_source(&slot).map_err(|e| e.to_string())?;
    let expected = paths.dsh_adapter_src().map_err(|e| e.to_string())?;
    if let Some(record) = stash.dsh_desktop
        && (Path::new(&record.symlink_path) != slot
            || Path::new(&record.cordis_patch_path) != paths.dsh_cordis_patch_path()
            || !crate::apply::is_symlink_to(&slot, Path::new(&record.symlink_target)))
    {
        return Err(format!(
            "DSH target {} conflicts with the recorded installation at {} -> {}",
            actual.display(), record.symlink_path, record.symlink_target
        ));
    }
    if !crate::apply::is_symlink_to(&slot, &expected) {
        return Err(format!(
            "DSH target {} differs from selected source {}. Verify FLOCK_REPO_ROOT before applying changes.",
            actual.display(), expected.display()
        ));
    }
    Ok(format!("DSH symlink valid at {} (lib/host.js built=true)", slot.display()))
}

pub(crate) fn doctor_global_prefix_checks(paths: &InstallerPaths) -> Vec<DoctorCheck> {
    let mut checks = Vec::new();
    let flock_home_ok = paths.flock_home.exists()
        || paths.flock_home.parent().is_some_and(|p| p.exists());
    checks.push(DoctorCheck {
        name: "flock_home".to_string(),
        ok: flock_home_ok,
        message: format!("FLOCK_HOME resolved to {}", paths.flock_home.display()),
        target: None,
    });

    match (paths.antigravity_adapter_src(), paths.dsh_adapter_src()) {
        (Ok(agy_src), Ok(dsh_src)) => {
            let agy_ok = agy_src.join("plugin.json").is_file()
                && fs::read(agy_src.join("plugin.json")).is_ok();
            let dsh_ok = crate::paths::validate_dsh_source(&dsh_src).is_ok();
            let dsh_built = dsh_src.join("lib/host.js").is_file()
                && fs::read(dsh_src.join("lib/host.js")).is_ok();
            checks.push(DoctorCheck {
                name: "source_adapters".to_string(),
                ok: agy_ok && dsh_ok,
                message: format!(
                    "source={}, antigravity_src={} (ok={}), dsh_src={} (ok={}, built={})",
                    source_kind(paths),
                    agy_src.display(),
                    agy_ok,
                    dsh_src.display(),
                    dsh_ok,
                    dsh_built
                ),
                target: None,
            });
        }
        (Err(e), _) | (_, Err(e)) => {
            let dsh_in_use = paths.dsh_profile_dir().exists()
                || paths.dsh_node_modules_link().exists()
                || load_stash(paths)
                    .ok()
                    .is_some_and(|s| s.dsh_desktop.is_some());
            if dsh_in_use {
                checks.push(DoctorCheck {
                    name: "source_adapters".to_string(),
                    ok: false,
                    message: e.to_string(),
                    target: None,
                });
            } else {
                checks.push(DoctorCheck {
                    name: "source_adapters".to_string(),
                    ok: true,
                    message: "standalone CLI mode (embedded antigravity adapter; DSH Desktop not installed)"
                        .to_string(),
                    target: None,
                });
            }
        }
    }
    checks
}

pub(crate) fn doctor_global_suffix_checks(
    paths: &InstallerPaths,
    any_mcp_applied: bool,
) -> Vec<DoctorCheck> {
    let mut checks = Vec::new();
    match load_stash(paths) {
        Ok(stash) => {
            let adapter_keys: Vec<&str> = stash.adapters.keys().map(String::as_str).collect();
            let adapters_summary = if adapter_keys.is_empty() {
                "none".to_string()
            } else {
                adapter_keys.join(",")
            };
            checks.push(DoctorCheck {
                name: "stash_state".to_string(),
                ok: true,
                message: format!(
                    "stash.json v{} valid (antigravity={}, dsh_desktop={}, adapters=[{}])",
                    stash.version,
                    stash.antigravity.is_some(),
                    stash.dsh_desktop.is_some(),
                    adapters_summary
                ),
                target: None,
            });
        }
        Err(e) => checks.push(DoctorCheck {
            name: "stash_state".to_string(),
            ok: false,
            message: e.to_string(),
            target: None,
        }),
    }

    let token_path = paths.flock_home.join("auth.token");
    match read_auth_token(&paths.flock_home) {
        Some(tok) => checks.push(DoctorCheck {
            name: "auth_token".to_string(),
            ok: true,
            message: format!(
                "auth.token ready at {} ({} chars)",
                token_path.display(),
                tok.len()
            ),
            target: None,
        }),
        None if any_mcp_applied => checks.push(DoctorCheck {
            name: "auth_token".to_string(),
            ok: false,
            message: format!(
                "auth.token missing at {} while an MCP harness is applied; run `flock apply` or `flock daemon`",
                token_path.display()
            ),
            target: None,
        }),
        None => checks.push(DoctorCheck {
            name: "auth_token".to_string(),
            ok: true,
            message: format!(
                "auth.token not yet generated at {} (created on `flock daemon` or `flock apply`)",
                token_path.display()
            ),
            target: None,
        }),
    }

    let sqlite = std::env::var_os("FLOCK_SQLITE3")
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| "sqlite3".into());
    checks.extend(session_memory_checks(
        &paths.flock_home,
        SystemTime::now(),
        |db, sql| sqlite_query(Path::new(&sqlite), db, sql),
    ));
    checks
}

const SESSION_SCHEMA: i64 = 7;
const MAX_WAL_BYTES: u64 = 64 * 1024 * 1024;
const MAX_MEMORY_BYTES: u64 = 25_000;
const MAX_MEMORY_LINES: usize = 200;
const MAX_SYNC_AGE: Duration = Duration::from_secs(24 * 60 * 60);

fn memory_check(name: &str, ok: bool, message: impl Into<String>) -> DoctorCheck {
    DoctorCheck {
        name: name.into(),
        ok,
        message: message.into(),
        target: None,
    }
}

// SQLite may create or update both sidecars even with -readonly. Use one
// private snapshot for both SQL probes when an index has live WAL state.
struct ProbeDir(std::path::PathBuf);

impl Drop for ProbeDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn sqlite_input(db: &Path) -> io::Result<(std::path::PathBuf, Option<ProbeDir>)> {
    let mut header = [0; 20];
    if fs::File::open(db)?.read_exact(&mut header).is_err()
        || &header[..16] != b"SQLite format 3\0"
        || header[18..] != [2, 2]
    {
        return Ok((db.to_owned(), None));
    }

    let wal = db.with_extension("db-wal");
    let shm = db.with_extension("db-shm");
    // Immutable SQLite ignores committed WAL frames. Use it only on a
    // checkpointed file with neither sidecar present.
    if !wal.try_exists()?
        && !shm.try_exists()?
        && let Some(path) = db.to_str()
    {
        #[cfg(windows)]
        let path = path.replace('\\', "/");
        let path = path
            .replace('%', "%25")
            .replace('?', "%3F")
            .replace('#', "%23");
        return Ok((format!("file:{path}?immutable=1").into(), None));
    }

    let stamp = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("flock-doctor-{}-{stamp}", std::process::id()));
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        fs::DirBuilder::new().mode(0o700).create(&dir)?;
    }
    #[cfg(not(unix))]
    fs::create_dir(&dir)?;
    let scratch = ProbeDir(dir);
    let copy = scratch.0.join("index.db");
    // SQLite rebuilds the transient shared-memory index from the WAL.
    let revision = || -> io::Result<_> {
        let wal_info = match fs::metadata(&wal) {
            Ok(meta) => Some((meta.len(), meta.modified()?)),
            Err(e) if e.kind() == io::ErrorKind::NotFound => None,
            Err(e) => return Err(e),
        };
        Ok((fs::metadata(db)?.modified()?, wal_info))
    };
    let before = revision()?;
    fs::copy(db, &copy)?;
    if before.1.is_some() {
        fs::copy(&wal, copy.with_extension("db-wal"))?;
    }
    if revision()? != before {
        return Err(io::Error::other(
            "index changed during snapshot; retry doctor",
        ));
    }
    Ok((copy, Some(scratch)))
}

fn sqlite_command(sqlite: &Path, db: &Path, sql: &str) -> Command {
    let mut command = flock_core::subprocess::background_command(sqlite);
    command
        .args(["-readonly", "-batch", "-noheader"])
        .arg(db)
        .arg(sql);
    command
}

fn sqlite_query(sqlite: &Path, db: &Path, sql: &str) -> io::Result<String> {
    let output = sqlite_command(sqlite, db, sql).output()?;
    if !output.status.success() {
        return Err(io::Error::other(format!(
            "sqlite3 exited with {}",
            output.status
        )));
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

fn session_memory_checks(
    home: &Path,
    now: SystemTime,
    sql: impl Fn(&Path, &str) -> io::Result<String>,
) -> [DoctorCheck; 6] {
    let dir = home.join("sessiongraph");
    let primary = home.join("sessiongraph.db");
    let (db, wal) =
        if primary.exists() || home.join("sessiongraph.db-wal").exists() || !dir.exists() {
            (primary, home.join("sessiongraph.db-wal"))
        } else {
            (dir.join("index.db"), dir.join("index.db-wal"))
        };
    let db_info = fs::metadata(&db).and_then(|meta| {
        if !meta.is_file() {
            return Err(io::Error::other("not a regular file"));
        }
        let _bytes_read = fs::File::open(&db)?.read(&mut [0])?;
        Ok(meta)
    });
    let readable = db_info.is_ok();
    let db_check = match &db_info {
        Ok(meta) => memory_check(
            "sessiongraph_db",
            true,
            format!("{} readable ({} bytes)", db.display(), meta.len()),
        ),
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            // Session Memory is optional on a fresh installation.
            memory_check(
                "sessiongraph_db",
                !dir.exists(),
                format!("{} missing; run flock sessiongraph index", db.display()),
            )
        }
        Err(e) => memory_check(
            "sessiongraph_db",
            false,
            format!(
                "{} unreadable ({e}); check permissions and run flock sessiongraph index",
                db.display()
            ),
        ),
    };

    let wal_name = wal.file_name().unwrap().to_string_lossy();
    let wal_check = match fs::metadata(&wal) {
        Ok(meta) if meta.is_file() && meta.len() > MAX_WAL_BYTES => memory_check(
            "sessiongraph_wal",
            false,
            format!(
                "{wal_name} is {} bytes (> 64 MiB); run flock sessiongraph maintenance vacuum",
                meta.len()
            ),
        ),
        Ok(meta) if meta.is_file() => memory_check(
            "sessiongraph_wal",
            true,
            format!("{wal_name} is {} bytes", meta.len()),
        ),
        Ok(_) => memory_check(
            "sessiongraph_wal",
            false,
            format!("{wal_name} is not a regular file"),
        ),
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            memory_check("sessiongraph_wal", true, format!("No {wal_name} present"))
        }
        Err(e) => memory_check(
            "sessiongraph_wal",
            false,
            format!("Cannot inspect {wal_name}: {e}"),
        ),
    };
    let sync = sync_freshness(&dir, now);
    let memory = memory_index_check(&home.join("memory").join("MEMORY.md"));
    let (integrity, version) = session_sql_checks(&db, readable, sql);
    [db_check, integrity, wal_check, version, memory, sync]
}

fn session_sql_checks(
    db: &Path,
    readable: bool,
    sql: impl Fn(&Path, &str) -> io::Result<String>,
) -> (DoctorCheck, DoctorCheck) {
    let quick = "sessiongraph_quick_check";
    let schema = "sessiongraph_schema";
    let skipped = |ok, reason: &str| {
        (
            memory_check(quick, ok, reason),
            memory_check(schema, ok, reason),
        )
    };
    if !readable {
        let name = db.file_name().unwrap().to_string_lossy();
        return skipped(true, &format!("Skipped: {name} unavailable"));
    }
    let (input, _scratch) = match sqlite_input(db) {
        Ok(input) => input,
        Err(e) => return skipped(false, &format!("Cannot prepare read-only SQL checks: {e}")),
    };
    let db = input.as_path();
    let probe = sql(db, "PRAGMA quick_check;");
    if probe
        .as_ref()
        .is_err_and(|e| e.kind() == io::ErrorKind::NotFound)
    {
        return skipped(
            false,
            "Warning: sqlite3 unavailable; SQL check skipped. Install sqlite3 or set FLOCK_SQLITE3",
        );
    }
    let integrity = match probe {
        Ok(result) if result.eq_ignore_ascii_case("ok") => {
            memory_check(quick, true, "PRAGMA quick_check: ok")
        }
        Ok(_) => memory_check(
            quick,
            false,
            "PRAGMA quick_check did not return ok; run flock sessiongraph index --force",
        ),
        Err(e) => memory_check(quick, false, format!("PRAGMA quick_check failed: {e}")),
    };
    let version = match sql(db, "SELECT value FROM meta WHERE key = 'schema_version';")
        .and_then(|v| v.parse::<i64>().map_err(io::Error::other))
    {
        Ok(v) if v < SESSION_SCHEMA => memory_check(
            schema,
            false,
            format!("Schema {v} < {SESSION_SCHEMA}; rebuild with flock sessiongraph index --force"),
        ),
        Ok(v) if v > SESSION_SCHEMA => memory_check(
            schema,
            false,
            format!("SESSIONGRAPH_UNSUPPORTED_NEWER: Schema {v} is newer than this client ({SESSION_SCHEMA}); update Flock"),
        ),
        Ok(v) => memory_check(schema, true, format!("Schema {v}")),
        Err(e) => memory_check(
            schema,
            false,
            format!("Cannot read schema_version ({e}); check flock sessiongraph status"),
        ),
    };
    (integrity, version)
}

fn memory_index_check(path: &Path) -> DoctorCheck {
    let name = "memory_index";
    let read = || -> io::Result<_> {
        let meta = fs::metadata(path)?;
        if !meta.is_file() {
            return Err(io::Error::other("not a regular file"));
        }
        let mut contents = Vec::new();
        fs::File::open(path)?
            .take(MAX_MEMORY_BYTES + 1)
            .read_to_end(&mut contents)?;
        let bytes = meta.len().max(contents.len() as u64);
        let lines = contents.split_inclusive(|&b| b == b'\n').count();
        Ok((bytes, lines))
    };
    match read() {
        Ok((bytes, lines)) => {
            let size = if bytes > MAX_MEMORY_BYTES {
                format!("MEMORY.md: {bytes} bytes (> {MAX_MEMORY_BYTES} bytes)")
            } else {
                format!("MEMORY.md: {lines} lines, {bytes} bytes")
            };
            if bytes > MAX_MEMORY_BYTES || lines > MAX_MEMORY_LINES {
                memory_check(
                    name,
                    false,
                    format!("{size}; run flock sessiongraph vault consolidate"),
                )
            } else {
                memory_check(name, true, size)
            }
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            memory_check(name, true, "MEMORY.md missing; no vault index yet")
        }
        Err(e) => memory_check(name, false, format!("MEMORY.md unreadable: {e}")),
    }
}

fn sync_freshness(dir: &Path, now: SystemTime) -> DoctorCheck {
    let name = "sessiongraph_sync";
    // Sync progress may only exist in the daemon. In that case the latest
    // database write (including uncheckpointed WAL writes) is the best estimate.
    let modified = |file: &str| {
        let meta = fs::metadata(dir.join(file)).ok()?;
        meta.is_file().then(|| meta.modified().ok()).flatten()
    };
    let status = [
        "sync-status.json",
        "sync_status.json",
        "sync-state.json",
        "sync_state.json",
        "sync.json",
    ]
    .into_iter()
    .find_map(|file| {
        let mtime = modified(file)?;
        let timestamp = fs::File::open(dir.join(file))
            .ok()
            .and_then(|reader| {
                serde_json::from_reader::<_, serde_json::Value>(reader.take(64 * 1024)).ok()
            })
            .and_then(|v| {
                [
                    "last_success_at",
                    "lastSuccessAt",
                    "last_sync_at",
                    "last_sync_ms",
                    "lastSyncMs",
                    "lastSyncAt",
                    "updated_at",
                    "updatedAt",
                ]
                .iter()
                .find_map(|key| {
                    let field = &v[key];
                    if let Some(iso) = field.as_str() {
                        return chrono::DateTime::parse_from_rfc3339(iso)
                            .ok()
                            .map(SystemTime::from);
                    }
                    let n = field.as_u64()?;
                    let elapsed =
                        if matches!(*key, "last_sync_ms" | "lastSyncMs") || n >= 100_000_000_000 {
                            Duration::from_millis(n)
                        } else {
                            Duration::from_secs(n)
                        };
                    SystemTime::UNIX_EPOCH.checked_add(elapsed)
                })
            });
        Some((file, timestamp.unwrap_or(mtime)))
    });
    let latest = status.or_else(|| {
        [
            "sessiongraph.db",
            "sessiongraph.db-wal",
            "index.db",
            "index.db-wal",
        ]
        .into_iter()
        .filter_map(|file| {
            if file.starts_with("sessiongraph.") {
                let meta = fs::metadata(dir.parent()?.join(file)).ok()?;
                let time = meta.modified().ok()?;
                return meta.is_file().then_some((file, time));
            }
            Some((file, modified(file)?))
        })
        .max_by_key(|(_, time)| *time)
    });
    let Some((source, time)) = latest else {
        return memory_check(
            name,
            true,
            "Last sync unknown; run flock sessiongraph index",
        );
    };
    let age = now.duration_since(time).unwrap_or_default();
    let hours = age.as_secs() / 3600;
    if age > MAX_SYNC_AGE {
        memory_check(
            name,
            false,
            format!("Last sync ({source}) {hours}h ago (> 24h); run flock sessiongraph index"),
        )
    } else {
        memory_check(name, true, format!("Last sync ({source}) {hours}h ago"))
    }
}

pub(crate) fn doctor_descriptor(
    paths: &InstallerPaths,
    desc: &HarnessDescriptor,
    auth_token: Option<&str>,
) -> (Vec<DoctorCheck>, bool) {
    match desc.integration {
        HarnessIntegrationKind::AntigravityPlugin => {
            let agy_dest = paths.antigravity_plugin_dest();
            let plugin_json_path = agy_dest.join("plugin.json");
            let mcp_json_path = agy_dest.join("mcp_config.json");
            if plugin_json_path.is_file() {
                let plugin_valid = fs::read_to_string(&plugin_json_path)
                    .ok()
                    .and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok())
                    .is_some_and(|v| v.get("name").and_then(|n| n.as_str()) == Some("flock"));
                let mcp_json = fs::read_to_string(&mcp_json_path)
                    .ok()
                    .and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok());
                let is_stdio = mcp_json
                    .as_ref()
                    .and_then(|v| v.pointer("/mcpServers/flock/command"))
                    .and_then(|u| u.as_str())
                    .is_some_and(|s| !s.trim().is_empty());
                let bridge_ok = is_stdio
                    && agy_dest
                        .join("scripts")
                        .join("flock-mcp-bridge.mjs")
                        .is_file();
                let mcp_url = mcp_json
                    .as_ref()
                    .and_then(|v| v.pointer("/mcpServers/flock/url"))
                    .and_then(|u| u.as_str())
                    .map(str::to_string);
                let mcp_has_transport = bridge_ok || mcp_url.is_some();
                let mcp_token_ok = if bridge_ok {
                    true
                } else {
                    match (auth_token, &mcp_url) {
                        (Some(tok), Some(url)) => url.contains(&format!("token={tok}")),
                        _ => mcp_url.is_some(),
                    }
                };
                let mcp_valid = mcp_has_transport && mcp_token_ok;
                let sidecar_res = crate::apply::validate_sidecar_manifests_on_disk(&agy_dest);
                let (sidecars_ok, sidecar_detail) = match sidecar_res {
                    Ok(0) => (true, String::new()),
                    Ok(n) => (true, format!(", sidecars_ok=true ({n})")),
                    Err(e) => (false, format!(", sidecars_ok=false ({e})")),
                };
                (
                    vec![DoctorCheck {
                        name: "antigravity_plugin".to_string(),
                        ok: plugin_valid && mcp_valid && sidecars_ok,
                        message: format!(
                            "installed at {} (plugin.json={}, mcp_config.json={}, token_wired={}{sidecar_detail})",
                            agy_dest.display(),
                            plugin_valid,
                            mcp_has_transport,
                            mcp_token_ok
                        ),
                        target: Some("antigravity".to_string()),
                    }],
                    true,
                )
            } else {
                (
                    vec![DoctorCheck {
                        name: "antigravity_plugin".to_string(),
                        ok: true,
                        message: format!(
                            "Antigravity plugin not currently applied at {}",
                            agy_dest.display()
                        ),
                        target: Some("antigravity".to_string()),
                    }],
                    false,
                )
            }
        }
        HarnessIntegrationKind::DshDesktopCordis => {
            let mut checks = Vec::new();
            let result = check_dsh_target(paths);
            checks.push(DoctorCheck {
                name: "dsh_symlink".to_string(),
                ok: result.is_ok(),
                message: result.unwrap_or_else(|message| message),
                target: Some("dsh_desktop".to_string()),
            });

            let cordis_path = paths.dsh_cordis_patch_path();
            if cordis_path.is_file() {
                match fs::read(&cordis_path) {
                    Ok(bytes) => match strip_flock_block_bytes(&bytes) {
                        Ok(_) => {
                            let applied = has_flock_block(&bytes);
                            checks.push(DoctorCheck {
                                name: "dsh_cordis_patch".to_string(),
                                ok: true,
                                message: format!(
                                    "{} fence integrity valid (flock_applied={})",
                                    cordis_path.display(),
                                    applied
                                ),
                                target: Some("dsh_desktop".to_string()),
                            });
                        }
                        Err(e) => {
                            checks.push(DoctorCheck {
                                name: "dsh_cordis_patch".to_string(),
                                ok: false,
                                message: format!(
                                    "{} has malformed flock fence: {e}",
                                    cordis_path.display()
                                ),
                                target: Some("dsh_desktop".to_string()),
                            });
                        }
                    },
                    Err(e) => {
                        checks.push(DoctorCheck {
                            name: "dsh_cordis_patch".to_string(),
                            ok: false,
                            message: format!("failed to read {}: {e}", cordis_path.display()),
                            target: Some("dsh_desktop".to_string()),
                        });
                    }
                }
            } else {
                checks.push(DoctorCheck {
                    name: "dsh_cordis_patch".to_string(),
                    ok: true,
                    message: format!("cordis.patch.yml not present at {}", cordis_path.display()),
                    target: Some("dsh_desktop".to_string()),
                });
            }
            (checks, false)
        }
        HarnessIntegrationKind::ExternalAdapter => (Vec::new(), false),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn memory_fixture() -> tempfile::TempDir {
        let home = tempfile::tempdir().unwrap();
        fs::create_dir(home.path().join("sessiongraph")).unwrap();
        fs::File::create(home.path().join("sessiongraph/index.db")).unwrap();
        fs::create_dir(home.path().join("memory")).unwrap();
        fs::write(home.path().join("memory/MEMORY.md"), "note\n").unwrap();
        home
    }

    fn healthy_sql(db: &Path, sql: &str) -> io::Result<String> {
        assert!(db.ends_with("sessiongraph/index.db"));
        match sql {
            "PRAGMA quick_check;" => Ok("ok".into()),
            "SELECT value FROM meta WHERE key = 'schema_version';" => Ok("7".into()),
            _ => panic!("unexpected SQL"),
        }
    }

    #[test]
    fn session_memory_sqlite_command_is_readonly_and_keeps_paths_intact() {
        let dir = tempfile::tempdir().unwrap();
        let tool = dir.path().join("sqlite tools").join("sqlite3");
        let db = dir.path().join("my files").join("index.db");
        let sql = "PRAGMA quick_check;";
        let cmd = sqlite_command(&tool, &db, sql);
        assert_eq!(cmd.get_program(), tool.as_os_str());
        assert_eq!(
            cmd.get_args().collect::<Vec<_>>(),
            [
                "-readonly",
                "-batch",
                "-noheader",
                db.to_str().unwrap(),
                sql
            ]
        );
    }

    #[test]
    fn session_memory_healthy_at_inclusive_limits() {
        let home = memory_fixture();
        fs::File::create(home.path().join("sessiongraph/index.db-wal"))
            .unwrap()
            .set_len(MAX_WAL_BYTES)
            .unwrap();
        let memory = home.path().join("memory/MEMORY.md");
        fs::write(
            &memory,
            format!("{}{}", "x\n".repeat(199), "x".repeat(25_000 - 398)),
        )
        .unwrap();
        let status = home.path().join("sessiongraph/sync-status.json");
        fs::write(&status, r#"{"last_sync_at":1700000000000}"#).unwrap();
        let now = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000) + MAX_SYNC_AGE;
        let checks = session_memory_checks(home.path(), now, healthy_sql);
        assert!(checks.iter().all(|check| check.ok), "{checks:?}");
        assert!(checks[4].message.contains("200 lines"));
        assert!(checks[5].message.contains("24h"));
        assert_eq!(
            fs::read_dir(home.path().join("sessiongraph"))
                .unwrap()
                .count(),
            3
        );
    }

    #[test]
    fn session_memory_missing_and_unreadable_db_skip_sql_without_creating_files() {
        let home = tempfile::tempdir().unwrap();
        let check = || {
            session_memory_checks(home.path(), SystemTime::now(), |_, _| {
                panic!("unexpected SQL")
            })
        };
        let fresh = check();
        assert!(fresh.iter().all(|c| c.ok));
        assert!(fresh[0].message.contains("missing"));
        assert!(fresh[0].message.contains("flock sessiongraph index"));
        assert!(fresh[1].message.contains("Skipped"));
        assert!(fresh[3].message.contains("Skipped"));
        assert!(fresh[4].message.contains("missing"));
        assert!(fresh[5].message.contains("unknown"));
        assert_eq!(fs::read_dir(home.path()).unwrap().count(), 0);
        fs::create_dir(home.path().join("sessiongraph")).unwrap();
        assert!(!check()[0].ok);
        fs::create_dir(home.path().join("sessiongraph/index.db")).unwrap();
        let bad = check();
        assert!(!bad[0].ok);
        assert!(bad[0].message.contains("unreadable"));
        assert!(bad[0].message.contains("flock sessiongraph index"));
    }

    #[test]
    fn session_memory_sql_warnings_and_schema_direction() {
        let home = memory_fixture();
        for (version, hint) in [("6", "rebuild"), ("8", "newer"), ("", "Cannot read")] {
            let checks = session_memory_checks(home.path(), SystemTime::now(), |_, sql| {
                Ok(if sql.starts_with("PRAGMA") {
                    "not ok"
                } else {
                    version
                }
                .to_owned())
            });
            assert!(!checks[1].ok && checks[1].message.contains("quick_check"));
            assert!(!checks[3].ok && checks[3].message.contains(hint));
        }
        let checks = session_memory_checks(home.path(), SystemTime::now(), |_, _| {
            Err(io::Error::other("locked"))
        });
        assert!(!checks[1].ok && checks[1].message.contains("locked"));
        assert!(!checks[3].ok && checks[3].message.contains("locked"));
    }

    #[test]
    fn session_memory_missing_sqlite_still_checks_files_and_sync_status() {
        let home = memory_fixture();
        let sqlite = home.path().join("missing-sqlite3");
        fs::File::create(home.path().join("sessiongraph/index.db-wal"))
            .unwrap()
            .set_len(MAX_WAL_BYTES + 1)
            .unwrap();
        fs::write(home.path().join("memory/MEMORY.md"), "a".repeat(25_000 + 1)).unwrap();
        fs::write(
            home.path().join("sessiongraph/sync_status.json"),
            r#"{"last_success_at":1700000000}"#,
        )
        .unwrap();
        let now = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_001) + MAX_SYNC_AGE;
        let checks = session_memory_checks(home.path(), now, |db, sql| sqlite_query(&sqlite, db, sql));
        assert!(checks[0].ok && checks[0].message.contains("bytes"));
        for i in [1, 3] {
            assert!(!checks[i].ok && checks[i].message.contains("SQL check skipped"));
            assert!(checks[i].message.contains("FLOCK_SQLITE3"));
        }
        assert!(!checks[2].ok && checks[2].message.contains("maintenance vacuum"));
        assert!(!checks[4].ok && checks[4].message.contains("vault consolidate"));
        assert!(!checks[5].ok && checks[5].message.contains("> 24h"));
    }

    #[test]
    fn session_memory_line_limit_and_sync_mtime_fallback() {
        let home = memory_fixture();
        fs::write(home.path().join("memory/MEMORY.md"), "a\r\n".repeat(201)).unwrap();
        let db = home.path().join("sessiongraph/index.db");
        let old = SystemTime::now() - MAX_SYNC_AGE - Duration::from_secs(60);
        fs::File::options()
            .write(true)
            .open(&db)
            .unwrap()
            .set_modified(old)
            .unwrap();
        let checks = session_memory_checks(home.path(), SystemTime::now(), healthy_sql);
        assert!(!checks[4].ok && checks[4].message.contains("201 lines"));
        assert!(!checks[5].ok && checks[5].message.contains("index.db"));
        fs::File::create(home.path().join("sessiongraph/index.db-wal")).unwrap();
        let fresh = session_memory_checks(home.path(), SystemTime::now(), healthy_sql);
        assert!(fresh[5].ok && fresh[5].message.contains("index.db-wal"));
        fs::write(home.path().join("sessiongraph/sync-status.json"), "{}").unwrap();
        let fallback = session_memory_checks(home.path(), SystemTime::now(), healthy_sql);
        assert!(fallback[5].ok && fallback[5].message.contains("sync-status.json"));
        fs::write(
            home.path().join("sessiongraph/sync-status.json"),
            r#"{"lastSuccessAt":"2000-01-01T00:00:00Z"}"#,
        )
        .unwrap();
        assert!(!session_memory_checks(home.path(), SystemTime::now(), healthy_sql)[5].ok);
    }

    #[test]
    fn standalone_doctor_source_adapters_ok_without_dsh_and_fails_with_dsh() {
        let dir = tempfile::tempdir().unwrap();
        let mut paths = InstallerPaths {
            home_dir: dir.path().join("home"),
            flock_home: dir.path().join("flock"),
            gemini_home: dir.path().join("gemini"),
            dsh_home: dir.path().join("dsh"),
            repo_root: None,
            dsh_app: None,
            antigravity_app: None,
            path_env: None,
            extra_bin_dirs: Vec::<PathBuf>::new(),
            probe_processes: false,
        };
        fs::create_dir_all(&paths.flock_home).unwrap();

        let checks_no_dsh = doctor_global_prefix_checks(&paths);
        let src_ok = checks_no_dsh
            .iter()
            .find(|c| c.name == "source_adapters")
            .unwrap();
        assert!(src_ok.ok, "expected ok in standalone mode: {src_ok:?}");
        assert!(src_ok.message.contains("standalone CLI mode"));

        paths.dsh_home = dir.path().join("dsh-installed");
        fs::create_dir_all(paths.dsh_profile_dir()).unwrap();
        let checks_with_dsh = doctor_global_prefix_checks(&paths);
        let src_fail = checks_with_dsh
            .iter()
            .find(|c| c.name == "source_adapters")
            .unwrap();
        assert!(!src_fail.ok, "expected fail when DSH exists without source: {src_fail:?}");
    }
}
