//! Single source of truth for ZCode (`ZCode.app` + headless `zcode` CLI / bundled `zcode.cjs`)
//! filesystem layout, app/CLI discovery, writable builtin provider config resolution, and
//! Zero-Interference guards.

use flock_core::paths::{
    extra_cli_bin_dirs, is_forbidden_write_path_with_roots,
    is_zcode_forbidden_write_path_with_roots, user_home_dir, zcode_home,
};
use flock_installer::InstallerPaths;
use std::collections::HashSet;
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};

/// Canonical Flock harness identifier for ZCode.
pub const ZCODE_HARNESS_ID: &str = "zcode";

/// Canonical Flock peer identifier for ZCode.
pub const ZCODE_PEER_ID: &str = "zcode";

/// Canonical human-friendly display name for ZCode.
pub const ZCODE_DISPLAY_NAME: &str = "ZCode";

/// Canonical SessionGraph source identifier for ZCode.
pub const ZCODE_SESSIONGRAPH_SOURCE_ID: &str = "zcode";

/// Canonical SessionGraph display name for ZCode.
pub const ZCODE_SESSIONGRAPH_DISPLAY_NAME: &str = "ZCode";

/// Canonical standalone ZCode CLI binary name.
pub const ZCODE_CLI_BINARY: &str = "zcode";

/// Supported CLI binary names in discovery priority order.
pub const ZCODE_CLI_BINARY_ALIASES: &[&str] = &["zcode", "zc"];

/// macOS bundle identifier for ZCode desktop app.
pub const ZCODE_MACOS_BUNDLE_ID: &str = "dev.zcode.app";

/// Resolved ZCode headless execution command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ZCodeCliCommand {
    /// Standalone `zcode` / `zc` binary found on `PATH` or extra bin directories.
    Standalone { executable: PathBuf },
    /// Bundled Electron desktop binary running `glm/zcode.cjs` with `ELECTRON_RUN_AS_NODE=1`.
    BundledElectron {
        executable: PathBuf,
        zcode_cjs: PathBuf,
        bundled_builtin_config: Option<PathBuf>,
    },
}

impl ZCodeCliCommand {
    pub fn display_path(&self) -> &Path {
        match self {
            Self::Standalone { executable } | Self::BundledElectron { executable, .. } => {
                executable.as_path()
            }
        }
    }
}

/// Resolved filesystem layout rooted at `$HOME`, `$ZCODE_HOME` / `~/.zcode`, `$FLOCK_HOME`,
/// and optional desktop app bundle (`ZCode.app` / `ZCode.exe`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ZCodeLayout {
    pub home_dir: PathBuf,
    pub zcode_home: PathBuf,
    pub flock_home: PathBuf,
    pub app_bundle_dir: Option<PathBuf>,
}

impl ZCodeLayout {
    /// Resolves layout from environment variables (`ZCODE_HOME`, `FLOCK_HOME`, `HOME`/`USERPROFILE`).
    pub fn from_env() -> Self {
        let home_dir = user_home_dir();
        let zcode_dir = match std::env::var_os("ZCODE_HOME").filter(|v| !v.is_empty()) {
            Some(raw) => expand_tilde_os(&raw, &home_dir),
            None => zcode_home(),
        };
        let flock_dir = flock_core::paths::flock_home();
        let app_bundle_dir = find_system_zcode_app(&home_dir);
        Self {
            home_dir,
            zcode_home: zcode_dir,
            flock_home: flock_dir,
            app_bundle_dir,
        }
    }

    /// Constructs a hermetic layout with explicit `(home_dir, zcode_home)` roots.
    pub fn from_roots(home_dir: impl Into<PathBuf>, zcode_home: impl Into<PathBuf>) -> Self {
        let home_dir = home_dir.into();
        let zcode_home = expand_tilde_path(&zcode_home.into(), &home_dir);
        let flock_home = home_dir.join(".config").join("flock");
        Self {
            home_dir,
            zcode_home,
            flock_home,
            app_bundle_dir: None,
        }
    }

    /// Constructs a hermetic layout with explicit `(home_dir, zcode_home, flock_home, app_bundle_dir)`.
    pub fn from_roots_full(
        home_dir: impl Into<PathBuf>,
        zcode_home: impl Into<PathBuf>,
        flock_home: impl Into<PathBuf>,
        app_bundle_dir: Option<PathBuf>,
    ) -> Self {
        let home_dir = home_dir.into();
        let zcode_home = expand_tilde_path(&zcode_home.into(), &home_dir);
        let flock_home = expand_tilde_path(&flock_home.into(), &home_dir);
        Self {
            home_dir,
            zcode_home,
            flock_home,
            app_bundle_dir,
        }
    }

    /// Constructs a layout aligned with [`InstallerPaths`].
    ///
    /// In hermetic sandbox mode (`paths.path_env.is_none()`), this ALWAYS roots `zcode_home`
    /// under `paths.home_dir` and disables host bundle discovery so host files never leak into tests.
    pub fn from_installer_paths(paths: &InstallerPaths) -> Self {
        let use_env = paths.path_env.is_some();
        let zcode_dir = if use_env {
            std::env::var_os("ZCODE_HOME")
                .filter(|v| !v.is_empty())
                .map(|raw| expand_tilde_os(&raw, &paths.home_dir))
                .unwrap_or_else(|| paths.home_dir.join(".zcode"))
        } else {
            paths.home_dir.join(".zcode")
        };
        let app_bundle_dir = if use_env && paths.probe_processes {
            find_system_zcode_app(&paths.home_dir)
        } else {
            None
        };

        Self {
            home_dir: paths.home_dir.clone(),
            zcode_home: zcode_dir,
            flock_home: paths.flock_home.clone(),
            app_bundle_dir,
        }
    }

    /// ZCode CLI configuration (`<zcode_home>/cli/config.json`).
    ///
    /// Zero-Interference Redline: Flock ONLY manages `mcp.servers.flock` (and `mcp.servers.<id>`
    /// during explicit MCP asset adoption/rollback) using canonical ZCode schema keys.
    pub fn cli_config_path(&self) -> PathBuf {
        self.zcode_home.join("cli").join("config.json")
    }

    /// ZCode SQLite database (`<zcode_home>/cli/db/db.sqlite`, strictly read-only).
    pub fn cli_db_path(&self) -> PathBuf {
        self.zcode_home.join("cli").join("db").join("db.sqlite")
    }

    /// Canonical writable ZCode user skills directory (`<zcode_home>/skills`).
    pub fn skills_dir(&self) -> PathBuf {
        self.zcode_home.join("skills")
    }

    /// ZCode v2 BYOK provider configuration (`<zcode_home>/v2/provider_config.json`, read-only).
    pub fn provider_config_path(&self) -> PathBuf {
        self.zcode_home.join("v2").join("provider_config.json")
    }

    /// ZCode v2 Coding Plan credentials (`<zcode_home>/v2/credentials.json`, read-only).
    pub fn credentials_path(&self) -> PathBuf {
        self.zcode_home.join("v2").join("credentials.json")
    }

    /// ZCode v2 runtime provider directory (`<zcode_home>/v2/runtime/provider`, read-only probe).
    pub fn runtime_provider_dir(&self) -> PathBuf {
        self.zcode_home.join("v2").join("runtime").join("provider")
    }

    /// Returns `true` when ZCode config or data directories exist on disk.
    pub fn has_zcode_data_dir(&self) -> bool {
        self.zcode_home.is_dir()
            || self.cli_config_path().is_file()
            || self.cli_db_path().is_file()
            || self.skills_dir().is_dir()
            || self.provider_config_path().is_file()
            || self.credentials_path().is_file()
    }

    /// Hard Zero-Interference Redline check against this layout's roots.
    pub fn is_forbidden_path(&self, path: &Path) -> bool {
        let gemini_home = self.home_dir.join(".gemini");
        let dsh_home = self.home_dir.join(".dsh");
        if is_forbidden_write_path_with_roots(path, &self.home_dir, &gemini_home, &dsh_home) {
            return true;
        }
        is_zcode_forbidden_write_path_with_roots(path, &self.home_dir, &self.zcode_home)
    }

    /// Standard standalone CLI search directories across macOS, Linux, and Windows.
    pub fn cli_bin_search_dirs(&self) -> Vec<PathBuf> {
        let mut dirs = vec![
            self.home_dir.join(".local").join("bin"),
            self.zcode_home.join("bin"),
            self.home_dir.join(".zcode").join("bin"),
        ];

        #[cfg(target_os = "macos")]
        {
            dirs.push(PathBuf::from("/usr/local/bin"));
            dirs.push(PathBuf::from("/opt/homebrew/bin"));
        }

        #[cfg(not(any(target_os = "macos", windows)))]
        {
            dirs.push(PathBuf::from("/usr/local/bin"));
            dirs.push(PathBuf::from("/usr/bin"));
        }

        dirs.extend(extra_cli_bin_dirs(&self.home_dir));
        dirs
    }

    /// Discovers bundled `ZCode.app` / `ZCode.exe` resources (`executable`, `glm/zcode.cjs`,
    /// `config/provider/zcode-builtin.json`).
    pub fn find_app_bundle_resources(&self) -> Option<(PathBuf, PathBuf, Option<PathBuf>)> {
        if let Some(ref custom) = self.app_bundle_dir
            && let Some(res) = resolve_bundle_resources_from_root(custom)
        {
            return Some(res);
        }
        None
    }

    /// Returns `true` when either a desktop bundle (`ZCode.app`/`ZCode.exe`) exists.
    pub fn has_app_bundle(&self) -> bool {
        self.app_bundle_dir.as_deref().is_some_and(app_root_exists)
    }

    /// Finds the best available headless ZCode CLI command (`Standalone` first, then `BundledElectron`).
    pub fn find_zcode_cli(
        &self,
        path_env: Option<&OsString>,
        extra_bin_dirs: &[PathBuf],
        include_system_dirs: bool,
    ) -> Option<ZCodeCliCommand> {
        let mut search_dirs = Vec::new();
        if let Some(path_val) = path_env {
            search_dirs.extend(std::env::split_paths(path_val));
        }
        search_dirs.extend(extra_bin_dirs.iter().cloned());
        if include_system_dirs {
            search_dirs.extend(self.cli_bin_search_dirs());
        }

        let mut bundled_fallback: Option<(PathBuf, PathBuf, Option<PathBuf>)> = None;
        for executable in collect_binaries_in_dirs(&search_dirs, ZCODE_CLI_BINARY_ALIASES) {
            if let Some(bundle) = resolve_bundle_resources_from_root(&executable) {
                bundled_fallback.get_or_insert(bundle);
                continue;
            }
            return Some(ZCodeCliCommand::Standalone { executable });
        }

        if let Some((executable, zcode_cjs, bundled_builtin_config)) =
            self.find_app_bundle_resources().or(bundled_fallback)
        {
            return Some(ZCodeCliCommand::BundledElectron {
                executable,
                zcode_cjs,
                bundled_builtin_config,
            });
        }

        None
    }

    /// Resolves a writable `zcode-builtin.json` path so ZCode's runtime provider refresh never
    /// attempts to create `.lock` files inside a read-only `.app` bundle (`EPERM`).
    pub fn resolve_writable_builtin_provider_config(
        &self,
        bundled_builtin_json: &Path,
    ) -> Option<PathBuf> {
        if let Some(existing) = find_existing_zcode_builtin_json(&self.runtime_provider_dir(), 5) {
            return Some(existing);
        }

        if !bundled_builtin_json.is_file() {
            return None;
        }
        let target = self
            .flock_home
            .join("runtime")
            .join("zcode")
            .join("zcode-builtin.json");
        let bytes = fs::read(bundled_builtin_json).ok()?;
        if target.is_file() && fs::read(&target).is_ok_and(|cur| cur == bytes) {
            return Some(target);
        }
        if flock_core::fs_util::atomic_write_bytes(&target, &bytes, None, false).is_ok() {
            return Some(target);
        }
        None
    }
}

fn app_root_exists(path: &Path) -> bool {
    path.is_dir() || path.is_file()
}

fn find_system_zcode_app(home_dir: &Path) -> Option<PathBuf> {
    #[cfg(target_os = "macos")]
    {
        let candidates = [
            PathBuf::from("/Applications/ZCode.app"),
            home_dir.join("Applications").join("ZCode.app"),
        ];
        candidates.into_iter().find(|p| p.is_dir())
    }
    #[cfg(windows)]
    {
        let mut candidates = Vec::new();
        if let Ok(local_app) = std::env::var("LOCALAPPDATA")
            && !local_app.trim().is_empty()
        {
            let la = PathBuf::from(local_app);
            candidates.push(la.join("Programs").join("ZCode"));
            candidates.push(la.join("ZCode"));
        }
        if let Ok(pf) = std::env::var("ProgramFiles")
            && !pf.trim().is_empty()
        {
            candidates.push(PathBuf::from(pf).join("ZCode"));
        }
        let _ = home_dir;
        candidates
            .into_iter()
            .find(|root| resolve_bundle_resources_from_root(root).is_some())
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        let _ = home_dir;
        None
    }
}

/// Resolves `(executable, zcode.cjs, optional zcode-builtin.json)` from an app bundle root.
pub fn resolve_bundle_resources_from_root(
    root: &Path,
) -> Option<(PathBuf, PathBuf, Option<PathBuf>)> {
    if root.is_file() {
        // Resolve symlinks and 8.3 aliases when the visible path hides the bundle.
        return bundle_for_binary(root).or_else(|| {
            let real = fs::canonicalize(root).ok()?;
            bundle_for_binary(&real)
        });
    }
    let contents = root.join("Contents");
    mac_bundle(&contents, None).or_else(|| flat_bundle(&root.join("ZCode.exe")))
}

type BundleResources = (PathBuf, PathBuf, Option<PathBuf>);

fn bundle_for_binary(exe: &Path) -> Option<BundleResources> {
    if is_windows_batch_file(exe) || !is_executable_file(exe) {
        return None;
    }
    let parent = exe.parent()?;
    if parent.file_name()?.eq_ignore_ascii_case("MacOS") {
        let contents = parent.parent()?;
        if let Some(frameworks) = contents.parent().and_then(Path::parent)
            && frameworks
                .file_name()
                .is_some_and(|n| n.eq_ignore_ascii_case("Frameworks"))
            && let Some(bundle) = mac_bundle(frameworks.parent()?, Some(exe))
        {
            return Some(bundle);
        }
        return mac_bundle(contents, Some(exe));
    }
    if !exe.file_stem()?.eq_ignore_ascii_case("zcode")
        || exe
            .extension()
            .is_some_and(|ext| !ext.eq_ignore_ascii_case("exe"))
    {
        return None;
    }
    flat_bundle(exe)
}

fn mac_bundle(contents: &Path, discovered: Option<&Path>) -> Option<BundleResources> {
    let resources = contents.join("Resources");
    let helper = contents.join("Frameworks/ZCode Helper.app/Contents/MacOS/ZCode Helper");
    let main = contents.join("MacOS/ZCode");
    let exe = [Some(helper.as_path()), Some(main.as_path()), discovered]
        .into_iter()
        .flatten()
        .find(|path| is_executable_file(path))?;
    bundle_files(exe, &resources)
}

fn flat_bundle(exe: &Path) -> Option<BundleResources> {
    let base = exe.parent()?;
    let preferred = base.join("ZCode.exe");
    let exe = if is_executable_file(&preferred) {
        &preferred
    } else {
        exe
    };
    bundle_files(exe, &base.join("resources"))
}

fn bundle_files(exe: &Path, resources: &Path) -> Option<BundleResources> {
    let cjs = resources.join("glm/zcode.cjs");
    if !cjs.is_file() || !is_executable_file(exe) {
        return None;
    }
    let builtin = resources.join("config/provider/zcode-builtin.json");
    Some((exe.to_path_buf(), cjs, builtin.is_file().then_some(builtin)))
}

// SemVer orders numeric identifiers before text and releases after prereleases.
// Length first compares arbitrary-size decimal identifiers without overflow.
#[derive(Eq, PartialEq, Ord, PartialOrd)]
enum Identifier<'a> {
    Number(usize, &'a str),
    Text(&'a str),
}

#[derive(Eq, PartialEq, Ord, PartialOrd)]
struct Version<'a> {
    core: [Identifier<'a>; 3],
    release: bool,
    pre: Vec<Identifier<'a>>,
}

fn directory_version(path: &Path) -> Option<Version<'_>> {
    fn identifier(value: &str) -> Option<Identifier<'_>> {
        if value.is_empty()
            || !value
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || c == b'-')
        {
            return None;
        }
        if value.bytes().all(|c| c.is_ascii_digit()) {
            return (value == "0" || !value.starts_with('0'))
                .then_some(Identifier::Number(value.len(), value));
        }
        Some(Identifier::Text(value))
    }

    let name = path.file_name()?.to_str()?;
    let name = name.strip_prefix('v').unwrap_or(name);
    let version = if let Some((version, build)) = name.split_once('+') {
        if !build
            .split('.')
            .all(|id| !id.is_empty() && id.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-'))
        {
            return None;
        }
        version
    } else {
        name
    };
    let mut parts = version.splitn(2, '-');
    let mut core = parts.next()?.split('.');
    let mut number = || match identifier(core.next()?)? {
        n @ Identifier::Number(..) => Some(n),
        _ => None,
    };
    let numbers = [number()?, number()?, number()?];
    if core.next().is_some() {
        return None;
    }
    let pre = match parts.next() {
        Some(s) => s.split('.').map(identifier).collect::<Option<Vec<_>>>()?,
        None => Vec::new(),
    };
    Some(Version {
        core: numbers,
        release: pre.is_empty(),
        pre,
    })
}

fn find_existing_zcode_builtin_json(dir: &Path, max_depth: usize) -> Option<PathBuf> {
    if max_depth == 0 || !dir.is_dir() {
        return None;
    }
    let entries = fs::read_dir(dir).ok()?;
    let mut subdirs = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_file() && path.file_name().and_then(|n| n.to_str()) == Some("zcode-builtin.json")
        {
            return Some(path);
        }
        if path.is_dir() {
            subdirs.push(path);
        }
    }
    subdirs.sort_by(|a, b| {
        directory_version(b)
            .cmp(&directory_version(a))
            .then_with(|| b.cmp(a))
    });
    for sub in subdirs {
        if let Some(found) = find_existing_zcode_builtin_json(&sub, max_depth - 1) {
            return Some(found);
        }
    }
    None
}

/// Expands leading `~/` or `~\` against `home_dir`.
pub fn expand_tilde_with_home(raw: &str, home_dir: &Path) -> PathBuf {
    let trimmed = raw.trim();
    if trimmed == "~" {
        return home_dir.to_path_buf();
    }
    if let Some(rest) = trimmed
        .strip_prefix("~/")
        .or_else(|| trimmed.strip_prefix("~\\"))
    {
        let mut path = home_dir.to_path_buf();
        path.extend(rest.split(['/', '\\']).filter(|part| !part.is_empty()));
        return path;
    }
    PathBuf::from(trimmed)
}

fn expand_tilde_os(raw: &std::ffi::OsStr, home_dir: &Path) -> PathBuf {
    match raw.to_str() {
        Some(s) => expand_tilde_with_home(s, home_dir),
        None => PathBuf::from(raw),
    }
}

fn expand_tilde_path(path: &Path, home_dir: &Path) -> PathBuf {
    match path.to_str() {
        Some(s) => expand_tilde_with_home(s, home_dir),
        None => path.to_path_buf(),
    }
}

/// Checks whether `path` is an existing executable file (unix `+x` or Windows `.exe/.cmd/.bat`).
pub fn is_executable_file(path: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::metadata(path).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
    }
    #[cfg(not(unix))]
    {
        path.is_file()
    }
}

/// Returns `true` if `path` is a `.cmd` or `.bat` batch wrapper.
pub fn is_windows_batch_file(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("cmd") || e.eq_ignore_ascii_case("bat"))
}

/// Returns `true` when `path` is the Electron desktop app binary (`ZCode.exe` or
/// `ZCode.app/.../ZCode`) inside a bundle containing `glm/zcode.cjs`, rather than a
/// standalone CLI executable or `.cmd`/`.bat` wrapper.
pub fn is_bundled_electron_executable(path: &Path) -> bool {
    path.is_file() && resolve_bundle_resources_from_root(path).is_some()
}

fn collect_binaries_in_dirs(dirs: &[PathBuf], names: &[&str]) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut seen = HashSet::new();
    for dir in dirs {
        if dir.as_os_str().is_empty() || !seen.insert(dir.clone()) {
            continue;
        }
        for name in names {
            #[cfg(windows)]
            {
                let has_ext = Path::new(name).extension().is_some();
                if !has_ext {
                    for ext in ["exe", "cmd", "bat", "com"] {
                        let cand = dir.join(format!("{name}.{ext}"));
                        if is_executable_file(&cand) {
                            found.push(cand);
                        }
                    }
                }
            }
            let cand = dir.join(name);
            if is_executable_file(&cand) {
                found.push(cand);
            }
        }
    }
    found
}

/// Searches `dirs` for the first matching executable binary from `names` (Windows extension priority).
pub fn find_binary_in_dirs(dirs: &[PathBuf], names: &[&str]) -> Option<PathBuf> {
    collect_binaries_in_dirs(dirs, names).into_iter().next()
}

/// Validates a ZCode session ID to prevent path/SQL injection or invalid control chars.
pub fn validate_session_id(session_id: &str) -> bool {
    let s = session_id.trim();
    if s.is_empty() || s.len() > 200 {
        return false;
    }
    !s.contains('/')
        && !s.contains('\\')
        && !s.contains("..")
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// Normalize a stored workspace without consulting the host filesystem.
pub fn normalize_workspace_path(path: &str) -> String {
    let path = path.trim().replace('\\', "/");
    let mut raw = path.as_str();
    let device = raw
        .strip_prefix("//?/")
        .or_else(|| raw.strip_prefix("//./"));
    let mut unc = false;
    if let Some(rest) = device {
        raw = rest;
        if rest
            .get(..4)
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case("UNC/"))
        {
            unc = true;
            raw = &rest[4..];
        }
    }
    unc |= raw.starts_with("//") && raw.as_bytes().get(2).is_some_and(|&b| b != b'/');
    let mut normalized = String::from(if unc {
        "//"
    } else if raw.starts_with('/') {
        "/"
    } else {
        ""
    });
    let mut count = 0;
    for component in raw.split('/').filter(|s| !s.is_empty() && *s != ".") {
        if count != 0 {
            normalized.push('/');
        }
        normalized.push_str(component);
        count += 1;
    }
    if (unc && count == 2) || (is_drive_path(raw) && normalized.len() == 2) {
        normalized.push('/');
    }
    normalized
}

fn is_drive_path(path: &str) -> bool {
    matches!(path.as_bytes(), [drive, b':', b'/', ..] if drive.is_ascii_alphabetic())
}

/// Windows drive and UNC paths compare case-insensitively even on Unix hosts.
pub fn workspace_path_key(path: &str) -> String {
    let mut key = normalize_workspace_path(path);
    if is_drive_path(&key) || key.starts_with("//") {
        key.make_ascii_lowercase();
    }
    key
}

/// Standalone forbidden-path check for ZCode relative to `(home_dir, zcode_home)`.
pub fn is_forbidden_path(path: &Path, home_dir: &Path, zcode_home_dir: &Path) -> bool {
    ZCodeLayout::from_roots(home_dir, zcode_home_dir).is_forbidden_path(path)
}

#[cfg(test)]
mod expansion_tests {
    use super::*;

    #[test]
    fn repeated_separators_keep_the_home_prefix() {
        let home = Path::new("home");
        for raw in ["~///cli//bin", r"~\\cli\\bin", r"~/\cli//bin"] {
            assert_eq!(
                expand_tilde_with_home(raw, home),
                home.join("cli").join("bin")
            );
        }
    }
}
