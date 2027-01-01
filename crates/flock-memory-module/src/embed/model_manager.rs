//! Staged, verified model installation under an explicit Flock home.

use super::{
    EmbedError, Result,
    catalog::{ModelSpec, validate_component},
};
use reqwest::Url;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{Read, Write},
    net::IpAddr,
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
struct Install {
    manager: ModelManager,
    finished: bool,
}

impl Drop for Install {
    fn drop(&mut self) {
        if !self.finished {
            let mut state = self.manager.lock();
            state.state = DownloadState::Failed;
            state.error = Some("model installation cancelled".into());
        }
    }
}

impl Install {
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
    checked_file(dir, name).map(|(path, _)| path)
}

pub(super) fn checked_file(dir: &Path, name: &str) -> Result<(PathBuf, fs::Metadata)> {
    if dir.components().any(|part| part == Component::ParentDir) || !check_path(dir, true)? {
        return Err(EmbedError::UnsafePath);
    }
    let (parent, filename) = match name.strip_prefix("onnx/") {
        Some(filename) => (dir.join("onnx"), filename),
        None => (dir.to_path_buf(), name),
    };
    validate_component(filename)?;
    if parent != dir {
        check_path(&parent, true)?;
    }
    let path = parent.join(filename);
    let metadata = match fs::symlink_metadata(&path) {
        Ok(meta) if meta.is_file() => meta,
        Ok(_) => return Err(EmbedError::UnsafePath),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return Err(EmbedError::Download("missing required file"));
        }
        Err(err) => return Err(err.into()),
    };
    check_size(name, metadata.len())?;
    Ok((path, metadata))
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

fn download_client_builder() -> reqwest::ClientBuilder {
    // Model downloads must honor the process proxy environment. Embedding and
    // refiner clients keep using their separate no-proxy builder.
    reqwest::Client::builder()
}

fn domain_or_subdomain(host: &str, domain: &str) -> bool {
    if host.ends_with('.') {
        return false;
    }
    let host = host.to_ascii_lowercase();
    let domain = domain.to_ascii_lowercase();
    host == domain
        || (host.len() > domain.len()
            && host.ends_with(&domain)
            && host.as_bytes()[host.len() - domain.len() - 1] == b'.')
}

fn restricted_host(host: &str) -> bool {
    if host.eq_ignore_ascii_case("localhost") {
        return true;
    }
    let host = host
        .strip_prefix('[')
        .and_then(|host| host.strip_suffix(']'))
        .unwrap_or(host);
    let Ok(ip) = host.parse::<IpAddr>() else {
        return false;
    };
    match ip {
        IpAddr::V4(ip) => {
            ip.is_loopback() || ip.is_private() || ip.is_link_local() || ip.is_unspecified()
        }
        IpAddr::V6(ip) => {
            ip.is_loopback()
                || ip.is_unique_local()
                || ip.is_unicast_link_local()
                || ip.is_unspecified()
                || ip.to_ipv4_mapped().is_some_and(|ip| {
                    ip.is_loopback() || ip.is_private() || ip.is_link_local() || ip.is_unspecified()
                })
        }
    }
}

fn redirect_host_allowed(target: &Url, base: &Url) -> bool {
    let Some(host) = target.host_str() else {
        return false;
    };
    if restricted_host(host) {
        return false;
    }
    let base_host = base.host_str().unwrap_or_default();
    domain_or_subdomain(host, "huggingface.co")
        || domain_or_subdomain(host, "hf-mirror.com")
        || domain_or_subdomain(host, "hf.co")
        || domain_or_subdomain(host, "cdn.hf.co")
        || (!base_host.is_empty() && domain_or_subdomain(host, base_host))
}

fn redirect_allowed(target: &Url, base: &Url, hops: usize) -> bool {
    target.scheme() == "https"
        && matches!(target.port(), None | Some(443))
        && target.username().is_empty()
        && target.password().is_none()
        && target.fragment().is_none()
        && hops <= 6
        && redirect_host_allowed(target, base)
}

pub(super) fn verify(hash: Sha256, expected: Option<&str>) -> Result<[u8; 32]> {
    let digest: [u8; 32] = hash.finalize().into();
    if let Some(expected) = expected {
        use std::fmt::Write as _;
        let mut actual = String::with_capacity(64);
        for byte in digest {
            let _ = write!(actual, "{byte:02x}");
        }
        if !actual.eq_ignore_ascii_case(expected) {
            return Err(EmbedError::Checksum);
        }
    }
    Ok(digest)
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

    fn begin(&self, spec: &ModelSpec) -> Result<Install> {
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
            manager: self.clone(),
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
        super::onnx::invalidate(&dest);
        Ok(dest)
    }

    pub fn import_local_dir(&self, spec: &ModelSpec, source: &Path) -> Result<PathBuf> {
        let install = self.begin(spec)?;
        let result = self.copy_files(spec, source);
        install.finish(result)
    }

    fn copy_files(&self, spec: &ModelSpec, source: &Path) -> Result<PathBuf> {
        let mut total = 0;
        for (name, _) in spec.files() {
            total += checked_file(source, name)?.1.len();
        }
        self.lock().total_bytes = Some(total);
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
            fs::remove_dir_all(&dir)?;
        }
        if state.model_id == id {
            *state = DownloadProgress::default();
        }
        drop(state);
        super::onnx::invalidate(&dir);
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
    fn prepare(
        &self,
        catalog: &super::catalog::ModelCatalog,
        request: &DownloadRequest,
    ) -> Result<(ModelSpec, Install)> {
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
        if let Some(mirror) = &request.mirror_url {
            super::http::validate_mirror_url(mirror)?;
        }
        let install = self.begin(&spec)?;
        Ok((spec, install))
    }

    /// Atomically reserve the slot before spawning so the HTTP response cannot
    /// report a previous job's progress or lose validation / busy errors.
    pub fn start_install(
        &self,
        catalog: &super::catalog::ModelCatalog,
        request: &DownloadRequest,
    ) -> Result<DownloadProgress> {
        let (spec, install) = self.prepare(catalog, request)?;
        let progress = self.progress();
        let request = request.clone();
        tokio::spawn(async move {
            let _ = Self::run_install(install, spec, &request).await;
        });
        Ok(progress)
    }

    pub async fn install(
        &self,
        catalog: &super::catalog::ModelCatalog,
        request: &DownloadRequest,
    ) -> Result<PathBuf> {
        let (spec, install) = self.prepare(catalog, request)?;
        Self::run_install(install, spec, request).await
    }

    async fn run_install(
        install: Install,
        spec: ModelSpec,
        request: &DownloadRequest,
    ) -> Result<PathBuf> {
        if let Some(source) = request.local_model_dir.clone() {
            // Blocking copies can't be cancelled once started. The worker owns
            // the reservation until it has published or removed its staging dir.
            tokio::task::spawn_blocking(move || {
                let result = install.manager.copy_files(&spec, &source);
                install.finish(result)
            })
            .await
            .map_err(|_| EmbedError::Download("import worker failed"))?
        } else {
            Self::run_download(install, &spec, request.mirror_url.as_deref()).await
        }
    }

    pub async fn download(&self, spec: &ModelSpec, mirror_url: Option<&str>) -> Result<PathBuf> {
        let install = self.begin(spec)?;
        Self::run_download(install, spec, mirror_url).await
    }

    async fn run_download(
        install: Install,
        spec: &ModelSpec,
        mirror_url: Option<&str>,
    ) -> Result<PathBuf> {
        let stage = match install.manager.fetch_files(spec, mirror_url).await {
            Ok(stage) => stage,
            Err(err) => return install.finish(Err(err)),
        };
        let spec = spec.clone();
        tokio::task::spawn_blocking(move || {
            let result = install.manager.publish(&spec, stage);
            install.finish(result)
        })
        .await
        .map_err(|_| EmbedError::Download("publication worker failed"))?
    }

    async fn fetch_files(
        &self,
        spec: &ModelSpec,
        mirror_url: Option<&str>,
    ) -> Result<tempfile::TempDir> {
        use super::{catalog::HUGGING_FACE, http::validate_mirror_url};
        use std::time::Duration;
        use tokio::io::AsyncWriteExt;
        let base = validate_mirror_url(mirror_url.unwrap_or(HUGGING_FACE))?;
        let mut builder = download_client_builder()
            .timeout(Duration::from_secs(1800))
            .read_timeout(Duration::from_secs(60));
        let redirect_base = base.clone();
        builder = builder.redirect(reqwest::redirect::Policy::custom(move |attempt| {
            if redirect_allowed(attempt.url(), &redirect_base, attempt.previous().len()) {
                attempt.follow()
            } else {
                attempt.stop()
            }
        }));
        let client = builder
            .build()
            .map_err(|_| EmbedError::Download("client initialization"))?;
        let manager = self.clone();
        let manifest = spec.clone();
        let stage = tokio::task::spawn_blocking(move || manager.stage(&manifest))
            .await
            .map_err(|_| EmbedError::Download("staging worker failed"))??;
        // Fetch small metadata first. Once the graph's headers arrive we know
        // the exact aggregate transfer size, without extra HEAD requests.
        let [model, tokenizer, config] = spec.files();
        for (name, expected) in [config, tokenizer, model] {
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
                if name == spec.model_file {
                    let mut state = self.lock();
                    state.total_bytes = Some(state.downloaded_bytes + n);
                }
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
            tokio::fs::rename(part, path).await?;
        }
        Ok(stage)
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
    async fn background_install_reserves_immediately_and_reports_total_during_transfer() {
        use std::time::Duration;
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
        let home = tempfile::tempdir().unwrap();
        let manager = ModelManager::new(home.path());
        let (_, spec) = fixture();
        let mut catalog = ModelCatalog::default();
        catalog.register(spec).unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut request = DownloadRequest {
            model_id: "tiny".into(),
            mirror_url: Some(format!("http://{}", listener.local_addr().unwrap())),
            local_model_dir: None,
            sha256: Some("invalid".into()),
        };
        assert!(manager.start_install(&catalog, &request).is_err());
        assert_eq!(manager.progress().state, DownloadState::Idle);
        request.sha256 = None;
        let first = manager.start_install(&catalog, &request).unwrap();
        assert_eq!(first.state, DownloadState::Downloading);
        assert_eq!(first.model_id, "tiny");
        assert!(matches!(
            manager.start_install(&catalog, &request),
            Err(EmbedError::Busy)
        ));

        // Hold the last byte to observe progress before the atomic publication.
        tokio::time::timeout(Duration::from_secs(10), async {
            for name in ["config.json", "tokenizer.json", "model.onnx"] {
                let (stream, _) = listener.accept().await.unwrap();
                let mut stream = BufReader::new(stream);
                let mut line = String::new();
                stream.read_line(&mut line).await.unwrap();
                assert!(line.contains(name), "{line}");
                loop {
                    line.clear();
                    assert!(stream.read_line(&mut line).await.unwrap() > 0);
                    if line == "\r\n" {
                        break;
                    }
                }
                stream
                    .write_all(
                        b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{",
                    )
                    .await
                    .unwrap();
                if name == "model.onnx" {
                    while manager.progress().downloaded_bytes < 5 {
                        tokio::task::yield_now().await;
                    }
                    let progress = manager.progress();
                    assert_eq!(progress.state, DownloadState::Downloading);
                    assert_eq!(progress.total_bytes, Some(6));
                    assert!(!home.path().join("models/tiny").exists());
                }
                stream.write_all(b"}").await.unwrap();
            }
            while manager.progress().state == DownloadState::Downloading {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        let ready = manager.progress();
        assert_eq!(ready.state, DownloadState::Ready, "{:?}", ready.error);
        assert_eq!(ready.downloaded_bytes, 6);
        assert_eq!(ready.total_bytes, Some(6));
        assert!(home.path().join("models/tiny/model.onnx").is_file());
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

    fn url(raw: &str) -> reqwest::Url {
        reqwest::Url::parse(raw).unwrap()
    }

    #[test]
    fn redirect_allowlist_accepts_hugging_face_cdn_and_mirror_subdomains() {
        let hf = url("https://huggingface.co/");
        for target in [
            "https://us.gcp.cdn.hf.co/file",
            "https://cas-bridge.xethub.hf.co/file",
            "https://cdn-lfs-us-1.hf.co/file",
        ] {
            assert!(redirect_allowed(&url(target), &hf, 6), "{target}");
        }

        let mirror = url("https://mirror.example.test/models/");
        assert!(redirect_allowed(
            &url("https://cdn.mirror.example.test/file"),
            &mirror,
            0
        ));
    }

    #[test]
    fn redirect_allowlist_rejects_unsafe_targets_and_excessive_hops() {
        let base = url("https://huggingface.co/");
        for target in [
            "http://huggingface.co/file",
            "https://10.0.0.1/file",
            "https://127.0.0.1/file",
            "https://169.254.1.1/file",
            "https://0.0.0.0/file",
            "https://huggingface.co:444/file",
            "https://[::1]/file",
            "https://[::ffff:127.0.0.1]/file",
            "https://localhost/file",
            "https://huggingface.co./file",
            "https://u:p@huggingface.co/file",
            "https://huggingface.co/file#fragment",
            "https://evil-hf.co/file",
            "https://unrelated.example/file",
        ] {
            assert!(!redirect_allowed(&url(target), &base, 0), "{target}");
        }
        assert!(!redirect_allowed(
            &url("https://huggingface.co/file"),
            &base,
            7
        ));
    }
}
