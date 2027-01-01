//! Embedding providers for the standalone memory module.

use flock_sessiongraph::embed::{
    DEFAULT_EMBED_DIM, HashedCharNgramEmbedder, LocalEmbedder, hashed_char_ngram_model_id,
};
use serde::{Deserialize, Serialize};
pub mod catalog;
pub use catalog::{MirrorPreset, ModelCatalog, ModelSpec, Pooling, mirror_presets};
pub mod http;
pub mod model_manager;
pub mod onnx;
pub use model_manager::{DownloadProgress, DownloadRequest, DownloadState, ModelManager};
use std::{fs, io::Write, path::{Path, PathBuf}};
use tempfile::NamedTempFile;

const CONFIG_FILE: &str = "embedding.json";
pub(crate) const MAX_CONFIG_BYTES: u64 = 32 * 1024;

#[derive(Debug, thiserror::Error)]
pub enum EmbedError {
    #[error("invalid embedding configuration: {0}")]
    Invalid(&'static str),
    #[error("unsafe model or credential path")]
    UnsafePath,
    #[error("embedding storage error: {0}")]
    Io(#[from] std::io::Error),
    #[error("invalid embedding vector or dimensions")]
    InvalidVector,
    #[error("embedding ONNX error: {0}")]
    Onnx(&'static str),
    #[error("embedding credential unavailable or invalid")]
    Credentials,
    #[error("refused to send sensitive text to a remote embedding endpoint")]
    SensitiveInput,
    #[error("embedding HTTP error: {0}")]
    Http(&'static str),
    #[error("model file SHA256 mismatch")]
    Checksum,
    #[error("model installation already in progress")]
    Busy,
    #[error("model installation failed: {0}")]
    Download(&'static str),
}

pub type Result<T> = std::result::Result<T, EmbedError>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EmbedPurpose {
    Query,
    Passage,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum EmbeddingProviderKind {
    #[default]
    Hash,
    Onnx,
    Http,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct EmbeddingConfig {
    pub enabled: bool,
    pub provider: EmbeddingProviderKind,
    /// Legacy files without this field keep the original E5 vector space.
    pub bilingual_calibration: bool,
    pub model: String,
    pub revision: String,
    pub dimensions: usize,
    pub minimum_cosine: f64,
    pub context_minimum_cosine: Option<f64>,
    pub endpoint: Option<String>,
    pub mirror_url: Option<String>,
    pub local_model_dir: Option<PathBuf>,
    pub background: bool,
    pub history_workspaces: Vec<String>,
    pub all_history_workspaces: bool,
    pub query_prefix: Option<String>,
    pub passage_prefix: Option<String>,
}

impl Default for EmbeddingConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            provider: EmbeddingProviderKind::Hash,
            bilingual_calibration: false,
            model: hashed_char_ngram_model_id(DEFAULT_EMBED_DIM).into(),
            revision: "v2".into(),
            dimensions: DEFAULT_EMBED_DIM,
            minimum_cosine: 0.5,
            context_minimum_cosine: None,
            endpoint: None,
            mirror_url: None,
            local_model_dir: None,
            background: false,
            history_workspaces: Vec::new(),
            all_history_workspaces: false,
            query_prefix: None,
            passage_prefix: None,
        }
    }
}

// A missing field leaves the setting alone. An explicit JSON null turns it off.
fn nullable<'de, T: Deserialize<'de>, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> std::result::Result<Option<Option<T>>, D::Error> {
    Option::<T>::deserialize(deserializer).map(Some)
}

/// Only the inbound update accepts credentials. It deliberately has no Debug.
#[derive(Default, Deserialize, Serialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct EmbeddingConfigUpdate {
    pub enabled: Option<bool>,
    pub provider: Option<EmbeddingProviderKind>,
    pub bilingual_calibration: Option<bool>,
    pub model: Option<String>,
    pub revision: Option<String>,
    pub dimensions: Option<usize>,
    pub minimum_cosine: Option<f64>,
    #[serde(deserialize_with = "nullable", skip_serializing_if = "Option::is_none")]
    pub context_minimum_cosine: Option<Option<f64>>,
    pub endpoint: Option<String>,
    #[serde(skip_serializing)]
    pub api_key: Option<String>,
    pub clear_api_key: bool,
    pub mirror_url: Option<String>,
    pub local_model_dir: Option<PathBuf>,
    pub background: Option<bool>,
    pub history_workspaces: Option<Vec<String>>,
    pub all_history_workspaces: Option<bool>,
    pub query_prefix: Option<String>,
    pub passage_prefix: Option<String>,
}

impl EmbeddingConfig {
    fn supports_calibration(&self) -> bool {
        self.provider == EmbeddingProviderKind::Onnx && self.model == "multilingual-e5-small"
    }

    pub fn validate(&self) -> Result<()> {
        if self.bilingual_calibration && !self.supports_calibration() {
            return Err(EmbedError::Invalid("bilingual calibration requires ONNX multilingual-e5-small"));
        }
        if self.provider == EmbeddingProviderKind::Http {
            // Provider names such as org/model and model:tag are not filesystem paths.
            if self.model.is_empty() || self.model.len() > 256
                || self.model.chars().any(|c| c.is_control() || c.is_whitespace())
            {
                return Err(EmbedError::Invalid("HTTP model"));
            }
        } else {
            catalog::validate_component(&self.model)?;
        }
        catalog::validate_component(&self.revision)?;
        if !(1..=flock_sessiongraph::embed::MAX_EMBED_DIM).contains(&self.dimensions) {
            return Err(EmbedError::Invalid("dimensions"));
        }
        if !(0.0..=1.0).contains(&self.minimum_cosine)
            || self
                .context_minimum_cosine
                .is_some_and(|v| !(self.minimum_cosine..=1.0).contains(&v))
        {
            return Err(EmbedError::Invalid("cosine thresholds"));
        }
        if [&self.query_prefix, &self.passage_prefix]
            .into_iter()
            .flatten()
            .any(|s| s.len() > 128 || s.contains('\0'))
        {
            return Err(EmbedError::Invalid("prefix"));
        }
        if self
            .history_workspaces
            .iter()
            .any(|w| flock_sessiongraph::vault::project_id(w).is_none() || w.ends_with(['/', '\\']))
        {
            return Err(EmbedError::Invalid(
                "history_workspaces requires exact absolute paths",
            ));
        }
        if let Some(endpoint) = &self.endpoint {
            http::validate_endpoint(endpoint)?;
        } else if self.provider == EmbeddingProviderKind::Http {
            return Err(EmbedError::Invalid("missing endpoint"));
        }
        if let Some(mirror) = &self.mirror_url {
            http::validate_mirror_url(mirror)?;
        }
        if self.local_model_dir.as_ref().is_some_and(|dir| {
            !dir.is_absolute()
                || dir
                    .components()
                    .any(|p| p == std::path::Component::ParentDir)
                || dir.as_os_str().as_encoded_bytes().contains(&0)
        }) {
            return Err(EmbedError::Invalid("local_model_dir"));
        }
        Ok(())
    }

    /// Merge the non-secret fields before making any change to disk.
    pub fn updated(&self, update: &EmbeddingConfigUpdate, catalog: &ModelCatalog) -> Result<Self> {
        let mut next = self.clone();
        next.enabled = update.enabled.unwrap_or(self.enabled);
        next.provider = update.provider.unwrap_or(self.provider);
        let switching = next.provider != self.provider;
        let changing = switching || update.model.as_ref().is_some_and(|s| s != &self.model);
        if changing {
            next.query_prefix = None;
            next.passage_prefix = None;
            next.local_model_dir = None;
            if switching {
                next.endpoint = None;
            }
        }
        if let Some(model) = &update.model {
            next.model = model.clone();
        }
        match next.provider {
            EmbeddingProviderKind::Hash => {
                let dim = update.dimensions.unwrap_or(if switching {
                    DEFAULT_EMBED_DIM
                } else {
                    self.dimensions
                });
                if update.model.is_some()
                    && next.model != hashed_char_ngram_model_id(dim)
                    && next.model != "hash"
                {
                    return Err(EmbedError::Invalid("hash model"));
                }
                next.dimensions = dim;
                next.model = hashed_char_ngram_model_id(dim).into();
                next.revision = "v2".into();
            }
            EmbeddingProviderKind::Onnx => {
                if switching && update.model.is_none() {
                    next.model = "multilingual-e5-small".into();
                }
                let spec = catalog.resolve(&next.model)?;
                if changing {
                    next.dimensions = spec.dimensions;
                    next.revision = spec.revision.clone();
                }
                if update.dimensions.is_some_and(|d| d != spec.dimensions) {
                    return Err(EmbedError::Invalid("catalog dimensions"));
                }
            }
            EmbeddingProviderKind::Http if switching => {
                if update.model.is_none() {
                    return Err(EmbedError::Invalid("missing HTTP model"));
                }
                next.revision = "main".into();
            }
            EmbeddingProviderKind::Http => {}
        }
        if changing {
            next.bilingual_calibration = next.supports_calibration();
        }
        if let Some(enabled) = update.bilingual_calibration {
            next.bilingual_calibration = enabled;
        }
        if next.bilingual_calibration != self.bilingual_calibration {
            next.minimum_cosine = if next.bilingual_calibration { 0.36 } else { 0.5 };
        }
        if let Some(rev) = &update.revision {
            next.revision = rev.clone();
        }
        if let Some(dim) = update.dimensions {
            next.dimensions = dim;
        }
        if let Some(v) = update.minimum_cosine {
            next.minimum_cosine = v;
        }
        if let Some(v) = update.context_minimum_cosine {
            next.context_minimum_cosine = v;
        }
        if let Some(v) = &update.endpoint {
            next.endpoint = (!v.is_empty()).then(|| v.clone());
        }
        if let Some(v) = &update.mirror_url {
            next.mirror_url = (!v.is_empty()).then(|| v.clone());
        }
        if let Some(v) = &update.local_model_dir {
            next.local_model_dir = (!v.as_os_str().is_empty()).then(|| v.clone());
        }
        if let Some(v) = &update.query_prefix {
            next.query_prefix = Some(v.clone());
        }
        if let Some(v) = &update.passage_prefix {
            next.passage_prefix = Some(v.clone());
        }
        if let Some(v) = &update.history_workspaces {
            next.history_workspaces = v.clone();
            next.all_history_workspaces = false;
        }
        if let Some(v) = update.all_history_workspaces {
            next.all_history_workspaces = v;
        }
        if let Some(v) = update.background {
            next.background = v;
        }
        if update.api_key.is_some()
            && (update.clear_api_key || next.provider != EmbeddingProviderKind::Http)
        {
            return Err(EmbedError::Invalid("conflicting credential update"));
        }
        next.normalize_history();
        next.validate()?;
        Ok(next)
    }

    fn normalize_history(&mut self) {
        if self.all_history_workspaces {
            self.history_workspaces.clear();
        } else {
            self.history_workspaces.sort();
            self.history_workspaces.dedup();
        }
    }
}

pub fn load_config(memory_dir: &Path) -> Result<EmbeddingConfig> {
    Ok(load_optional_config(memory_dir)?.unwrap_or_default())
}

pub fn load_optional_config(memory_dir: &Path) -> Result<Option<EmbeddingConfig>> {
    let path = memory_dir.join(CONFIG_FILE);
    flock_sessiongraph::vault::check_vault_path(memory_dir, &path).map_err(|_| EmbedError::UnsafePath)?;
    match fs::symlink_metadata(&path) {
        Ok(meta) if meta.is_file() && meta.len() <= MAX_CONFIG_BYTES => {
            let bytes = fs::read(path)?;
            let mut config: EmbeddingConfig = serde_json::from_slice(&bytes)
                .map_err(|_| EmbedError::Invalid("embedding configuration"))?;
            // Before provider selection existed every endpoint meant an HTTP model.
            // A deliberately selected hash backend still takes precedence.
            if config.endpoint.is_some() && config.provider == EmbeddingProviderKind::Hash {
                let raw: serde_json::Value = serde_json::from_slice(&bytes)
                    .map_err(|_| EmbedError::Invalid("embedding configuration"))?;
                if raw.get("provider").is_none() {
                    config.provider = EmbeddingProviderKind::Http;
                }
            }
            config.normalize_history();
            config.validate()?;
            Ok(Some(config))
        }
        Ok(_) => Err(EmbedError::UnsafePath),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(err.into()),
    }
}

/// Serialize partial updates from the CLI and the sidecar. Stage and verify
/// the entire public document before changing a shared endpoint credential.
pub fn apply_update(home: &Path, memory_dir: &Path, update: &EmbeddingConfigUpdate) -> Result<()> {
    let _writer = crate::lock_settings(memory_dir, ".embedding.lock")?;
    let next = load_config(memory_dir)?.updated(update, &ModelCatalog::default())?;
    let file = stage_config(memory_dir, &next)?;
    http::update_credentials(home, &next, update)?;
    file.persist(memory_dir.join(CONFIG_FILE)).map_err(|err| err.error)?;
    Ok(())
}

pub fn save_config(memory_dir: &Path, config: &EmbeddingConfig) -> Result<()> {
    let _writer = crate::lock_settings(memory_dir, ".embedding.lock")?;
    let file = stage_config(memory_dir, config)?;
    file.persist(memory_dir.join(CONFIG_FILE)).map_err(|err| err.error)?;
    Ok(())
}

fn stage_config(memory_dir: &Path, config: &EmbeddingConfig) -> Result<NamedTempFile> {
    config.validate()?;
    flock_sessiongraph::vault::check_vault_path(memory_dir, &memory_dir.join(CONFIG_FILE))
        .map_err(|_| EmbedError::UnsafePath)?;
    fs::create_dir_all(memory_dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
        let mut builder = fs::DirBuilder::new();
        builder.mode(0o700);
        if !memory_dir.try_exists()? {
            builder.create(memory_dir)?;
        }
        fs::set_permissions(memory_dir, fs::Permissions::from_mode(0o700))?;
    }
    let data = serde_json::to_vec_pretty(config).map_err(|_| EmbedError::Invalid("embedding configuration"))?;
    if data.len() as u64 > MAX_CONFIG_BYTES {
        return Err(EmbedError::Invalid("embedding configuration too large"));
    }
    let mut file = NamedTempFile::new_in(memory_dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        file.as_file().set_permissions(fs::Permissions::from_mode(0o600))?;
    }
    file.write_all(&data)?;
    file.as_file().sync_all()?;
    Ok(file)
}

fn normalize(mut vector: Vec<f32>, dim: usize) -> Result<Vec<f32>> {
    if vector.len() != dim {
        return Err(EmbedError::InvalidVector);
    }
    let norm = vector
        .iter()
        .map(|v| f64::from(*v).powi(2))
        .sum::<f64>()
        .sqrt();
    if !norm.is_finite() || norm == 0.0 {
        return Err(EmbedError::InvalidVector);
    }
    for v in &mut vector {
        *v = (f64::from(*v) / norm) as f32;
    }
    Ok(vector)
}

pub enum EmbedProvider {
    Onnx(onnx::OnnxProvider),
    Http(Box<http::HttpProvider>),
    Hash(HashedCharNgramEmbedder),
}

impl EmbedProvider {
    pub fn model_id(&self) -> &str {
        match self {
            Self::Hash(h) => h.model_id(),
            Self::Http(h) => &h.model,
            Self::Onnx(h) => &h.model,
        }
    }
    pub fn dim(&self) -> usize {
        match self {
            Self::Hash(h) => h.dim(),
            Self::Http(h) => h.dimensions,
            Self::Onnx(h) => h.dimensions,
        }
    }
    pub async fn embed(&self, text: &str, purpose: EmbedPurpose) -> Result<Vec<f32>> {
        self.embed_batch(&[text], purpose)
            .await?
            .pop()
            .ok_or(EmbedError::InvalidVector)
    }

    pub async fn embed_batch(
        &self,
        texts: &[&str],
        purpose: EmbedPurpose,
    ) -> Result<Vec<Vec<f32>>> {
        match self {
            Self::Hash(h) => Ok(texts.iter().map(|text| h.embed(text)).collect()),
            Self::Http(h) => h.embed_batch(texts, purpose).await,
            Self::Onnx(h) => h.embed_batch(texts, purpose).await,
        }
    }
}

pub struct ResolvedProvider {
    pub provider: EmbedProvider,
    pub degraded: bool,
    pub degraded_reason: Option<String>,
}

pub async fn resolve_provider(
    flock_home: &Path,
    config: &EmbeddingConfig,
) -> Result<ResolvedProvider> {
    resolve_with_catalog(flock_home, config, &ModelCatalog::default()).await
}

pub async fn resolve_with_catalog(
    flock_home: &Path,
    config: &EmbeddingConfig,
    catalog: &ModelCatalog,
) -> Result<ResolvedProvider> {
    config.validate()?;
    let hash = || EmbedProvider::Hash(HashedCharNgramEmbedder::with_dim(config.dimensions));
    let mut degraded_reason = None;
    let provider = match config.provider {
        EmbeddingProviderKind::Hash => hash(),
        EmbeddingProviderKind::Http => {
            EmbedProvider::Http(Box::new(http::HttpProvider::new(flock_home, config)?))
        }
        EmbeddingProviderKind::Onnx => {
            let spec = catalog.resolve(&config.model)?;
            if config.dimensions != spec.dimensions {
                return Err(EmbedError::Invalid("catalog dimensions"));
            }
            match onnx::OnnxProvider::load(flock_home, config, spec).await {
                Ok(provider) => EmbedProvider::Onnx(provider),
                Err(err) => {
                    degraded_reason = Some(err.to_string());
                    hash()
                }
            }
        }
    };
    Ok(ResolvedProvider {
        provider,
        degraded: degraded_reason.is_some(),
        degraded_reason,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use flock_sessiongraph::embed::{HashedCharNgramEmbedder, LocalEmbedder};

    #[tokio::test]
    async fn hash_matches_sessiongraph() {
        let home = tempfile::tempdir().unwrap();
        let resolved = resolve_provider(home.path(), &EmbeddingConfig::default())
            .await
            .unwrap();
        let hash = HashedCharNgramEmbedder::new();
        assert!(!resolved.degraded);
        assert_eq!(resolved.provider.model_id(), hash.model_id());
        assert_eq!(resolved.provider.dim(), hash.dim());
        let input = "检索 memory";
        let vector = resolved
            .provider
            .embed(input, EmbedPurpose::Query)
            .await
            .unwrap();
        assert_eq!(vector, hash.embed(input));
    }

    #[test]
    fn partial_updates_preserve_settings_and_select_catalog_defaults() {
        let home = tempfile::tempdir().unwrap();
        let update: EmbeddingConfigUpdate = serde_json::from_str(
            r#"{"provider":"onnx","model":"multilingual-e5-small","background":true}"#,
        )
        .unwrap();
        let config = EmbeddingConfig::default()
            .updated(&update, &ModelCatalog::default())
            .unwrap();
        assert_eq!(config.dimensions, 384);
        assert!(config.background);
        assert_eq!(
            config.revision,
            ModelCatalog::default()
                .resolve(&config.model)
                .unwrap()
                .revision
        );
        let update: EmbeddingConfigUpdate =
            serde_json::from_str(r#"{"minimum_cosine":0.7,"context_minimum_cosine":1.0}"#).unwrap();
        let next = config.updated(&update, &ModelCatalog::default()).unwrap();
        assert_eq!(next.provider, EmbeddingProviderKind::Onnx);
        assert_eq!(next.minimum_cosine, 0.7);
        assert!(next.background);
        assert!(
            serde_json::to_value(&next)
                .unwrap()
                .get("api_key")
                .is_none()
        );
        assert!(
            serde_json::to_value(&update)
                .unwrap()
                .get("api_key")
                .is_none()
        );
        assert!(serde_json::from_str::<EmbeddingConfigUpdate>(r#"{"provider":"other"}"#).is_err());
        let bad: EmbeddingConfigUpdate = serde_json::from_str(r#"{"model":"../bad"}"#).unwrap();
        assert!(config.updated(&bad, &ModelCatalog::default()).is_err());
        for n in [f64::NAN, -0.1, 1.1] {
            assert!(
                EmbeddingConfig {
                    minimum_cosine: n,
                    ..next.clone()
                }
                .validate()
                .is_err()
            );
            assert!(
                EmbeddingConfig {
                    context_minimum_cosine: Some(n),
                    ..next.clone()
                }
                .validate()
                .is_err()
            );
        }
        assert!(
            EmbeddingConfig {
                dimensions: 0,
                ..next.clone()
            }
            .validate()
            .is_err()
        );
        assert!(
            EmbeddingConfig {
                history_workspaces: vec!["relative".into()],
                ..next.clone()
            }
            .validate()
            .is_err()
        );
        assert!(
            EmbeddingConfig {
                history_workspaces: vec![home.path().display().to_string()],
                ..next
            }
            .validate()
            .is_ok()
        );
    }
}
