//! Staged, verified model installation under an explicit Flock home.

use super::{
    EmbedError, Result,
    catalog::{ModelSpec, validate_component},
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{Read, Write},
    path::{Component, Path, PathBuf},
    sync::{Arc, Mutex, MutexGuard},
};

#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum DownloadState {
    #[default]
    Idle,
    Downloading,
    Ready,
    Failed,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct DownloadProgress {
    pub model_id: String,
    pub state: DownloadState,
    pub downloaded_bytes: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub total_bytes: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct DownloadRequest {
    pub model_id: String,
    pub mirror_url: Option<String>,
    #[serde(alias = "local_dir")]
    pub local_model_dir: Option<PathBuf>,
    pub sha256: Option<String>,
}

#[derive(Clone)]
pub struct ModelManager {
    home: PathBuf,
    state: Arc<Mutex<DownloadProgress>>,
}

// No lock is held across file or network I/O. Dropping a cancelled download
// marks it failed and TempDir removes the unpublished files.
struct Install<'a> {
    manager: &'a ModelManager,
    finished: bool,
}

impl Drop for Install<'_> {
    fn drop(&mut self) {
        if !self.finished {
            let mut state = self.manager.lock();
            state.state = DownloadState::Failed;
            state.error = Some("model installation cancelled".into());
        }
    }
}

impl Install<'_> {
    fn finish(mut self, result: Result<PathBuf>) -> Result<PathBuf> {
        let mut state = self.manager.lock();
        self.finished = true;
        match &result {
            Ok(_) => {
                state.state = DownloadState::Ready;
                state.total_bytes = Some(state.downloaded_bytes);
            }
            Err(err) => {
                state.state = DownloadState::Failed;
                state.error = Some(err.to_string());
            }
        }
        result
    }
}

// The caller selects the trusted home or import root. Check each component
// below it before opening files, including broken symlinks.
pub(super) fn check_path(path: &Path, directory: bool) -> Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(meta) if (directory && meta.is_dir()) || (!directory && meta.is_file()) => Ok(true),
        Ok(_) => Err(EmbedError::UnsafePath),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e.into()),
    }
}

pub(super) fn model_dir(home: &Path, id: &str) -> Result<PathBuf> {
    validate_component(id)?;
    let root = home.join("models");
    check_path(&root, true)?;
    let dir = root.join(id);
    check_path(&dir, true)?;
    Ok(dir)
}

pub(super) fn model_file(dir: &Path, name: &str) -> Result<PathBuf> {
    if dir.components().any(|part| part == Component::ParentDir) || !check_path(dir, true)? {
        return Err(EmbedError::UnsafePath);
    }
    let (parent, filename) = match name.strip_prefix("onnx/") {
        Some(filename) => (dir.join("onnx"), filename),
        None => (dir.to_path_buf(), name),
    };
    validate_component(filename)?;
    check_path(&parent, true)?;
    let path = parent.join(filename);
    if !check_path(&path, false)? {
        return Err(EmbedError::Download("missing required file"));
    }
    let n = fs::metadata(&path)?.len();
    check_size(name, n)?;
    Ok(path)
}

fn check_size(name: &str, n: u64) -> Result<()> {
    let max = match name {
        "config.json" => 1024 * 1024,
        "tokenizer.json" => 64 * 1024 * 1024,
        _ => 4 * 1024 * 1024 * 1024u64,
    };
    if n == 0 || n > max {
        return Err(EmbedError::Download("invalid file size"));
    }
    Ok(())
}

pub(super) fn verify(hash: Sha256, expected: Option<&str>) -> Result<()> {
    if let Some(expected) = expected {
        use std::fmt::Write as _;
        let mut actual = String::with_capacity(64);
        for byte in hash.finalize() {
            let _ = write!(actual, "{byte:02x}");
        }
        if !actual.eq_ignore_ascii_case(expected) {
            return Err(EmbedError::Checksum);
        }
    }
    Ok(())
}

impl ModelManager {
    pub fn new(flock_home: impl Into<PathBuf>) -> Self {
        Self {
            home: flock_home.into(),
            state: Arc::default(),
        }
    }

    fn lock(&self) -> MutexGuard<'_, DownloadProgress> {
        self.state.lock().unwrap_or_else(|err| err.into_inner())
    }

    pub fn progress(&self) -> DownloadProgress {
        self.lock().clone()
    }

    fn begin(&self, spec: &ModelSpec) -> Result<Install<'_>> {
        spec.validate()?;
        let mut state = self.lock();
        if state.state == DownloadState::Downloading {
            return Err(EmbedError::Busy);
        }
        *state = DownloadProgress {
            model_id: spec.id.clone(),
            state: DownloadState::Downloading,
            ..Default::default()
        };
        Ok(Install {
            manager: self,
            finished: false,
        })
    }

    fn stage(&self, spec: &ModelSpec) -> Result<tempfile::TempDir> {
        let root = self.home.join("models");
        model_dir(&self.home, &spec.id)?;
        fs::create_dir_all(&root)?;
        check_path(&root, true)?;
        let stage = tempfile::Builder::new()
            .prefix(".install-")
            .suffix(".part")
            .tempdir_in(root)?;
        if spec.model_file.starts_with("onnx/") {
            fs::create_dir(stage.path().join("onnx"))?;
        }
        Ok(stage)
    }

    fn publish(&self, spec: &ModelSpec, stage: tempfile::TempDir) -> Result<PathBuf> {
        let dest = model_dir(&self.home, &spec.id)?;
        // Never destroy a previously installed model or unrelated user files.
        if dest.try_exists()? {
            return Err(EmbedError::Download("model already exists"));
        }
        fs::rename(stage.path(), &dest)?;
        Ok(dest)
    }

    pub fn import_local_dir(&self, spec: &ModelSpec, source: &Path) -> Result<PathBuf> {
        let install = self.begin(spec)?;
        let result = self.copy_files(spec, source);
        install.finish(result)
    }

    fn copy_files(&self, spec: &ModelSpec, source: &Path) -> Result<PathBuf> {
        let stage = self.stage(spec)?;
        let mut buf = vec![0; 128 * 1024];
        for (name, expected) in spec.files() {
            let mut input = fs::File::open(model_file(source, name)?)?;
            let mut output = fs::File::create_new(stage.path().join(name))?;
            let mut hash = Sha256::new();
            let mut size = 0;
            loop {
                let n = input.read(&mut buf)?;
                if n == 0 {
                    break;
                }
                size += n as u64;
                check_size(name, size)?;
                output.write_all(&buf[..n])?;
                hash.update(&buf[..n]);
                self.lock().downloaded_bytes += n as u64;
            }
            check_size(name, size)?;
            verify(hash, expected)?;
            output.sync_all()?;
        }
        self.publish(spec, stage)
    }

    pub fn delete_model(&self, id: &str) -> Result<()> {
        let mut state = self.lock();
        if state.state == DownloadState::Downloading {
            return Err(EmbedError::Busy);
        }
        let dir = model_dir(&self.home, id)?;
        if dir.try_exists()? {
            fs::remove_dir_all(dir)?;
        }
        if state.model_id == id {
            *state = DownloadProgress::default();
        }
        Ok(())
    }

    pub fn populate_installed(&self, models: &mut [ModelSpec]) -> Result<()> {
        for spec in models {
            spec.validate()?;
            let dir = model_dir(&self.home, &spec.id)?;
            spec.installed = spec
                .files()
                .iter()
                .all(|(name, _)| model_file(&dir, name).is_ok());
            spec.local_path = spec.installed.then_some(dir);
        }
        Ok(())
    }

    pub fn list_installed(&self, models: &[ModelSpec]) -> Result<Vec<String>> {
        let mut models = models.to_vec();
        self.populate_installed(&mut models)?;
        Ok(models
            .into_iter()
            .filter(|m| m.installed)
            .map(|m| m.id)
            .collect())
    }
}

impl ModelManager {
    pub async fn install(
        &self,
        catalog: &super::catalog::ModelCatalog,
        request: &DownloadRequest,
    ) -> Result<PathBuf> {
        let mut spec = catalog.resolve(&request.model_id)?.clone();
        if let Some(expected) = &request.sha256 {
            if spec
                .sha256
                .as_ref()
                .is_some_and(|d| !d.eq_ignore_ascii_case(expected))
            {
                return Err(EmbedError::Checksum);
            }
            spec.sha256 = Some(expected.clone());
        }
        if let Some(source) = request.local_model_dir.clone() {
            if let Some(mirror) = &request.mirror_url {
                super::http::validate_mirror_url(mirror)?;
            }
            let manager = self.clone();
            tokio::task::spawn_blocking(move || manager.import_local_dir(&spec, &source))
                .await
                .map_err(|_| EmbedError::Download("import worker failed"))?
        } else {
            self.download(&spec, request.mirror_url.as_deref()).await
        }
    }

    pub async fn download(&self, spec: &ModelSpec, mirror_url: Option<&str>) -> Result<PathBuf> {
        let install = self.begin(spec)?;
        let result = self.fetch_files(spec, mirror_url).await;
        install.finish(result)
    }

    async fn fetch_files(&self, spec: &ModelSpec, mirror_url: Option<&str>) -> Result<PathBuf> {
        use super::{
            catalog::HUGGING_FACE,
            http::{client_builder, validate_mirror_url},
        };
        use std::time::Duration;
        use tokio::io::AsyncWriteExt;
        let base = validate_mirror_url(mirror_url.unwrap_or(HUGGING_FACE))?;
        let mut builder = client_builder()
            .timeout(Duration::from_secs(1800))
            .read_timeout(Duration::from_secs(60));
        // The two presets use a first-party resolve cache or signed LFS/Xet URLs.
        // Never follow redirects from arbitrary mirrors.
        if matches!(
            base.as_str(),
            "https://huggingface.co/" | "https://hf-mirror.com/"
        ) {
            builder = builder.redirect(reqwest::redirect::Policy::custom(|attempt| {
                let url = attempt.url();
                if attempt.previous().len() <= 4
                    && url.scheme() == "https"
                    && url.port().is_none()
                    && url.username().is_empty()
                    && url.password().is_none()
                    && url.fragment().is_none()
                    && matches!(
                        url.host_str(),
                        Some(
                            "huggingface.co"
                                | "hf-mirror.com"
                                | "cdn-lfs.huggingface.co"
                                | "cdn-lfs.hf.co"
                                | "cdn-lfs-us-1.hf.co"
                                | "cdn-lfs-eu-1.hf.co"
                                | "cas-bridge.xethub.hf.co"
                        )
                    )
                {
                    attempt.follow()
                } else {
                    attempt.stop()
                }
            }));
        }
        let client = builder
            .build()
            .map_err(|_| EmbedError::Download("client initialization"))?;
        let stage = self.stage(spec)?;
        for (name, expected) in spec.files() {
            let url = format!(
                "{}/{}/resolve/{}/{}",
                base.as_str().trim_end_matches('/'),
                spec.repo_id,
                spec.revision,
                name
            );
            let mut response = client
                .get(url)
                .send()
                .await
                .map_err(|_| EmbedError::Download("request failed"))?;
            if response.status() != reqwest::StatusCode::OK {
                return Err(EmbedError::Download("unexpected HTTP status or redirect"));
            }
            let length = response.content_length();
            if let Some(n) = length {
                check_size(name, n)?;
            }
            let path = stage.path().join(name);
            let part = stage.path().join(format!("{name}.part"));
            let mut output = tokio::fs::File::create_new(&part).await?;
            let mut hash = Sha256::new();
            let mut size = 0;
            while let Some(bytes) = response
                .chunk()
                .await
                .map_err(|_| EmbedError::Download("incomplete transfer"))?
            {
                size += bytes.len() as u64;
                check_size(name, size)?;
                hash.update(&bytes);
                output.write_all(&bytes).await?;
                self.lock().downloaded_bytes += bytes.len() as u64;
            }
            check_size(name, size)?;
            if length.is_some_and(|n| n != size) {
                return Err(EmbedError::Download("incomplete transfer"));
            }
            verify(hash, expected)?;
            output.flush().await?;
            output.sync_all().await?;
            drop(output);
            fs::rename(part, path)?;
        }
        self.publish(spec, stage)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::embed::catalog::{ModelCatalog, Pooling};

    #[test]
    fn download_request_accepts_both_local_directory_names() {
        let source = tempfile::tempdir().unwrap();
        for field in ["local_dir", "local_model_dir"] {
            let request: DownloadRequest = serde_json::from_value(serde_json::json!({
                "model_id":"tiny", (field):source.path()
            }))
            .unwrap();
            assert_eq!(request.local_model_dir.as_deref(), Some(source.path()));
        }
    }

    #[tokio::test]
    async fn download_rejects_insecure_mirror_before_transfer() {
        let home = tempfile::tempdir().unwrap();
        let manager = ModelManager::new(home.path());
        let (source, spec) = fixture();
        let mut catalog = ModelCatalog::default();
        catalog.register(spec).unwrap();
        for dir in [None, Some(source.path().to_owned())] {
            let request = DownloadRequest {
                model_id: "tiny".into(),
                mirror_url: Some("http://remote.example".into()),
                local_model_dir: dir,
                sha256: None,
            };
            assert!(matches!(
                manager.install(&catalog, &request).await,
                Err(EmbedError::Invalid(_))
            ));
            assert_eq!(manager.progress().downloaded_bytes, 0);
        }
    }

    #[tokio::test]
    async fn delete_is_busy_until_the_pending_download_is_cancelled() {
        let home = tempfile::tempdir().unwrap();
        let manager = ModelManager::new(home.path());
        let (_, spec) = fixture();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        {
            let download = manager.download(&spec, Some(&base));
            tokio::pin!(download);
            let _connection = tokio::select! {
                result=&mut download=>panic!("download unexpectedly completed: {result:?}"),
                connection=listener.accept()=>connection.unwrap(),
            };
            assert_eq!(manager.progress().state, DownloadState::Downloading);
            assert!(matches!(
                manager.clone().delete_model("tiny"),
                Err(EmbedError::Busy)
            ));
        }
        assert_eq!(manager.progress().state, DownloadState::Failed);
        manager.delete_model("tiny").unwrap();
        assert_eq!(manager.progress().state, DownloadState::Idle);
        assert_eq!(fs::read_dir(home.path().join("models")).unwrap().count(), 0);
    }

    fn fixture() -> (tempfile::TempDir, ModelSpec) {
        let dir = tempfile::tempdir().unwrap();
        let spec = ModelSpec::custom("tiny", "local/tiny", 2, Pooling::Mean);
        for (name, _) in spec.files() {
            fs::write(dir.path().join(name), b"{}").unwrap();
        }
        (dir, spec)
    }

    #[test]
    fn import_is_atomic_and_delete_is_scoped() {
        let home = tempfile::tempdir().unwrap();
        let manager = ModelManager::new(home.path());
        let (source, mut spec) = fixture();
        let path = manager.import_local_dir(&spec, source.path()).unwrap();
        assert_eq!(path, home.path().join("models/tiny"));
        assert_eq!(manager.progress().state, DownloadState::Ready);
        assert_eq!(
            manager.list_installed(std::slice::from_ref(&spec)).unwrap(),
            vec!["tiny"]
        );
        fs::write(source.path().join("model.onnx"), b"changed").unwrap();
        spec.sha256 =
            Some("44136fa355b3678a1146ad16f7e8649e94fb4fc21fe77e8310c060f61caaff8a".into());
        assert!(matches!(
            manager.import_local_dir(&spec, source.path()),
            Err(EmbedError::Checksum)
        ));
        assert_eq!(fs::read(path.join("model.onnx")).unwrap(), b"{}");
        assert_eq!(manager.progress().state, DownloadState::Failed);
        assert_eq!(fs::read_dir(home.path().join("models")).unwrap().count(), 1);
        fs::remove_file(source.path().join("tokenizer.json")).unwrap();
        spec.sha256 = None;
        assert!(manager.import_local_dir(&spec, source.path()).is_err());
        manager.delete_model("tiny").unwrap();
        assert!(source.path().is_dir());
        assert!(!path.exists());
    }

    #[test]
    fn rejects_path_traversal_and_unsafe_manifests() {
        let home = tempfile::tempdir().unwrap();
        let manager = ModelManager::new(home.path());
        let (source, mut spec) = fixture();
        for bad in [
            "", ".", "..", "a..b", "a/b", "/tmp", "a\\b", "a\0b", "a\nb", "a:b", "%2e%2e",
        ] {
            assert!(manager.delete_model(bad).is_err());
            spec.model_file = format!("onnx/{bad}.onnx");
            assert!(spec.validate().is_err());
        }
        spec.model_file = "model.onnx".into();
        spec.revision = "../escape".into();
        assert!(manager.import_local_dir(&spec, source.path()).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn rejects_symlinked_models_and_sources() {
        use std::os::unix::fs::symlink;
        let home = tempfile::tempdir().unwrap();
        let manager = ModelManager::new(home.path());
        let (source, mut spec) = fixture();
        let outside = tempfile::tempdir().unwrap();
        symlink(source.path(), home.path().join("models")).unwrap();
        assert!(manager.import_local_dir(&spec, source.path()).is_err());
        fs::remove_file(home.path().join("models")).unwrap();
        symlink(outside.path(), source.path().join("onnx")).unwrap();
        spec.model_file = "onnx/model.onnx".into();
        assert!(manager.import_local_dir(&spec, source.path()).is_err());
        symlink(source.path(), home.path().join("models/tiny")).unwrap();
        assert!(manager.delete_model("tiny").is_err());
        assert!(source.path().join("model.onnx").is_file());
    }

    #[tokio::test]
    async fn download_checks_hash_and_redirects_before_publish() {
        use axum::{Router, response::Redirect, routing::get};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let app = Router::new()
            .route("/local/tiny/resolve/main/{name}", get(|| async { "{}" }))
            .fallback(get(|| async {
                Redirect::temporary("/local/tiny/resolve/main/model.onnx")
            }));
        let server = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        let home = tempfile::tempdir().unwrap();
        let manager = ModelManager::new(home.path());
        let (_, mut spec) = fixture();
        assert_eq!(manager.progress().state, DownloadState::Idle);
        spec.sha256 = Some("0".repeat(64));
        assert!(matches!(
            manager.download(&spec, Some(&base)).await,
            Err(EmbedError::Checksum)
        ));
        assert_eq!(manager.progress().state, DownloadState::Failed);
        spec.sha256 =
            Some("44136fa355b3678a1146ad16f7e8649e94fb4fc21fe77e8310c060f61caaff8a".into());
        spec.revision = "old".into();
        assert!(manager.download(&spec, Some(&base)).await.is_err());
        assert_eq!(fs::read_dir(home.path().join("models")).unwrap().count(), 0);
        spec.revision = "main".into();
        let dir = manager.download(&spec, Some(&base)).await.unwrap();
        assert_eq!(manager.progress().downloaded_bytes, 6);
        assert_eq!(manager.progress().total_bytes, Some(6));
        assert_eq!(fs::read(dir.join("model.onnx")).unwrap(), b"{}");
        server.abort();
    }
}
