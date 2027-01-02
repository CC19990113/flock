//! OpenAI-compatible embedding client and private credential storage.

use super::{
    catalog::ModelCatalog, EmbedError, EmbedPurpose, EmbeddingConfig, EmbeddingConfigUpdate,
    EmbeddingProviderKind,
    Result, model_manager::check_path, normalize,
};
use flock_sessiongraph::vault::scan_for_secrets;
use reqwest::Url;
use serde::Deserialize;
use serde_json::{Map, Value};
use std::{
    fs,
    path::{Path, PathBuf},
    time::Duration,
};

pub(super) fn client_builder() -> reqwest::ClientBuilder {
    reqwest::Client::builder()
        .no_proxy()
        .resolve_to_addrs(
            "localhost",
            &[
                std::net::SocketAddr::from(([127, 0, 0, 1], 0)),
                std::net::SocketAddr::from((std::net::Ipv6Addr::LOCALHOST, 0)),
            ],
        )
        .connect_timeout(std::time::Duration::from_secs(10))
        .redirect(reqwest::redirect::Policy::none())
}

fn is_loopback(url: &Url) -> bool {
    matches!(url.host_str(), Some("127.0.0.1" | "localhost" | "[::1]"))
}

fn validate_url(raw: &str) -> Result<Url> {
    let error = || EmbedError::Invalid("endpoint or mirror URL");
    let (_, rest) = raw.split_once("://").ok_or_else(error)?;
    let authority = rest.split('/').next().ok_or_else(error)?;
    if raw.len() > 2048
        || raw.contains(['\\', '?', '#', '%'])
        || raw.chars().any(|c| c.is_control() || c.is_whitespace())
        || authority.is_empty()
        || authority.contains('@')
        || authority.ends_with(':')
        || rest.split('/').any(|p| matches!(p, "." | ".."))
    {
        return Err(error());
    }
    let url = Url::parse(raw).map_err(|_| error())?;
    if !url.has_host()
        || url.port() == Some(0)
        || !url.username().is_empty()
        || url.password().is_some()
        || !(url.scheme() == "https" || (url.scheme() == "http" && is_loopback(&url)))
    {
        return Err(error());
    }
    // Reject ambiguous spellings normalized by the WHATWG URL parser.
    if is_loopback(&url) {
        let host = authority
            .rsplit_once(':')
            .filter(|(_, p)| p.bytes().all(|b| b.is_ascii_digit()))
            .map_or(authority, |(host, _)| host);
        if !url.host_str().is_some_and(|h| h.eq_ignore_ascii_case(host)) {
            return Err(error());
        }
    }
    Ok(url)
}

pub fn validate_endpoint(raw: &str) -> Result<Url> {
    let url = validate_url(raw)?;
    if url.path() != "/v1/embeddings" {
        return Err(EmbedError::Invalid("expected /v1/embeddings"));
    }
    Ok(url)
}

pub fn validate_mirror_url(raw: &str) -> Result<Url> {
    validate_url(raw)
}

const EMBED_NAMESPACE: &str = "embed";

type Credentials = Map<String, Value>;

fn credential_path(home: &Path, create: bool) -> Result<PathBuf> {
    let dir = home.join("memory");
    let exists = check_path(&dir, true)?;
    if create {
        if !exists {
            #[cfg_attr(not(unix), allow(unused_mut))]
            let mut builder = fs::DirBuilder::new();
            #[cfg(unix)]
            {
                use std::os::unix::fs::DirBuilderExt;
                builder.mode(0o700);
            }
            if let Err(err) = builder.create(&dir)
                && (err.kind() != std::io::ErrorKind::AlreadyExists || !check_path(&dir, true)?)
            {
                return Err(err.into());
            }
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&dir, fs::Permissions::from_mode(0o700))?;
        }
    }
    let path = dir.join(".credentials.json");
    check_path(&path, false)?;
    Ok(path)
}

fn private_file(dir: &Path) -> Result<tempfile::NamedTempFile> {
    let file = tempfile::NamedTempFile::new_in(dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        file.as_file()
            .set_permissions(fs::Permissions::from_mode(0o600))?;
    }
    Ok(file)
}

fn validate_key(key: &str) -> Result<()> {
    if key.is_empty() || key.len() > 4096 || !key.bytes().all(|b| b.is_ascii_graphic()) {
        return Err(EmbedError::Credentials);
    }
    Ok(())
}

fn read_credentials(path: &Path) -> Result<Credentials> {
    if !path.try_exists()? {
        return Ok(Credentials::new());
    }
    let file = fs::File::open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() || meta.len() > 64 * 1024 {
        return Err(EmbedError::Credentials);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if meta.mode() & 0o777 != 0o600 || meta.nlink() != 1 {
            return Err(EmbedError::Credentials);
        }
    }
    serde_json::from_reader(file).map_err(|_| EmbedError::Credentials)
}

fn write_credentials(path: &Path, credentials: &Credentials) -> Result<()> {
    let parent = path.parent().ok_or(EmbedError::UnsafePath)?;
    let mut file = private_file(parent)?;
    serde_json::to_writer_pretty(file.as_file_mut(), credentials)
        .map_err(|_| EmbedError::Credentials)?;
    file.as_file().sync_all()?;
    file.persist(path).map_err(|_| EmbedError::Credentials)?;
    Ok(())
}

fn embed_credentials(credentials: &Credentials) -> Result<Option<(String, String)>> {
    if let Some(namespace) = credentials.get(EMBED_NAMESPACE) {
        let namespace = namespace.as_object().ok_or(EmbedError::Credentials)?;
        let endpoint = namespace
            .get("endpoint")
            .and_then(Value::as_str)
            .ok_or(EmbedError::Credentials)?;
        let api_key = namespace
            .get("api_key")
            .and_then(Value::as_str)
            .ok_or(EmbedError::Credentials)?;
        return Ok(Some((endpoint.to_owned(), api_key.to_owned())));
    }
    // Compatibility with Slice 1's original flat file.
    match (
        credentials.get("endpoint").and_then(Value::as_str),
        credentials.get("api_key").and_then(Value::as_str),
    ) {
        (Some(endpoint), Some(api_key)) => Ok(Some((endpoint.to_owned(), api_key.to_owned()))),
        (None, None) => Ok(None),
        _ => Err(EmbedError::Credentials),
    }
}

/// Apply the write-only fields after validating and merging the configuration.
pub fn update_credentials(
    home: &Path,
    config: &EmbeddingConfig,
    update: &EmbeddingConfigUpdate,
) -> Result<()> {
    if update.clear_api_key {
        if update.api_key.is_some() {
            return Err(EmbedError::Credentials);
        }
        let path = credential_path(home, false)?;
        if path.try_exists()? {
            let _lock = crate::lock_credentials(&home.join("memory"))?;
            if !path.try_exists()? {
                return Ok(());
            }
            let mut credentials = read_credentials(&path)?;
            credentials.remove(EMBED_NAMESPACE);
            credentials.remove("endpoint");
            credentials.remove("api_key");
            if credentials.is_empty() {
                fs::remove_file(path)?;
            } else {
                write_credentials(&path, &credentials)?;
            }
        }
        return Ok(());
    }
    let Some(key) = &update.api_key else {
        return Ok(());
    };
    validate_key(key)?;
    if config.provider != EmbeddingProviderKind::Http {
        return Err(EmbedError::Credentials);
    }
    let endpoint = validate_endpoint(config.endpoint.as_deref().ok_or(EmbedError::Credentials)?)?;
    let path = credential_path(home, true)?;
    let _lock = crate::lock_credentials(&home.join("memory"))?;
    let mut credentials = if path.try_exists()? {
        read_credentials(&path)?
    } else {
        Credentials::new()
    };
    credentials.remove("endpoint");
    credentials.remove("api_key");
    credentials.insert(
        EMBED_NAMESPACE.into(),
        serde_json::json!({"endpoint": endpoint.as_str(), "api_key": key}),
    );
    write_credentials(&path, &credentials)?;
    Ok(())
}

fn load_key(home: &Path, endpoint: &Url) -> Result<Option<String>> {
    let path = credential_path(home, false)?;
    if !path.try_exists()? {
        return Ok(None);
    }
    let credentials = read_credentials(&path)?;
    let Some((saved_endpoint, api_key)) = embed_credentials(&credentials)? else {
        return Ok(None);
    };
    if saved_endpoint != endpoint.as_str() {
        return Ok(None);
    }
    validate_key(&api_key)?;
    Ok(Some(api_key))
}

/// Return only the masked hint for the active HTTP endpoint.
pub fn credential_status(home: &Path, config: &EmbeddingConfig) -> Result<(bool, Option<String>)> {
    if config.provider != EmbeddingProviderKind::Http {
        return Ok((false, None));
    }
    let endpoint = validate_endpoint(
        config
            .endpoint
            .as_deref()
            .ok_or(EmbedError::Invalid("endpoint"))?,
    )?;
    let Some(key) = load_key(home, &endpoint)? else {
        return Ok((false, None));
    };
    // load_key validates printable ASCII, so the last four bytes are four characters.
    let hint = if key.len() < 8 {
        "****".to_string()
    } else {
        format!("…{}", &key[key.len() - 4..])
    };
    Ok((true, Some(hint)))
}

#[derive(Deserialize)]
struct Response {
    model: String,
    data: Vec<Item>,
}

#[derive(Deserialize)]
struct Item {
    index: usize,
    embedding: Vec<f32>,
}

pub struct HttpProvider {
    client: reqwest::Client,
    endpoint: Url,
    api_key: Option<String>,
    pub(super) model: String,
    pub(super) dimensions: usize,
    query_prefix: String,
    passage_prefix: String,
}

impl HttpProvider {
    pub fn new(home: &Path, config: &EmbeddingConfig) -> Result<Self> {
        config.validate()?;
        let endpoint = validate_endpoint(
            config
                .endpoint
                .as_deref()
                .ok_or(EmbedError::Invalid("endpoint"))?,
        )?;
        let client = client_builder()
            .timeout(Duration::from_secs(60))
            .build()
            .map_err(|_| EmbedError::Http("client initialization"))?;
        Ok(Self {
            api_key: load_key(home, &endpoint)?,
            client,
            endpoint,
            model: config.model.clone(),
            dimensions: config.dimensions,
            query_prefix: config
                .query_prefix
                .clone()
                .unwrap_or_else(|| ModelCatalog::default().default_prefix(&config.model, true).into()),
            passage_prefix: config
                .passage_prefix
                .clone()
                .unwrap_or_else(|| ModelCatalog::default().default_prefix(&config.model, false).into()),
        })
    }

    pub fn has_api_key(&self) -> bool {
        self.api_key.is_some()
    }

    pub async fn embed_batch(
        &self,
        texts: &[&str],
        purpose: EmbedPurpose,
    ) -> Result<Vec<Vec<f32>>> {
        const MAX_RESPONSE: usize = 4 * 1024 * 1024;
        if texts.is_empty() {
            return Ok(vec![]);
        }
        let prefix = match purpose {
            EmbedPurpose::Query => &self.query_prefix,
            EmbedPurpose::Passage => &self.passage_prefix,
        };
        let inputs: Vec<_> = texts.iter().map(|text| format!("{prefix}{text}")).collect();
        if !is_loopback(&self.endpoint)
            && (scan_for_secrets(&self.model)
                || texts.iter().any(|s| scan_for_secrets(s))
                || inputs.iter().any(|s| scan_for_secrets(s)))
        {
            return Err(EmbedError::SensitiveInput);
        }
        let mut request = self.client.post(self.endpoint.clone()).json(
            &serde_json::json!({"model":self.model,"input":inputs,"encoding_format":"float"}),
        );
        if let Some(key) = &self.api_key {
            request = request.bearer_auth(key);
        }
        let mut response = request
            .send()
            .await
            .map_err(|_| EmbedError::Http("request failed"))?;
        if !response.status().is_success() {
            return Err(EmbedError::Http("unexpected status or redirect"));
        }
        if response
            .content_length()
            .is_some_and(|n| n > MAX_RESPONSE as u64)
        {
            return Err(EmbedError::Http("response too large"));
        }
        let mut raw = Vec::new();
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|_| EmbedError::Http("incomplete response"))?
        {
            if raw.len() + chunk.len() > MAX_RESPONSE {
                return Err(EmbedError::Http("response too large"));
            }
            raw.extend_from_slice(&chunk);
        }
        let response: Response =
            serde_json::from_slice(&raw).map_err(|_| EmbedError::Http("invalid response"))?;
        if response.model != self.model || response.data.len() != inputs.len() {
            return Err(EmbedError::Http("unexpected model or count"));
        }
        let mut vectors = vec![None; inputs.len()];
        for item in response.data {
            let slot = vectors
                .get_mut(item.index)
                .ok_or(EmbedError::Http("unexpected index"))?;
            if slot.is_some() {
                return Err(EmbedError::Http("duplicate index"));
            }
            *slot = Some(normalize(item.embedding, self.dimensions)?);
        }
        Ok(vectors.into_iter().flatten().collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PLACEHOLDER: &str = "placeholder_value_for_unit_test_1234";

    fn saved_credentials(home: &Path) -> EmbeddingConfig {
        let config = EmbeddingConfig {
            provider: EmbeddingProviderKind::Http,
            endpoint: Some("https://one.example/v1/embeddings".into()),
            model: "tiny".into(),
            ..Default::default()
        };
        let update = EmbeddingConfigUpdate {
            api_key: Some(PLACEHOLDER.into()),
            ..Default::default()
        };
        update_credentials(home, &config, &update).unwrap();
        assert!(
            !serde_json::to_string(&update)
                .unwrap()
                .contains(PLACEHOLDER)
        );
        config
    }

    #[test]
    fn saved_credentials_are_private_and_hints_are_masked() {
        let home = tempfile::tempdir().unwrap();
        let config = saved_credentials(home.path());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let dir = home.path().join("memory");
            assert_eq!(
                fs::metadata(&dir).unwrap().permissions().mode() & 0o777,
                0o700
            );
            assert_eq!(
                fs::metadata(dir.join(".credentials.json"))
                    .unwrap()
                    .permissions()
                    .mode()
                    & 0o777,
                0o600
            );
        }
        let (present, hint) = credential_status(home.path(), &config).unwrap();
        assert!(present && hint.as_deref() == Some("…1234"));
        for (value, expected) in [("example", "****"), ("testonly", "…only")] {
            let update = EmbeddingConfigUpdate {
                api_key: Some(value.into()),
                ..Default::default()
            };
            update_credentials(home.path(), &config, &update).unwrap();
            let (present, hint) = credential_status(home.path(), &config).unwrap();
            assert!(present && hint.as_deref() == Some(expected));
        }
        let clear = EmbeddingConfigUpdate {
            clear_api_key: true,
            ..Default::default()
        };
        update_credentials(home.path(), &config, &clear).unwrap();
        assert_eq!(
            credential_status(home.path(), &config).unwrap(),
            (false, None)
        );
    }

    #[test]
    fn credential_status_is_bound_to_the_saved_endpoint() {
        let home = tempfile::tempdir().unwrap();
        let mut config = saved_credentials(home.path());
        let other = "https://two.example/v1/embeddings";
        config.endpoint = Some(other.into());
        assert!(
            load_key(home.path(), &validate_endpoint(other).unwrap())
                .unwrap()
                .is_none()
        );
        assert!(matches!(
            credential_status(home.path(), &config),
            Ok((false, None))
        ));
    }

    #[cfg(unix)]
    #[test]
    fn credential_status_rejects_world_readable_files() {
        use std::os::unix::fs::PermissionsExt;
        let home = tempfile::tempdir().unwrap();
        let config = saved_credentials(home.path());
        let endpoint = validate_endpoint(config.endpoint.as_deref().unwrap()).unwrap();
        fs::set_permissions(
            home.path().join("memory/.credentials.json"),
            fs::Permissions::from_mode(0o644),
        )
        .unwrap();
        assert!(matches!(
            load_key(home.path(), &endpoint),
            Err(EmbedError::Credentials)
        ));
        assert!(matches!(
            credential_status(home.path(), &config),
            Err(EmbedError::Credentials)
        ));
    }

    #[test]
    fn restricts_endpoints_and_mirrors() {
        for base in [
            "http://localhost:9876",
            "http://127.0.0.1",
            "http://[::1]:4040",
            "https://embedding.example",
        ] {
            assert!(validate_endpoint(&format!("{base}/v1/embeddings")).is_ok());
            assert!(validate_mirror_url(base).is_ok());
        }
        for base in [
            "http://remote.example",
            "http://localhost.example",
            "http://127.1",
            "http://127.0.0.1@remote.example",
            "https://name@remote.example",
            "https://@remote.example",
            "http://[::2]",
            "file:///tmp",
            "https://localhost\\@remote.example",
            "https://example.org:0",
        ] {
            assert!(
                validate_endpoint(&format!("{base}/v1/embeddings")).is_err(),
                "{base}"
            );
            assert!(validate_mirror_url(base).is_err(), "{base}");
        }
        for suffix in [
            "/",
            "/v1/embeddings?q",
            "/v1/embeddings#x",
            "/a/../v1/embeddings",
        ] {
            assert!(validate_endpoint(&format!("https://example.org{suffix}")).is_err());
        }
    }

    #[test]
    fn http_provider_resolves_catalog_prefixes_but_preserves_explicit_empty_values() {
        let home = tempfile::tempdir().unwrap();
        let config = EmbeddingConfig {
            provider: EmbeddingProviderKind::Http,
            endpoint: Some("https://embedding.example/v1/embeddings".into()),
            model: "multilingual-e5-small".into(),
            dimensions: 384,
            ..Default::default()
        };
        let provider = HttpProvider::new(home.path(), &config).unwrap();
        assert_eq!(provider.query_prefix, "query: ");
        assert_eq!(provider.passage_prefix, "passage: ");

        let explicit_empty = EmbeddingConfig {
            query_prefix: Some(String::new()),
            passage_prefix: Some(String::new()),
            ..config
        };
        let provider = HttpProvider::new(home.path(), &explicit_empty).unwrap();
        assert_eq!(provider.query_prefix, "");
        assert_eq!(provider.passage_prefix, "");
    }

    #[cfg(unix)]
    #[test]
    fn private_files_are_restricted_and_reject_symlinks_without_keys() {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let home = tempfile::tempdir().unwrap();
        let path = credential_path(home.path(), true).unwrap();
        let dir = path.parent().unwrap();
        let tmp = private_file(dir).unwrap();
        assert_eq!(
            fs::metadata(dir).unwrap().permissions().mode() & 0o777,
            0o700
        );
        assert_eq!(
            tmp.as_file().metadata().unwrap().permissions().mode() & 0o777,
            0o600
        );
        symlink(tmp.path(), &path).unwrap();
        assert!(credential_path(home.path(), false).is_err());
        assert!(credential_path(home.path(), true).is_err());
        fs::remove_file(&path).unwrap();
        drop(tmp);
        fs::remove_dir(dir).unwrap();
        let outside = tempfile::tempdir().unwrap();
        symlink(outside.path(), dir).unwrap();
        assert!(credential_path(home.path(), true).is_err());
    }

    #[tokio::test]
    async fn loopback_posts_prefixes_and_restores_order_and_norms() {
        use axum::{Json, Router, response::Redirect, routing::post};
        use serde_json::{Value, json};
        let home = tempfile::tempdir().unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}/v1/embeddings", listener.local_addr().unwrap());
        let app = Router::new()
            .route(
                "/v1/embeddings",
                post(|Json(body): Json<Value>| async move {
                    use axum::response::IntoResponse;
                    match body["model"].as_str().unwrap() {
                        "redirect" => Redirect::temporary("/second").into_response(),
                        "tiny" => {
                            assert_eq!(body["input"], json!(["q: one", "q: two"]));
                            Json(json!({"model":"tiny","data":[
                            {"index":1,"embedding":[3,4]},
                            {"index":0,"embedding":[0,2]}]}))
                            .into_response()
                        }
                        _ => Json(json!({"model":"bad","data":[{"index":0,"embedding":[0,0]}]}))
                            .into_response(),
                    }
                }),
            )
            .route(
                "/second",
                post(|| async {
                    Json(json!({"model":"redirect","data":[{"index":0,"embedding":[3,4]}]}))
                }),
            );
        let server = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        let mut config = EmbeddingConfig {
            provider: EmbeddingProviderKind::Http,
            model: "tiny".into(),
            dimensions: 2,
            endpoint: Some(endpoint),
            query_prefix: Some("q: ".into()),
            ..Default::default()
        };
        let resolved = crate::embed::resolve_provider(home.path(), &config)
            .await
            .unwrap();
        let vectors = resolved
            .provider
            .embed_batch(&["one", "two"], EmbedPurpose::Query)
            .await
            .unwrap();
        assert_eq!(vectors, vec![vec![0.0, 1.0], vec![0.6, 0.8]]);
        for model in ["redirect", "bad"] {
            config.model = model.into();
            let resolved = crate::embed::resolve_provider(home.path(), &config)
                .await
                .unwrap();
            assert!(
                resolved
                    .provider
                    .embed("one", EmbedPurpose::Passage)
                    .await
                    .is_err()
            );
        }
        server.abort();
    }
}
