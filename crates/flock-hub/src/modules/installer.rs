use crate::federation_iroh::{fetch_expected_sha256, valid_release_component};
use flock_core::{
    FlockError, ModuleEntryConfig, ModuleId, ModuleInstallSource, Result, extra_cli_bin_dirs,
    user_home_dir,
};
use sha2::{Digest, Sha256};
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::Command;

const GITHUB_REPO: &str = "CC19990113/flock";
const VERSION_PROBE_TIMEOUT: Duration = Duration::from_secs(3);

/// Resolved module binary path and where it was discovered from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscoveredBinary {
    pub path: PathBuf,
    pub source: ModuleInstallSource,
}

/// Flock-managed npm prefix: `$FLOCK_HOME/modules/npm`.
pub fn npm_prefix_dir(flock_home: &Path) -> PathBuf {
    flock_home.join("modules").join("npm")
}

/// Expected binary shim path inside the Flock-managed npm prefix.
pub fn npm_bin_path(flock_home: &Path, bin_name: &str) -> PathBuf {
    let bin_dir = npm_prefix_dir(flock_home).join("node_modules").join(".bin");
    if cfg!(windows) {
        let cmd = bin_dir.join(format!("{bin_name}.cmd"));
        if cmd.is_file() {
            return cmd;
        }
        let exe = bin_dir.join(format!("{bin_name}.exe"));
        if exe.is_file() {
            return exe;
        }
        return cmd;
    }
    bin_dir.join(bin_name)
}

// All optional packages share one npm dependency tree and package-lock per hub.
// Keep install, postinstall verification and uninstall mutually exclusive.
static NPM_WRITE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn npm_native_path(home: &Path, pkg: &str, name: &str) -> PathBuf {
    npm_prefix_dir(home)
        .join("node_modules")
        .join(pkg)
        .join("vendor")
        .join(format!("{name}{}", std::env::consts::EXE_SUFFIX))
}

/// Flock-managed GitHub Release binary path: `$FLOCK_HOME/bin/<bin>[.exe]`.
pub fn release_bin_path(flock_home: &Path, id: ModuleId) -> PathBuf {
    flock_home.join("bin").join(id.binary_filename())
}

/// Platform-specific release asset name published to GitHub Releases.
pub fn module_release_asset_name(id: ModuleId) -> Option<&'static str> {
    asset_for_platform(id, std::env::consts::OS, std::env::consts::ARCH)
}

fn asset_for_platform(id: ModuleId, os: &str, arch: &str) -> Option<&'static str> {
    let triple = match (os, arch) {
        ("macos", "aarch64") => "aarch64-apple-darwin",
        ("macos", "x86_64") => "x86_64-apple-darwin",
        ("windows", "x86_64") => "x86_64-pc-windows-msvc.exe",
        ("linux", "x86_64") => "x86_64-unknown-linux-gnu",
        ("linux", "aarch64") => "aarch64-unknown-linux-gnu",
        _ => return None,
    };
    Some(match (id, triple) {
        (ModuleId::Worktree, "aarch64-apple-darwin") => "flock-worktree-aarch64-apple-darwin",
        (ModuleId::Worktree, "x86_64-apple-darwin") => "flock-worktree-x86_64-apple-darwin",
        (ModuleId::Worktree, "x86_64-pc-windows-msvc.exe") => {
            "flock-worktree-x86_64-pc-windows-msvc.exe"
        }
        (ModuleId::Worktree, "x86_64-unknown-linux-gnu") => {
            "flock-worktree-x86_64-unknown-linux-gnu"
        }
        (ModuleId::Worktree, "aarch64-unknown-linux-gnu") => {
            "flock-worktree-aarch64-unknown-linux-gnu"
        }
        (ModuleId::Memory, "aarch64-apple-darwin") => "flock-memory-aarch64-apple-darwin",
        (ModuleId::Memory, "x86_64-apple-darwin") => "flock-memory-x86_64-apple-darwin",
        (ModuleId::Memory, "x86_64-pc-windows-msvc.exe") => {
            "flock-memory-x86_64-pc-windows-msvc.exe"
        }
        (ModuleId::Memory, "x86_64-unknown-linux-gnu") => "flock-memory-x86_64-unknown-linux-gnu",
        (ModuleId::Memory, "aarch64-unknown-linux-gnu") => "flock-memory-aarch64-unknown-linux-gnu",
        (ModuleId::Iroh, "aarch64-apple-darwin") => "flock-iroh-gateway-aarch64-apple-darwin",
        (ModuleId::Iroh, "x86_64-apple-darwin") => "flock-iroh-gateway-x86_64-apple-darwin",
        (ModuleId::Iroh, "x86_64-pc-windows-msvc.exe") => {
            "flock-iroh-gateway-x86_64-pc-windows-msvc.exe"
        }
        (ModuleId::Iroh, "x86_64-unknown-linux-gnu") => {
            "flock-iroh-gateway-x86_64-unknown-linux-gnu"
        }
        (ModuleId::Iroh, "aarch64-unknown-linux-gnu") => {
            "flock-iroh-gateway-aarch64-unknown-linux-gnu"
        }
        _ => return None,
    })
}

pub(super) fn binary_override(id: ModuleId) -> Option<String> {
    [
        Some(id.env_override_var()),
        (id == ModuleId::Iroh).then_some("FLOCK_IROH_GATEWAY_BIN"),
    ]
    .into_iter()
    .flatten()
    .filter_map(|key| std::env::var(key).ok())
    .find(|path| !path.trim().is_empty())
}

/// Discovers a module binary using the required priority order:
/// (a) explicit `binary_path` in `modules.toml` / env override (`FLOCK_MODULE_<ID>_BIN`)
/// A saved release takes precedence over the following default search order.
/// (b) native vendor executable from the Flock-managed npm package
/// (c) global npm / `PATH` binary
/// (d) `$FLOCK_HOME/bin/<bin>[.exe]` (GitHub Release managed binary)
pub fn discover_binary(
    id: ModuleId,
    flock_home: &Path,
    cfg: &ModuleEntryConfig,
) -> Option<DiscoveredBinary> {
    let env_override = binary_override(id);
    let path_env = std::env::var_os("PATH");
    let mut extra_dirs = extra_cli_bin_dirs(&user_home_dir());
    if id == ModuleId::Iroh
        && let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        // Existing federation bundles can place the gateway next to the hub.
        extra_dirs.push(dir.to_owned());
        if dir.ends_with("deps")
            && let Some(parent) = dir.parent()
        {
            extra_dirs.push(parent.to_owned());
        }
    }
    discover_binary_with_env(
        id,
        flock_home,
        cfg,
        env_override.as_deref(),
        path_env.as_deref(),
        &extra_dirs,
    )
}

/// Pure, testable variant of [`discover_binary`] accepting explicit env override and `PATH`.
pub fn discover_binary_with_env(
    id: ModuleId,
    flock_home: &Path,
    cfg: &ModuleEntryConfig,
    env_override: Option<&str>,
    path_env: Option<&OsStr>,
    extra_dirs: &[PathBuf],
) -> Option<DiscoveredBinary> {
    let desc = id.descriptor();

    // (a) Explicit config binary_path or env override.
    if let Some(custom) = cfg
        .binary_path
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let p = PathBuf::from(custom);
        if p.is_file() {
            return Some(DiscoveredBinary {
                path: p,
                source: ModuleInstallSource::Custom,
            });
        }
    }
    if let Some(over) = env_override.map(str::trim).filter(|s| !s.is_empty()) {
        let p = PathBuf::from(over);
        if p.is_file() {
            return Some(DiscoveredBinary {
                path: p,
                source: ModuleInstallSource::Path,
            });
        }
    }

    let managed_release = release_bin_path(flock_home, id);
    if cfg.install_source == Some(ModuleInstallSource::Release) && managed_release.is_file() {
        return Some(DiscoveredBinary {
            path: managed_release,
            source: ModuleInstallSource::Release,
        });
    }

    // (b) Flock-managed npm prefix.
    let managed_npm = npm_native_path(flock_home, &desc.npm_package, &desc.binary_name);
    if managed_npm.is_file() {
        return Some(DiscoveredBinary {
            path: managed_npm,
            source: ModuleInstallSource::Npm,
        });
    }

    // (c) Global npm / PATH binary.
    if let Some(found) = find_on_path(&desc.binary_name, path_env, extra_dirs) {
        return Some(DiscoveredBinary {
            path: found,
            source: ModuleInstallSource::Path,
        });
    }

    // (d) Flock-managed GitHub Release binary.
    if managed_release.is_file() {
        return Some(DiscoveredBinary {
            path: managed_release,
            source: ModuleInstallSource::Release,
        });
    }

    None
}

fn candidate_bin_names(bin_name: &str) -> Vec<String> {
    if cfg!(windows) {
        vec![
            format!("{bin_name}.exe"),
            format!("{bin_name}.cmd"),
            bin_name.to_string(),
        ]
    } else {
        vec![bin_name.to_string()]
    }
}

fn find_on_path(
    bin_name: &str,
    path_env: Option<&OsStr>,
    extra_dirs: &[PathBuf],
) -> Option<PathBuf> {
    let names = candidate_bin_names(bin_name);
    if let Some(raw_path) = path_env {
        for dir in std::env::split_paths(raw_path) {
            for name in &names {
                let candidate = dir.join(name);
                if candidate.is_file() {
                    return Some(candidate);
                }
            }
        }
    }
    for dir in extra_dirs {
        for name in &names {
            let candidate = dir.join(name);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

/// Probes `<path> --version` with a short timeout and strips the leading `<bin_name> ` prefix.
pub async fn probe_binary_version(path: &Path, bin_name: &str) -> Option<String> {
    let mut cmd = Command::new(path);
    cmd.arg("--version")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    #[cfg(windows)]
    cmd.creation_flags(0x0800_0000);

    let mut child = cmd.spawn().ok()?;
    let mut out = Vec::new();
    let read = async {
        child
            .stdout
            .take()?
            .take(4097)
            .read_to_end(&mut out)
            .await
            .ok()?;
        if out.len() > 4096 {
            return None;
        }
        child.wait().await.ok()
    };
    let Ok(Some(status)) = tokio::time::timeout(VERSION_PROBE_TIMEOUT, read).await else {
        let _ = child.start_kill();
        let _ = tokio::time::timeout(Duration::from_secs(1), child.wait()).await;
        return None;
    };
    if !status.success() {
        return None;
    }
    let text = std::str::from_utf8(&out).ok()?.trim();
    let stripped = text
        .strip_prefix(bin_name)
        .map(str::trim)
        .unwrap_or(text)
        .trim();
    (!stripped.is_empty()).then(|| stripped.to_string())
}

pub(super) fn npm_executable() -> String {
    if let Ok(over) = std::env::var("FLOCK_NPM_BIN") {
        let trimmed = over.trim();
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
    }
    if cfg!(windows) {
        "npm.cmd".to_string()
    } else {
        "npm".to_string()
    }
}

/// Installs `<pkg>@<ver|latest>` into `$FLOCK_HOME/modules/npm`.
pub async fn install_via_npm(
    flock_home: &Path,
    pkg: &str,
    version: Option<&str>,
    bin_name: &str,
) -> Result<PathBuf> {
    install_via_npm_with(&npm_executable(), flock_home, pkg, version, bin_name).await
}

async fn install_via_npm_with(
    npm: &str,
    flock_home: &Path,
    pkg: &str,
    version: Option<&str>,
    bin_name: &str,
) -> Result<PathBuf> {
    let _write = NPM_WRITE.lock().await;
    let prefix = npm_prefix_dir(flock_home);
    std::fs::create_dir_all(&prefix).map_err(|e| {
        FlockError::Internal(format!(
            "create npm module directory {} failed: {e}",
            prefix.display()
        ))
    })?;
    let spec = match version.map(str::trim).filter(|s| !s.is_empty()) {
        Some(v) => format!("{pkg}@{}", v.trim_start_matches(['v', 'V'])),
        None => format!("{pkg}@latest"),
    };
    let mut cmd = Command::new(npm);
    cmd.env("FLOCK_STRICT_POSTINSTALL", "1")
        .arg("install")
        .arg("--prefix")
        .arg(&prefix)
        .arg("--no-audit")
        .arg("--no-fund")
        .arg(&spec)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(windows)]
    cmd.creation_flags(0x0800_0000);

    let output = tokio::time::timeout(Duration::from_secs(180), cmd.output())
        .await
        .map_err(|_| FlockError::Internal(format!("npm install timed out for {spec}")))?
        .map_err(|e| FlockError::Internal(format!("failed to invoke '{npm}': {e}")))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let stdout = String::from_utf8_lossy(&output.stdout);
        let detail = if !stderr.trim().is_empty() {
            stderr.trim()
        } else {
            stdout.trim()
        };
        return Err(FlockError::Internal(format!(
            "npm install {spec} failed (status {}): {detail}",
            output.status
        )));
    }
    // Never probe the JS shim: it can lazily download a missing binary.
    let bin = npm_native_path(flock_home, pkg, bin_name);
    if !bin.is_file() {
        return Err(FlockError::Internal(format!(
            "npm install {spec} succeeded but binary not found at {}",
            bin.display()
        )));
    }
    verify_version(&bin, bin_name, version).await?;
    Ok(bin)
}

pub(super) async fn verify_version(
    path: &Path,
    name: &str,
    requested: Option<&str>,
) -> Result<String> {
    let actual = probe_binary_version(path, name).await.ok_or_else(|| {
        FlockError::Internal(format!(
            "cannot verify {name} --version at {}",
            path.display()
        ))
    })?;
    // A successful process can still be a launcher printing a diagnostic.
    let version = actual.trim_start_matches(['v', 'V']);
    let mut core = version
        .split(['-', '+'])
        .next()
        .unwrap_or_default()
        .split('.');
    if !(0..3).all(|_| core.next().is_some_and(|part| part.parse::<u64>().is_ok()))
        || core.next().is_some()
    {
        return Err(FlockError::Internal(format!(
            "invalid {name} --version output at {}",
            path.display()
        )));
    }
    if let Some(expected) = requested
        .map(str::trim)
        .map(|s| s.trim_start_matches(['v', 'V']))
        .filter(|s| !s.is_empty() && *s != "latest")
        && version != expected
    {
        return Err(FlockError::Internal(format!(
            "{name} version mismatch at {}: expected {expected}, got {actual}",
            path.display()
        )));
    }
    Ok(version.to_owned())
}

/// Uninstalls `<pkg>` from `$FLOCK_HOME/modules/npm` if present.
pub async fn uninstall_via_npm(flock_home: &Path, pkg: &str) -> Result<()> {
    uninstall_via_npm_with(&npm_executable(), flock_home, pkg).await
}

pub(super) async fn uninstall_via_npm_with(npm: &str, flock_home: &Path, pkg: &str) -> Result<()> {
    let _write = NPM_WRITE.lock().await;
    let prefix = npm_prefix_dir(flock_home);
    if !prefix.is_dir() {
        return Ok(());
    }
    let mut cmd = Command::new(npm);
    cmd.arg("uninstall")
        .arg("--prefix")
        .arg(&prefix)
        .arg(pkg)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(windows)]
    cmd.creation_flags(0x0800_0000);

    let output = tokio::time::timeout(Duration::from_secs(60), cmd.output())
        .await
        .map_err(|_| FlockError::Internal(format!("npm uninstall timed out for {pkg}")))?
        .map_err(|e| FlockError::Internal(format!("failed to invoke '{npm}': {e}")))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(FlockError::Internal(format!(
            "npm uninstall {pkg} failed (status {}): {}",
            output.status,
            stderr.trim()
        )));
    }
    Ok(())
}

/// Downloads a module binary from GitHub Releases and verifies its SHA-256 against `SHA256SUMS.txt`
/// before atomically swapping it into `$FLOCK_HOME/bin/<bin>[.exe]`.
pub async fn install_via_github_release(
    client: &reqwest::Client,
    flock_home: &Path,
    id: ModuleId,
    version: Option<&str>,
    progress_cb: impl Fn(u8) + Send + Sync,
) -> Result<PathBuf> {
    let releases_base = format!("https://github.com/{GITHUB_REPO}/releases");
    install_via_release_from_base(client, &releases_base, flock_home, id, version, progress_cb)
        .await
}

pub(crate) async fn install_via_release_from_base(
    client: &reqwest::Client,
    releases_base: &str,
    flock_home: &Path,
    id: ModuleId,
    version: Option<&str>,
    progress_cb: impl Fn(u8) + Send + Sync,
) -> Result<PathBuf> {
    let asset_name = module_release_asset_name(id).ok_or_else(|| {
        FlockError::InvalidRequest(format!(
            "unsupported platform {}/{} for prebuilt {}",
            std::env::consts::OS,
            std::env::consts::ARCH,
            id.descriptor().binary_name
        ))
    })?;
    let base = releases_base.trim_end_matches('/');
    let mut candidates = Vec::with_capacity(3);
    if let Some(ver) = version.map(str::trim).filter(|s| !s.is_empty()) {
        let tag = format!("v{}", ver.trim_start_matches(['v', 'V']));
        if valid_release_component(&tag) {
            candidates.push((
                format!("{base}/download/{tag}/{asset_name}"),
                format!("{base}/download/{tag}/SHA256SUMS.txt"),
            ));
        }
    } else {
        let exact_tag = format!("v{}", env!("CARGO_PKG_VERSION"));
        candidates.push((
            format!("{base}/download/{exact_tag}/{asset_name}"),
            format!("{base}/download/{exact_tag}/SHA256SUMS.txt"),
        ));
        candidates.push((
            format!("{base}/latest/download/{asset_name}"),
            format!("{base}/latest/download/SHA256SUMS.txt"),
        ));
    }

    let ua = format!("flock/{}", env!("CARGO_PKG_VERSION"));
    let mut selected = None;
    for (dl_url, sums_url) in candidates {
        match client
            .get(&dl_url)
            .header("User-Agent", &ua)
            .timeout(Duration::from_secs(300))
            .send()
            .await
        {
            Ok(resp) if resp.status().is_success() => {
                selected = Some((resp, sums_url));
                break;
            }
            Ok(resp) if resp.status() == reqwest::StatusCode::NOT_FOUND => continue,
            Ok(resp) => {
                return Err(FlockError::Internal(format!(
                    "download failed with HTTP {} from {dl_url}",
                    resp.status()
                )));
            }
            Err(e) => {
                return Err(FlockError::Internal(format!(
                    "download request to {dl_url} failed: {e}"
                )));
            }
        }
    }
    let (mut resp, sums_url) = selected.ok_or_else(|| {
        FlockError::NotFound(format!(
            "no GitHub release currently publishes '{asset_name}'"
        ))
    })?;

    let expected_sha = fetch_expected_sha256(client, &sums_url, asset_name).await?;

    let target = release_bin_path(flock_home, id);
    let parent = target.parent().expect("module release binary under bin/");
    std::fs::create_dir_all(parent)
        .map_err(|e| FlockError::Internal(format!("create {} failed: {e}", parent.display())))?;
    let (file, tmp_path) = tempfile::Builder::new()
        .prefix(&format!(".flock-{}-", id.as_str()))
        .suffix(".part")
        .tempfile_in(parent)
        .map_err(|e| FlockError::Internal(format!("create temp download file failed: {e}")))?
        .into_parts();
    let mut file = tokio::fs::File::from_std(file);

    let total = resp.content_length();
    let mut downloaded = 0u64;
    let mut last_pct = 0u8;
    let mut hasher = Sha256::new();

    while let Some(chunk) = resp
        .chunk()
        .await
        .map_err(|e| FlockError::Internal(format!("download stream interrupted: {e}")))?
    {
        hasher.update(&chunk);
        file.write_all(&chunk)
            .await
            .map_err(|e| FlockError::Internal(format!("write download chunk failed: {e}")))?;
        downloaded = downloaded.saturating_add(chunk.len() as u64);
        if let Some(t) = total
            && t > 0
        {
            let pct = ((downloaded.saturating_mul(100)) / t).min(99) as u8;
            if pct >= last_pct.saturating_add(5) {
                last_pct = pct;
                progress_cb(pct);
            }
        }
    }
    file.flush()
        .await
        .map_err(|e| FlockError::Internal(format!("flush temp download file failed: {e}")))?;
    drop(file);

    let actual_sha = hasher
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect::<String>();
    if actual_sha != expected_sha {
        return Err(FlockError::Internal(format!(
            "SHA-256 checksum mismatch for {asset_name} (expected {expected_sha}, got {actual_sha})"
        )));
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&tmp_path, std::fs::Permissions::from_mode(0o755))
            .map_err(|e| FlockError::Internal(format!("set module executable mode failed: {e}")))?;
    }

    // Same-directory atomic replacement leaves the previous executable intact on failure.
    tmp_path.persist(&target).map_err(|e| {
        FlockError::Internal(format!(
            "replace module binary at {} failed: {e}",
            target.display()
        ))
    })?;
    progress_cb(100);
    Ok(target)
}

/// Installs or updates a module with **npm first**, automatically falling back to
/// verified GitHub Release download if `npm` is missing or fails (unless `source` forces one).
pub async fn install_with_fallback(
    client: &reqwest::Client,
    flock_home: &Path,
    id: ModuleId,
    source: Option<ModuleInstallSource>,
    version: Option<&str>,
    progress_cb: impl Fn(u8) + Send + Sync,
) -> Result<(PathBuf, ModuleInstallSource)> {
    install_with_fallback_using(
        &npm_executable(),
        client,
        flock_home,
        id,
        source,
        version,
        progress_cb,
    )
    .await
}

pub(super) async fn install_with_fallback_using(
    npm: &str,
    client: &reqwest::Client,
    flock_home: &Path,
    id: ModuleId,
    source: Option<ModuleInstallSource>,
    version: Option<&str>,
    progress_cb: impl Fn(u8) + Send + Sync,
) -> Result<(PathBuf, ModuleInstallSource)> {
    let release = install_via_github_release(client, flock_home, id, version, &progress_cb);
    install_from_sources(npm, release, flock_home, id, source, version, &progress_cb).await
}

// Keep the verified release request lazy: an explicitly selected npm install
// must never start a download, even when strict postinstall fails.
async fn install_from_sources(
    npm: &str,
    release: impl Future<Output = Result<PathBuf>>,
    flock_home: &Path,
    id: ModuleId,
    source: Option<ModuleInstallSource>,
    version: Option<&str>,
    progress_cb: impl Fn(u8) + Send + Sync,
) -> Result<(PathBuf, ModuleInstallSource)> {
    let desc = id.descriptor();
    match source {
        Some(ModuleInstallSource::Npm) => {
            progress_cb(10);
            let bin = install_via_npm_with(
                npm,
                flock_home,
                &desc.npm_package,
                version,
                &desc.binary_name,
            )
            .await?;
            progress_cb(100);
            Ok((bin, ModuleInstallSource::Npm))
        }
        Some(ModuleInstallSource::Release) => {
            let bin = release.await?;
            Ok((bin, ModuleInstallSource::Release))
        }
        Some(ModuleInstallSource::Path | ModuleInstallSource::Custom) => {
            Err(FlockError::InvalidRequest(format!(
                "unsupported install source '{}' (expected 'npm' or 'release')",
                source.unwrap()
            )))
        }
        None => {
            progress_cb(10);
            match install_via_npm_with(
                npm,
                flock_home,
                &desc.npm_package,
                version,
                &desc.binary_name,
            )
            .await
            {
                Ok(bin) => {
                    progress_cb(100);
                    Ok((bin, ModuleInstallSource::Npm))
                }
                Err(npm_err) => {
                    tracing::warn!(
                        module = %id,
                        error = %npm_err,
                        "npm install failed; falling back to GitHub Release download"
                    );
                    progress_cb(20);
                    let bin = release.await
                            .map_err(|rel_err| {
                                FlockError::Internal(format!(
                                    "npm install failed ({npm_err}); GitHub Release fallback failed ({rel_err})"
                                ))
                            })?;
                    Ok((bin, ModuleInstallSource::Release))
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{Router, routing::get};
    use tokio::net::TcpListener;

    #[cfg(unix)]
    #[tokio::test]
    async fn managed_npm_requires_strict_postinstall_and_a_working_native_binary() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("npm");
        std::fs::write(
            &script,
            r#"#!/bin/sh
set -eu
mkdir -p "$3/node_modules/.bin"
touch "$3/node_modules/.bin/flock-memory"
echo "$FLOCK_STRICT_POSTINSTALL" > "$3/strict"
"#,
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        let prefix = npm_prefix_dir(dir.path());
        let install = || {
            install_via_npm_with(
                script.to_str().unwrap(),
                dir.path(),
                "@flock-hub/memory",
                Some("1.2.3"),
                "flock-memory",
            )
        };
        assert!(install().await.is_err());
        assert_eq!(
            std::fs::read_to_string(prefix.join("strict"))
                .unwrap()
                .trim(),
            "1"
        );
        let native = prefix.join("node_modules/@flock-hub/memory/vendor/flock-memory");
        std::fs::create_dir_all(native.parent().unwrap()).unwrap();
        std::fs::write(&native, "#!/bin/sh\nexit 1\n").unwrap();
        std::fs::set_permissions(&native, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(install().await.is_err());
        std::fs::write(&native, "#!/bin/sh\necho flock-memory 1.2.2\n").unwrap();
        assert!(install().await.is_err());
        std::fs::write(&native, "#!/bin/sh\necho broken\n").unwrap();
        assert!(
            install_via_npm_with(
                script.to_str().unwrap(),
                dir.path(),
                "@flock-hub/memory",
                None,
                "flock-memory"
            )
            .await
            .is_err()
        );
        std::fs::write(&native, "#!/bin/sh\necho flock-memory 1.2.3\n").unwrap();
        assert_eq!(install().await.unwrap(), native);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn shared_npm_prefix_serializes_install_and_uninstall() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("npm");
        std::fs::write(&script, r#"#!/bin/sh
set -eu
cd "$3"
mkdir in-use
sleep 0.1
if [ "$1" = install ]; then
    mkdir -p node_modules/@flock-hub/memory/vendor
    printf '#!/bin/sh\necho flock-memory 1.2.3\n' > node_modules/@flock-hub/memory/vendor/flock-memory
    chmod +x node_modules/@flock-hub/memory/vendor/flock-memory
fi
rmdir in-use
"#).unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        let npm = script.to_str().unwrap();
        std::fs::create_dir_all(npm_prefix_dir(dir.path())).unwrap();
        let (install, uninstall) = tokio::join!(
            install_via_npm_with(npm, dir.path(), "@flock-hub/memory", None, "flock-memory"),
            uninstall_via_npm_with(npm, dir.path(), "@flock-hub/worktree"),
        );
        install.unwrap();
        uninstall.unwrap();
    }

    #[test]
    fn linux_arm64_iroh_asset() {
        assert_eq!(
            asset_for_platform(ModuleId::Iroh, "linux", "aarch64"),
            Some("flock-iroh-gateway-aarch64-unknown-linux-gnu")
        );
    }

    #[test]
    fn discovery_priority_order() {
        let dir = tempfile::tempdir().unwrap();
        let flock_home = dir.path().join("flock");
        let custom = dir.path().join("custom-wt");
        let env_bin = dir.path().join("env-wt");
        let path_dir = dir.path().join("global-bin");
        let path_bin = path_dir.join(ModuleId::Worktree.binary_filename());
        let npm_bin = npm_native_path(&flock_home, "@flock-hub/worktree", "flock-worktree");
        let rel_bin = release_bin_path(&flock_home, ModuleId::Worktree);

        for p in [&custom, &env_bin, &path_bin, &npm_bin, &rel_bin] {
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, b"#!/bin/sh\necho flock-worktree 0.4.0-beta.7\n").unwrap();
        }
        let path_env = std::env::join_paths([&path_dir]).unwrap();

        // (a1) explicit binary_path in modules.toml wins over everything
        let mut cfg = ModuleEntryConfig {
            binary_path: Some(custom.to_string_lossy().to_string()),
            ..Default::default()
        };
        let found = discover_binary_with_env(
            ModuleId::Worktree,
            &flock_home,
            &cfg,
            Some(env_bin.to_str().unwrap()),
            Some(&path_env),
            &[],
        )
        .unwrap();
        assert_eq!(found.path, custom);
        assert_eq!(found.source, ModuleInstallSource::Custom);

        // (a2) env override beats managed npm
        cfg.binary_path = None;
        let found = discover_binary_with_env(
            ModuleId::Worktree,
            &flock_home,
            &cfg,
            Some(env_bin.to_str().unwrap()),
            Some(&path_env),
            &[],
        )
        .unwrap();
        assert_eq!(found.path, env_bin);
        assert_eq!(found.source, ModuleInstallSource::Path);

        // A saved release selection must beat both an old npm copy and PATH.
        cfg.install_source = Some(ModuleInstallSource::Release);
        let selected = discover_binary_with_env(
            ModuleId::Worktree,
            &flock_home,
            &cfg,
            None,
            Some(&path_env),
            &[],
        )
        .unwrap();
        assert_eq!(selected.path, rel_bin);
        cfg.binary_path = Some(custom.to_string_lossy().to_string());
        assert_eq!(
            discover_binary_with_env(ModuleId::Worktree, &flock_home, &cfg, None, None, &[],)
                .unwrap()
                .path,
            custom
        );
        cfg = ModuleEntryConfig::default();

        // (b) managed npm beats PATH
        let found = discover_binary_with_env(
            ModuleId::Worktree,
            &flock_home,
            &cfg,
            None,
            Some(&path_env),
            &[],
        )
        .unwrap();
        assert_eq!(found.path, npm_bin);
        assert_eq!(found.source, ModuleInstallSource::Npm);

        // (c) PATH beats release
        std::fs::remove_file(&npm_bin).unwrap();
        let found = discover_binary_with_env(
            ModuleId::Worktree,
            &flock_home,
            &cfg,
            None,
            Some(&path_env),
            &[],
        )
        .unwrap();
        assert_eq!(found.path, path_bin);
        assert_eq!(found.source, ModuleInstallSource::Path);

        // (d) release fallback
        std::fs::remove_file(&path_bin).unwrap();
        let found = discover_binary_with_env(
            ModuleId::Worktree,
            &flock_home,
            &cfg,
            None,
            Some(&path_env),
            &[],
        )
        .unwrap();
        assert_eq!(found.path, rel_bin);
        assert_eq!(found.source, ModuleInstallSource::Release);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn strict_postinstall_failure_falls_back_only_for_automatic_source() {
        use std::os::unix::fs::PermissionsExt;
        let id = ModuleId::Worktree;
        let Some(asset) = module_release_asset_name(id) else {
            return;
        };
        let dir = tempfile::tempdir().unwrap();
        let npm = dir.path().join("npm");
        std::fs::write(
            &npm,
            r#"#!/bin/sh
if [ "$FLOCK_STRICT_POSTINSTALL" = 1 ]; then
    echo 'strict postinstall failed' >&2
    exit 1
fi
"#,
        )
        .unwrap();
        std::fs::set_permissions(&npm, std::fs::Permissions::from_mode(0o755)).unwrap();
        let payload = "#!/bin/sh\necho flock-worktree 1.2.3\n";
        let hash: String = Sha256::digest(payload.as_bytes())
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        let app = Router::new()
            .route(
                &format!("/download/v1.2.3/{asset}"),
                get(move || async move { payload }),
            )
            .route(
                "/download/v1.2.3/SHA256SUMS.txt",
                get(move || async move { format!("{hash}  {asset}\n") }),
            );
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let install = |source| {
            let release = install_via_release_from_base(
                &client,
                &base,
                dir.path(),
                id,
                Some("1.2.3"),
                |_| {},
            );
            install_from_sources(
                npm.to_str().unwrap(),
                release,
                dir.path(),
                id,
                source,
                Some("1.2.3"),
                |_| {},
            )
        };
        let err = install(Some(ModuleInstallSource::Npm)).await.unwrap_err();
        assert!(err.to_string().contains("strict postinstall failed"));
        assert!(!release_bin_path(dir.path(), id).exists());
        let (path, source) = install(None).await.unwrap();
        assert_eq!(source, ModuleInstallSource::Release);
        assert_eq!(path, release_bin_path(dir.path(), id));
        assert_eq!(std::fs::read_to_string(path).unwrap(), payload);
    }

    #[tokio::test]
    async fn release_transport_failure_is_not_a_missing_asset() {
        if module_release_asset_name(ModuleId::Memory).is_none() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        drop(listener);
        let result = install_via_release_from_base(
            &reqwest::Client::builder().no_proxy().build().unwrap(),
            &base,
            dir.path(),
            ModuleId::Memory,
            Some("1.0.0"),
            |_| {},
        )
        .await;
        assert!(matches!(result, Err(FlockError::Internal(_))), "{result:?}");
    }

    #[tokio::test]
    async fn release_download_verifies_sha256_and_rejects_mismatch() {
        let Some(asset_name) = module_release_asset_name(ModuleId::Worktree) else {
            return;
        };
        let payload = vec![0x7fu8; 2048];
        let digest = Sha256::digest(&payload)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>();
        let good_sums = format!("{digest}  {asset_name}\n");
        let bad_sums = format!("{}  {asset_name}\n", "0".repeat(64));

        let payload_good = payload.clone();
        let payload_bad = payload.clone();
        let app = Router::new()
            .route(
                &format!("/good/download/v0.4.0-beta.7/{asset_name}"),
                get(move || {
                    let b = payload_good.clone();
                    async move { b }
                }),
            )
            .route(
                "/good/download/v0.4.0-beta.7/SHA256SUMS.txt",
                get(move || {
                    let s = good_sums.clone();
                    async move { s }
                }),
            )
            .route(
                &format!("/bad/download/v0.4.0-beta.7/{asset_name}"),
                get(move || {
                    let b = payload_bad.clone();
                    async move { b }
                }),
            )
            .route(
                "/bad/download/v0.4.0-beta.7/SHA256SUMS.txt",
                get(move || {
                    let s = bad_sums.clone();
                    async move { s }
                }),
            );
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let dir = tempfile::tempdir().unwrap();
        let client = reqwest::Client::new();
        let bad_res = install_via_release_from_base(
            &client,
            &format!("http://{addr}/bad"),
            dir.path(),
            ModuleId::Worktree,
            Some("0.4.0-beta.7"),
            |_| {},
        )
        .await;
        assert!(bad_res.is_err());
        assert!(!release_bin_path(dir.path(), ModuleId::Worktree).exists());

        let target = release_bin_path(dir.path(), ModuleId::Worktree);
        std::fs::write(&target, b"previous").unwrap();
        let backup = target.with_added_extension("bak");
        std::fs::write(&backup, b"unrelated").unwrap();
        let ok_path = install_via_release_from_base(
            &client,
            &format!("http://{addr}/good"),
            dir.path(),
            ModuleId::Worktree,
            Some("0.4.0-beta.7"),
            |_| {},
        )
        .await
        .unwrap();
        assert_eq!(ok_path, release_bin_path(dir.path(), ModuleId::Worktree));
        assert_eq!(std::fs::read(&ok_path).unwrap(), payload);
        assert_eq!(std::fs::read(backup).unwrap(), b"unrelated");
    }
}
