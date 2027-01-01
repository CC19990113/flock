use super::RefinerError;
use flock_sessiongraph::vault::check_vault_path;
use reqwest::Url;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::{
    fs,
    io::{ErrorKind, Read, Write},
    path::Path,
    sync::Mutex,
};
use tempfile::NamedTempFile;

const CONFIG: &str = "refiner.json";
const MAX_CONFIG: u64 = 16 * 1024;
const CREDENTIALS: &str = ".credentials.json";
const MAX_CREDENTIALS: u64 = 64 * 1024;
const NAMESPACE: &str = "refiner";
const KEY: &str = "api_key";
const KEY_ENDPOINT: &str = "endpoint";
const LEGACY_KEY: &str = "refiner_api_key";
const LEGACY_KEY_ENDPOINT: &str = "refiner_endpoint";
const DEFAULT_TIMEOUT: u64 = 30;
type Credentials = Map<String, Value>;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RefinerMode {
    #[default]
    Off,
    LocalModel,
    FlockAgent,
}

/// All operations are opt-in, even after selecting a backend.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct RefinerFeatures {
    pub learn: bool,
    pub summarize: bool,
    pub conflicts: bool,
    pub consolidate: bool,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct LocalModelConfig {
    pub endpoint: String,
    pub model: String,
    pub timeout_secs: u64,
}

impl Default for LocalModelConfig {
    fn default() -> Self {
        Self {
            endpoint: String::new(),
            model: String::new(),
            timeout_secs: DEFAULT_TIMEOUT,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct FlockAgentConfig {
    pub peer_id: String,
    pub timeout_secs: u64,
}

impl Default for FlockAgentConfig {
    fn default() -> Self {
        Self {
            peer_id: String::new(),
            timeout_secs: DEFAULT_TIMEOUT,
        }
    }
}

#[derive(Debug, Serialize, Deserialize)]
pub struct AvailablePeer {
    pub id: String,
    pub display_name: String,
    pub online: bool,
}

#[derive(Debug, Serialize)]
pub struct LocalModelView {
    pub endpoint: String,
    pub model: String,
    pub timeout_secs: u64,
    pub has_api_key: bool,
    pub api_key_hint: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct RefinerConfigView {
    pub mode: RefinerMode,
    pub features: RefinerFeatures,
    pub local_model: LocalModelView,
    pub flock_agent: FlockAgentConfig,
    pub available_peers: Vec<AvailablePeer>,
}

/// Full replacement of non-sensitive settings. Omit the top-level key to
/// retain it for its original endpoint. Clearing takes precedence over setting.
#[derive(Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct RefinerConfigUpdate {
    pub mode: RefinerMode,
    pub features: RefinerFeatures,
    pub local_model: LocalModelConfig,
    pub flock_agent: FlockAgentConfig,
    pub api_key: Option<String>,
    pub clear_api_key: bool,
}

impl std::fmt::Debug for RefinerConfigUpdate {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RefinerConfigUpdate")
            .field("mode", &self.mode)
            .field("features", &self.features)
            .finish_non_exhaustive()
    }
}

#[derive(Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(super) struct Config {
    pub mode: RefinerMode,
    pub features: RefinerFeatures,
    pub local_model: LocalModelConfig,
    pub flock_agent: FlockAgentConfig,
}

impl Config {
    pub(super) fn load(root: &Path) -> Result<Self, RefinerError> {
        let Some(bytes) = read_file(root, CONFIG, MAX_CONFIG)? else {
            return Ok(Self::default());
        };
        // Serde also accepts structs encoded as positional arrays. Require
        // named objects, then decode from the original bytes to catch duplicates.
        let fields: Map<String, Value> =
            serde_json::from_slice(&bytes).map_err(|_| RefinerError::InvalidConfig)?;
        if fields.get("mode").is_some_and(|v| !v.is_string())
            || ["features", "local_model", "flock_agent"]
                .iter()
                .any(|key| fields.get(*key).is_some_and(|v| !v.is_object()))
        {
            return Err(RefinerError::InvalidConfig);
        }
        let config: Self =
            serde_json::from_slice(&bytes).map_err(|_| RefinerError::InvalidConfig)?;
        config.validate()?;
        Ok(config)
    }

    fn validate(&self) -> Result<(), RefinerError> {
        let local = &self.local_model;
        if !(1..=120).contains(&local.timeout_secs) {
            return Err(RefinerError::InvalidConfig);
        }
        if self.mode == RefinerMode::LocalModel
            || !local.endpoint.is_empty()
            || !local.model.is_empty()
        {
            local.url()?;
            if local.model.trim().is_empty()
                || local.model.len() > 256
                || local.model.contains(char::is_control)
            {
                return Err(RefinerError::InvalidConfig);
            }
        }
        let agent = &self.flock_agent;
        if !(1..=120).contains(&agent.timeout_secs)
            || ((self.mode == RefinerMode::FlockAgent || !agent.peer_id.is_empty())
                && !valid_peer(&agent.peer_id))
        {
            return Err(RefinerError::InvalidConfig);
        }
        Ok(())
    }

    pub(super) fn view(self, key: Option<&str>) -> RefinerConfigView {
        RefinerConfigView {
            mode: self.mode,
            features: self.features,
            local_model: LocalModelView {
                endpoint: self.local_model.endpoint,
                model: self.local_model.model,
                timeout_secs: self.local_model.timeout_secs,
                has_api_key: key.is_some(),
                api_key_hint: key.map(|k| {
                    // Keys are validated as printable ASCII before use.
                    if k.len() < 8 {
                        "••••".to_owned()
                    } else {
                        format!("••••{}", &k[k.len() - 4..])
                    }
                }),
            },
            flock_agent: self.flock_agent,
            available_peers: Vec::new(),
        }
    }
}

fn checked_file_exists(root: &Path, path: &Path, limit: u64) -> Result<bool, RefinerError> {
    check_vault_path(root, path).map_err(|_| RefinerError::Storage)?;
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_file() && meta.len() <= limit => Ok(true),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(false),
        _ => Err(RefinerError::Storage),
    }
}

fn read_file(root: &Path, name: &str, limit: u64) -> Result<Option<Vec<u8>>, RefinerError> {
    let path = root.join(name);
    if !checked_file_exists(root, &path, limit)? {
        return Ok(None);
    }
    let mut data = Vec::new();
    fs::File::open(path)
        .and_then(|f| f.take(limit + 1).read_to_end(&mut data))
        .map_err(|_| RefinerError::Storage)?;
    if data.len() as u64 > limit {
        return Err(RefinerError::Storage);
    }
    Ok(Some(data))
}

fn read_credentials(memory_dir: &Path) -> Result<Credentials, RefinerError> {
    match read_file(memory_dir, CREDENTIALS, MAX_CREDENTIALS)? {
        Some(bytes) => serde_json::from_slice(&bytes).map_err(|_| RefinerError::Storage),
        None => Ok(Credentials::new()),
    }
}

pub(super) fn valid_id(value: &str) -> bool {
    !matches!(value, "" | "." | "..")
        && value.len() <= 128
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._:-".contains(&b))
}

pub(super) fn valid_peer(value: &str) -> bool {
    valid_id(value) && !value.eq_ignore_ascii_case("human") && !value.eq_ignore_ascii_case("all")
}

impl LocalModelConfig {
    pub(super) fn url(&self) -> Result<Url, RefinerError> {
        endpoint(&self.endpoint, "/v1/chat/completions")
    }
}

/// The empty path selects the daemon, which must be HTTP on literal loopback.
/// Check raw authority and path too: URL parsing normalizes integer IPs, empty
/// userinfo and dot segments before the parsed fields become available.
pub(super) fn endpoint(raw: &str, path: &str) -> Result<Url, RefinerError> {
    use RefinerError::InvalidConfig;
    if raw.len() > 2048
        || raw.contains(['@', '\\', '?', '#', '%'])
        || raw.contains(|c: char| c.is_control() || c.is_whitespace())
    {
        return Err(InvalidConfig);
    }
    let (scheme, rest) = raw.split_once("://").ok_or(InvalidConfig)?;
    let authority = if path.is_empty() {
        rest.strip_suffix('/').unwrap_or(rest)
    } else {
        rest.strip_suffix(path).ok_or(InvalidConfig)?
    };
    if authority.is_empty() || authority.contains('/') || authority.ends_with(':') {
        return Err(InvalidConfig);
    }
    let url = Url::parse(raw).map_err(|_| InvalidConfig)?;
    let host = url.host_str().ok_or(InvalidConfig)?;
    if url.port() == Some(0)
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
        || url.path() != if path.is_empty() { "/" } else { path }
    {
        return Err(InvalidConfig);
    }
    match scheme {
        "http"
            if matches!(host, "127.0.0.1" | "[::1]" | "localhost")
                && (authority == host
                    || authority
                        .strip_prefix(host)
                        .is_some_and(|s| s.starts_with(':'))) =>
        {
            Ok(url)
        }
        "https" if !path.is_empty() => Ok(url),
        _ => Err(InvalidConfig),
    }
}

fn checked_key(value: &str) -> Result<&str, RefinerError> {
    if (1..=4096).contains(&value.len()) && value.bytes().all(|b| b.is_ascii_graphic()) {
        Ok(value)
    } else {
        Err(RefinerError::InvalidConfig)
    }
}

impl LocalModelConfig {
    fn matching_key<'a>(
        &self,
        credentials: &'a Credentials,
    ) -> Result<Option<&'a str>, RefinerError> {
        // A vault config edit must never forward the old credential to another host.
        // Endpoint and key must come from the same generation of the file.
        let (endpoint, key) = match credentials.get(NAMESPACE) {
            Some(namespace) => {
                let fields = namespace.as_object().ok_or(RefinerError::Storage)?;
                (fields.get(KEY_ENDPOINT), fields.get(KEY))
            }
            None => (
                credentials.get(LEGACY_KEY_ENDPOINT),
                credentials.get(LEGACY_KEY),
            ),
        };
        if endpoint.and_then(Value::as_str) != Some(self.endpoint.as_str()) {
            return Ok(None);
        }
        key.map(|value| checked_key(value.as_str().ok_or(RefinerError::InvalidConfig)?))
            .transpose()
    }

    pub(super) fn api_key(&self, memory_dir: &Path) -> Result<Option<String>, RefinerError> {
        let credentials = read_credentials(memory_dir)?;
        Ok(self.matching_key(&credentials)?.map(str::to_owned))
    }
}

// NamedTempFile removes the staged file on drop if any step before persist fails.
fn stage_json(
    root: &Path,
    name: &str,
    limit: u64,
    value: &impl Serialize,
) -> Result<NamedTempFile, RefinerError> {
    let path = root.join(name);
    let data = serde_json::to_vec_pretty(value).map_err(|_| RefinerError::InvalidConfig)?;
    if data.len() as u64 > limit {
        return Err(RefinerError::Storage);
    }
    check_vault_path(root, &path).map_err(|_| RefinerError::Storage)?;
    fs::create_dir_all(root).map_err(|_| RefinerError::Storage)?;
    checked_file_exists(root, &path, limit)?;
    #[cfg_attr(not(unix), allow(unused_mut))]
    let mut builder = tempfile::Builder::new();
    #[cfg(unix)]
    builder.permissions(std::os::unix::fs::PermissionsExt::from_mode(0o600));
    let mut file = builder
        .tempfile_in(root)
        .map_err(|_| RefinerError::Storage)?;
    #[cfg(unix)]
    file.as_file()
        .set_permissions(std::os::unix::fs::PermissionsExt::from_mode(0o600))
        .map_err(|_| RefinerError::Storage)?;
    file.write_all(&data)
        .and_then(|_| file.as_file().sync_all())
        .map_err(|_| RefinerError::Storage)?;
    Ok(file)
}

pub(super) fn save(
    root: &Path,
    memory_dir: &Path,
    update: RefinerConfigUpdate,
) -> Result<RefinerConfigView, RefinerError> {
    // Serialize read-modify-write across refiner instances, never across awaits.
    static WRITERS: Mutex<()> = Mutex::new(());
    let _guard = WRITERS.lock().map_err(|_| RefinerError::Storage)?;
    let config = Config {
        mode: update.mode,
        features: update.features,
        local_model: update.local_model,
        flock_agent: update.flock_agent,
    };
    config.validate()?;
    let new_key = update
        .api_key
        .as_deref()
        .map(str::trim)
        .filter(|k| !k.is_empty());
    let absent_clear = update.clear_api_key
        && !checked_file_exists(memory_dir, &memory_dir.join(CREDENTIALS), MAX_CREDENTIALS)?;
    let _credentials_lock = if !absent_clear && (update.clear_api_key || new_key.is_some()) {
        Some(crate::lock_credentials(memory_dir).map_err(|_| RefinerError::Storage)?)
    } else {
        None
    };
    let mut credentials = if absent_clear {
        Credentials::new()
    } else {
        read_credentials(memory_dir)?
    };
    let changed = if update.clear_api_key {
        let mut removed = false;
        if let Some(namespace) = credentials
            .get_mut(NAMESPACE)
            .and_then(Value::as_object_mut)
        {
            removed |= namespace.remove(KEY).is_some();
            removed |= namespace.remove(KEY_ENDPOINT).is_some();
            if namespace.is_empty() {
                credentials.remove(NAMESPACE);
            }
        }
        removed |= credentials.remove(LEGACY_KEY).is_some();
        removed |= credentials.remove(LEGACY_KEY_ENDPOINT).is_some();
        removed
    } else if let Some(key) = new_key {
        config.local_model.url()?;
        let namespace = credentials
            .entry(NAMESPACE)
            .or_insert_with(|| Value::Object(Map::new()))
            .as_object_mut()
            .ok_or(RefinerError::Storage)?;
        namespace.insert(KEY.into(), Value::String(checked_key(key)?.into()));
        namespace.insert(
            KEY_ENDPOINT.into(),
            Value::String(config.local_model.endpoint.clone()),
        );
        credentials.remove(LEGACY_KEY);
        credentials.remove(LEGACY_KEY_ENDPOINT);
        true
    } else {
        false
    };
    let key = config.local_model.matching_key(&credentials)?;
    let settings = stage_json(root, CONFIG, MAX_CONFIG, &config)?;
    if changed {
        stage_json(memory_dir, CREDENTIALS, MAX_CREDENTIALS, &credentials)?
            .persist(memory_dir.join(CREDENTIALS))
            .map_err(|_| RefinerError::Storage)?;
    }
    settings
        .persist(root.join(CONFIG))
        .map_err(|_| RefinerError::Storage)?;
    Ok(config.view(key))
}
