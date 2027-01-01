//! Local CPU inference with ONNX Runtime and Hugging Face tokenizers.

use super::{
    EmbedError, EmbedPurpose, EmbeddingConfig, ModelSpec, Pooling, Result,
    model_manager::{checked_file, model_dir, model_file, verify},
    normalize,
};
use ort::{session::Session, value::Tensor};
use sha2::{Digest, Sha256};
use std::{path::Path, sync::Arc};
use tokenizers::{Tokenizer, TruncationParams};
use tokio::sync::Mutex;

#[path = "calibration.rs"]
mod calibration;
use calibration::Calibration;

#[path = "engine_cache.rs"]
mod engine_cache;
pub(super) use engine_cache::invalidate;

// The macOS 1.22 static archive includes CoreML objects. ort-sys only
// declares this framework for its separate provider library layout.
#[cfg(target_os = "macos")]
#[link(name = "CoreML", kind = "framework")]
unsafe extern "C" {}

pub struct OnnxProvider {
    engine: Arc<LoadedEngine>,
    calibration: Option<Arc<Calibration>>,
    pub(super) model: String,
    pub(super) dimensions: usize,
    query_prefix: String,
    passage_prefix: String,
}

struct LoadedEngine {
    session: Arc<Mutex<Engine>>,
    fingerprint: String,
    calibration: tokio::sync::OnceCell<Arc<Calibration>>,
}

struct Engine {
    tokenizer: Tokenizer,
    session: Session,
    pooling: Pooling,
    dimensions: usize,
}

impl OnnxProvider {
    pub(super) async fn load(
        home: &Path,
        config: &EmbeddingConfig,
        spec: &ModelSpec,
    ) -> Result<Self> {
        let engine = engine_cache::load(home, config.local_model_dir.as_deref(), spec).await?;
        let query_prefix = config
            .query_prefix
            .clone()
            .unwrap_or_else(|| spec.query_prefix.clone());
        let passage_prefix = config
            .passage_prefix
            .clone()
            .unwrap_or_else(|| if config.bilingual_calibration { spec.query_prefix.clone() } else { spec.passage_prefix.clone() });
        let calibration = if config.bilingual_calibration {
            Some(engine.calibration.get_or_try_init(|| async {
                let mut session = engine.session.clone().lock_owned().await;
                tokio::task::spawn_blocking(move || Calibration::fit(&mut session).map(Arc::new))
                    .await.map_err(|_| EmbedError::Onnx("calibration worker failed"))?
            }).await?.clone())
        } else { None };
        Ok(Self {
            engine,
            calibration,
            model: config.model.clone(),
            dimensions: config.dimensions,
            query_prefix,
            passage_prefix,
        })
    }

    /// Identity of the bytes actually loaded and their pooling semantics.
    /// Prefixes are per-provider settings and belong in the caller's generation key.
    pub fn fingerprint(&self) -> &str {
        &self.engine.fingerprint
    }

    pub async fn embed_batch(
        &self,
        texts: &[&str],
        purpose: EmbedPurpose,
    ) -> Result<Vec<Vec<f32>>> {
        if texts.is_empty() {
            return Ok(Vec::new());
        }
        let prefix = match purpose {
            EmbedPurpose::Query => &self.query_prefix,
            EmbedPurpose::Passage => &self.passage_prefix,
        };
        // Wait asynchronously before allocating the batch or occupying a blocking worker.
        let mut engine = self.engine.session.clone().lock_owned().await;
        let inputs: Vec<_> = texts.iter().map(|text| format!("{prefix}{text}")).collect();
        let calibration = self.calibration.clone();
        tokio::task::spawn_blocking(move || inputs.iter().map(|s| {
            let raw = engine.infer(s)?;
            match &calibration {
                Some(profile) => profile.project(&raw),
                None => Ok(raw),
            }
        }).collect())
            .await
            .map_err(|_| EmbedError::Onnx("inference worker failed"))?
    }
}

fn fingerprint_header(spec: &ModelSpec) -> blake3::Hasher {
        let mut fingerprint = blake3::Hasher::new();
        fingerprint.update(b"flock-onnx-v1");
        fingerprint.update(&(spec.dimensions as u64).to_le_bytes());
        fingerprint.update(&[match spec.pooling {
            Pooling::Cls => 0,
            Pooling::Mean => 1,
        }]);
    fingerprint
}

/// Compute the identity of a pinned catalog model for progress reporting
/// without touching its files or initializing ORT. Inference still verifies
/// the actual bytes in Engine::load before using any vectors.
pub(crate) fn catalog_fingerprint(spec: &ModelSpec) -> Option<String> {
    let mut fingerprint = fingerprint_header(spec);
    // Same order as the validated reads in Engine::load.
    for expected in [&spec.config_sha256, &spec.tokenizer_sha256, &spec.sha256] {
        let hex = expected.as_deref()?;
        if hex.len() != 64 || !hex.is_ascii() {
            return None;
        }
        let mut digest = [0u8; 32];
        for (i, byte) in digest.iter_mut().enumerate() {
            *byte = u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16).ok()?;
        }
        fingerprint.update(&digest);
    }
    Some(fingerprint.finalize().to_hex().to_string())
}

impl Engine {
    fn load(dir: &Path, spec: &ModelSpec) -> Result<LoadedEngine> {
        let mut fingerprint = fingerprint_header(spec);
        let mut read = |name: &str, digest: Option<&str>| -> Result<Vec<u8>> {
            let data = std::fs::read(model_file(dir, name)?)?;
            fingerprint.update(&verify(Sha256::new().chain_update(&data), digest)?);
            Ok(data)
        };
        #[derive(serde::Deserialize)]
        struct ModelConfig {
            hidden_size: Option<usize>,
            max_position_embeddings: Option<usize>,
        }
        let config: ModelConfig =
            serde_json::from_slice(&read("config.json", spec.config_sha256.as_deref())?)
                .map_err(|_| EmbedError::Onnx("invalid config.json"))?;
        if config.hidden_size.is_some_and(|n| n != spec.dimensions) {
            return Err(EmbedError::InvalidVector);
        }
        let max_length = config.max_position_embeddings.unwrap_or(512).min(512);
        if max_length < 2 {
            return Err(EmbedError::Onnx("invalid sequence length"));
        }
        let mut tokenizer =
            Tokenizer::from_bytes(read("tokenizer.json", spec.tokenizer_sha256.as_deref())?)
                .map_err(|_| EmbedError::Onnx("invalid tokenizer"))?;
        tokenizer
            .with_padding(None)
            .with_truncation(Some(TruncationParams {
                max_length,
                ..Default::default()
            }))
            .map_err(|_| EmbedError::Onnx("invalid truncation"))?;
        // Use the exact bytes checked above. Never resolve external tensor paths
        // relative to a model supplied by an untrusted mirror.
        let session = Session::builder()
            .map_err(|_| EmbedError::Onnx("runtime unavailable"))?
            .with_intra_threads(2)
            .map_err(|_| EmbedError::Onnx("runtime configuration"))?
            .commit_from_memory(&read(&spec.model_file, spec.sha256.as_deref())?)
            .map_err(|_| EmbedError::Onnx("invalid model or unsupported graph"))?;
        let mut engine = Self {
            session,
            tokenizer,
            dimensions: spec.dimensions,
            pooling: spec.pooling,
        };
        // Fail resolution early for incompatible graphs, including dynamic shapes.
        engine.infer("test")?;
        Ok(LoadedEngine {
            session: Arc::new(Mutex::new(engine)),
            fingerprint: fingerprint.finalize().to_hex().to_string(),
            calibration: tokio::sync::OnceCell::new(),
        })
    }

    fn infer(&mut self, text: &str) -> Result<Vec<f32>> {
        let encoding = self
            .tokenizer
            .encode(text, true)
            .map_err(|_| EmbedError::Onnx("tokenization failed"))?;
        let n = encoding.len();
        if n == 0 || n > 512 {
            return Err(EmbedError::Onnx("invalid sequence"));
        }
        let mut inputs = Vec::new();
        for input in &self.session.inputs {
            let data = match input.name.as_str() {
                "input_ids" => encoding.get_ids(),
                "attention_mask" => encoding.get_attention_mask(),
                "token_type_ids" => encoding.get_type_ids(),
                _ => return Err(EmbedError::Onnx("unsupported model input")),
            };
            let data: Vec<i64> = data.iter().map(|&v| i64::from(v)).collect();
            let tensor = Tensor::from_array(([1, n], data))
                .map_err(|_| EmbedError::Onnx("invalid input tensor"))?;
            inputs.push((input.name.clone(), tensor));
        }
        let outputs = self
            .session
            .run(inputs)
            .map_err(|_| EmbedError::Onnx("inference failed"))?;
        let output = outputs
            .get("last_hidden_state")
            .or_else(|| outputs.get("sentence_embedding"))
            .or_else(|| outputs.keys().next().and_then(|name| outputs.get(name)))
            .ok_or(EmbedError::Onnx("missing model output"))?;
        let (shape, values) = output
            .try_extract_tensor::<f32>()
            .map_err(|_| EmbedError::Onnx("invalid output tensor"))?;
        pool(
            shape,
            values,
            encoding.get_attention_mask(),
            self.dimensions,
            self.pooling,
        )
    }
}

fn pool(
    shape: &[i64],
    values: &[f32],
    mask: &[u32],
    dim: usize,
    pooling: Pooling,
) -> Result<Vec<f32>> {
    match shape {
        [1, d] if *d == dim as i64 => return normalize(values.to_vec(), dim),
        [1, n, d]
            if *d == dim as i64
                && *n == mask.len() as i64
                && !mask.is_empty()
                && dim > 0
                && mask.len().checked_mul(dim) == Some(values.len()) => {}
        _ => return Err(EmbedError::InvalidVector),
    }
    let vector = match pooling {
        Pooling::Cls if mask[0] != 0 => values[..dim].to_vec(),
        Pooling::Cls => return Err(EmbedError::InvalidVector),
        Pooling::Mean => {
            let mut sum = vec![0f64; dim];
            let mut count = 0f64;
            for (row, &weight) in values.chunks_exact(dim).zip(mask) {
                if weight == 0 {
                    continue;
                }
                count += f64::from(weight);
                for (item, value) in sum.iter_mut().zip(row) {
                    *item += f64::from(*value) * f64::from(weight);
                }
            }
            if count == 0.0 {
                return Err(EmbedError::InvalidVector);
            }
            sum.into_iter().map(|v| (v / count) as f32).collect()
        }
    };
    normalize(vector, dim)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::embed::{
        EmbeddingConfigUpdate, EmbeddingProviderKind, ModelCatalog, ModelManager,
        resolve_with_catalog,
    };

    // The LRU is process-wide. Keep independent fixtures from evicting one
    // another while asserting identity, but resolve concurrently within a test.
    static MODELS: Mutex<()> = Mutex::const_new(());

    // A tiny opset-11 graph produces [token_id, attention_mask] for each
    // token. Encode just the protobuf fields used here to keep the fixture
    // deterministic, local and independent of Python or a model download.
    fn graph() -> Vec<u8> {
        fn field(tag: u8, bytes: &[u8]) -> Vec<u8> {
            let mut data = vec![tag * 8 + 2];
            let n = bytes.len();
            if n < 128 {
                data.push(n as u8);
            } else {
                data.extend([n as u8 | 128, (n >> 7) as u8]);
            }
            data.extend(bytes);
            data
        }
        fn node(op: &str, inputs: &[&str], output: &str, attr: &[u8]) -> Vec<u8> {
            let mut bytes = Vec::new();
            for name in inputs {
                bytes.extend(field(1, name.as_bytes()));
            }
            bytes.extend(field(2, output.as_bytes()));
            bytes.extend(field(4, op.as_bytes()));
            if !attr.is_empty() {
                bytes.extend(field(5, attr));
            }
            field(1, &bytes)
        }
        fn value(name: &str, output: bool) -> Vec<u8> {
            let mut dims = b"\x0a\x02\x08\x01\x0a\x03\x12\x01n".to_vec();
            if output {
                dims.extend(b"\x0a\x02\x08\x02");
            }
            let mut tensor = vec![8, if output { 1 } else { 7 }];
            tensor.extend(field(2, &dims));
            let info = [field(1, name.as_bytes()), field(2, &field(1, &tensor))].concat();
            field(if output { 12 } else { 11 }, &info)
        }
        let graph = [
            node(
                "Concat",
                &["input_ids", "attention_mask"],
                "a",
                b"\x0a\x04axis\x18\x00\xa0\x01\x02",
            ),
            node("Transpose", &["a"], "b", &[]),
            node(
                "Unsqueeze",
                &["b"],
                "c",
                b"\x0a\x04axes\x40\x00\xa0\x01\x07",
            ),
            node(
                "Cast",
                &["c"],
                "last_hidden_state",
                b"\x0a\x02to\x18\x01\xa0\x01\x02",
            ),
            field(2, b"tiny"),
            value("input_ids", false),
            value("attention_mask", false),
            value("last_hidden_state", true),
        ]
        .concat();
        [vec![8, 7], field(7, &graph), field(8, &[16, 11])].concat()
    }

    fn tiny_config() -> (ModelCatalog, EmbeddingConfig) {
        let mut catalog = ModelCatalog::default();
        let mut spec = ModelSpec::custom("tiny", "local/tiny", 2, Pooling::Mean);
        spec.query_prefix = "one ".into();
        spec.passage_prefix = "three ".into();
        catalog.register(spec).unwrap();
        let config = EmbeddingConfig::default()
            .updated(
                &EmbeddingConfigUpdate {
                    provider: Some(EmbeddingProviderKind::Onnx),
                    model: Some("tiny".into()),
                    ..Default::default()
                },
                &catalog,
            )
            .unwrap();
        (catalog, config)
    }

    fn write_tiny_model(dir: &Path) {
        std::fs::create_dir_all(dir).unwrap();
        std::fs::write(dir.join("model.onnx"), graph()).unwrap();
        std::fs::write(dir.join("config.json"), br#"{"hidden_size":2}"#).unwrap();
        std::fs::write(
            dir.join("tokenizer.json"),
            br#"{
          "version":"1.0","pre_tokenizer":{"type":"WhitespaceSplit"},
          "model":{"type":"WordLevel","unk_token":"?","vocab":{"?":0,"one":1,"two":2,"three":3}}
        }"#,
        )
        .unwrap();
    }

    #[tokio::test]
    async fn empty_batch_is_ready_without_waiting_for_the_session() {
        use std::task::{Context, Poll, Waker};
        let _models = MODELS.lock().await;
        let home = tempfile::tempdir().unwrap();
        let (catalog, config) = tiny_config();
        write_tiny_model(&home.path().join("models/tiny"));
        let provider = OnnxProvider::load(home.path(), &config, catalog.resolve("tiny").unwrap())
            .await
            .unwrap();
        // Even a busy session must not make an empty batch wait for an inference worker.
        let _busy = provider.engine.session.lock().await;
        let mut batch = std::pin::pin!(provider.embed_batch(&[], EmbedPurpose::Query));
        let mut cx = Context::from_waker(Waker::noop());
        assert!(matches!(batch.as_mut().poll(&mut cx),Poll::Ready(Ok(v)) if v.is_empty()));
    }

    #[tokio::test]
    async fn hidden_size_mismatch_degrades_to_hash() {
        let home = tempfile::tempdir().unwrap();
        let (catalog, config) = tiny_config();
        let dir = home.path().join("models/tiny");
        write_tiny_model(&dir);
        std::fs::write(dir.join("config.json"), br#"{"hidden_size":3}"#).unwrap();
        let resolved = resolve_with_catalog(home.path(), &config, &catalog)
            .await
            .unwrap();
        assert!(resolved.degraded);
        assert_eq!(
            resolved.degraded_reason,
            Some(EmbedError::InvalidVector.to_string())
        );
        assert_eq!(resolved.provider.model_id(), "hashed-char-ngram-v2-2d");
    }

    #[tokio::test]
    async fn real_ort_tokenization_prefixes_and_degraded_fallback() {
        let _models = MODELS.lock().await;
        let home = tempfile::tempdir().unwrap();
        let (catalog, config) = tiny_config();
        let resolve = || resolve_with_catalog(home.path(), &config, &catalog);
        let missing = resolve().await.unwrap();
        assert!(missing.degraded && missing.degraded_reason.is_some());
        assert_eq!(missing.provider.model_id(), "hashed-char-ngram-v2-2d");
        let dir = home.path().join("models/tiny");
        write_tiny_model(&dir);
        std::fs::write(dir.join("model.onnx"), b"invalid model").unwrap();
        assert!(resolve().await.unwrap().degraded);
        std::fs::write(dir.join("model.onnx"), graph()).unwrap();
        let resolved = resolve().await.unwrap();
        assert!(!resolved.degraded, "{:?}", resolved.degraded_reason);
        assert_eq!(resolved.provider.model_id(), "tiny");
        let q = resolved
            .provider
            .embed("two", EmbedPurpose::Query)
            .await
            .unwrap();
        let p = resolved
            .provider
            .embed("two", EmbedPurpose::Passage)
            .await
            .unwrap();
        assert_eq!(q, normalize(vec![1.5, 1.0], 2).unwrap());
        assert_eq!(p, normalize(vec![2.5, 1.0], 2).unwrap());
        std::fs::write(dir.join("tokenizer.json"), b"invalid tokenizer").unwrap();
        assert!(resolve().await.unwrap().degraded);
    }

    #[tokio::test]
    async fn concurrent_resolves_share_one_session_across_requests_and_prefixes() {
        let _models = MODELS.lock().await;
        let home = tempfile::tempdir().unwrap();
        let (catalog, config) = tiny_config();
        let spec = catalog.resolve("tiny").unwrap();
        write_tiny_model(&home.path().join("models/tiny"));
        let mut alternate = config.clone();
        alternate.query_prefix = Some("three ".to_owned());
        let (first, second) = tokio::try_join!(
            OnnxProvider::load(home.path(), &config, spec),
            OnnxProvider::load(home.path(), &alternate, spec),
        )
        .unwrap();
        assert!(Arc::ptr_eq(&first.engine, &second.engine));
        let (a, b) = tokio::try_join!(
            first.embed_batch(&["two"], EmbedPurpose::Query),
            second.embed_batch(&["two"], EmbedPurpose::Query)
        )
        .unwrap();
        assert_eq!(a[0], normalize(vec![1.5, 1.0], 2).unwrap());
        assert_eq!(b[0], normalize(vec![2.5, 1.0], 2).unwrap());
        let original = Arc::downgrade(&first.engine);
        drop((first, second));
        let next = OnnxProvider::load(home.path(), &config, spec)
            .await
            .unwrap();
        assert!(Arc::ptr_eq(&original.upgrade().unwrap(), &next.engine));

        let mut pinned = spec.clone();
        pinned.sha256 = Some("0".repeat(64));
        assert!(matches!(
            OnnxProvider::load(home.path(), &config, &pinned).await,
            Err(EmbedError::Checksum)
        ));
        let recovered = OnnxProvider::load(home.path(), &config, spec)
            .await
            .unwrap();
        assert_eq!(recovered.fingerprint(), next.fingerprint());
    }

    #[tokio::test]
    async fn cache_evicts_the_least_recent_session_and_releases_missing_files() {
        let _models = MODELS.lock().await;
        let (catalog, config) = tiny_config();
        let spec = catalog.resolve("tiny").unwrap();
        let homes = std::array::from_fn::<_, 3, _>(|_| {
            let home = tempfile::tempdir().unwrap();
            write_tiny_model(&home.path().join("models/tiny"));
            home
        });
        let load = |i: usize| OnnxProvider::load(homes[i].path(), &config, spec);
        let first = Arc::downgrade(&load(0).await.unwrap().engine);
        let second = Arc::downgrade(&load(1).await.unwrap().engine);
        drop(load(0).await.unwrap());
        drop(load(2).await.unwrap());
        assert!(first.upgrade().is_some());
        assert!(second.upgrade().is_none());
        std::fs::remove_file(homes[0].path().join("models/tiny/model.onnx")).unwrap();
        assert!(load(0).await.is_err());
        assert!(first.upgrade().is_none());
    }

    #[tokio::test]
    async fn local_files_and_reinstalled_models_have_independent_lifetimes() {
        let _models = MODELS.lock().await;
        let home = tempfile::tempdir().unwrap();
        let local = tempfile::tempdir().unwrap();
        let (catalog, config) = tiny_config();
        let spec = catalog.resolve("tiny").unwrap();
        let manager = ModelManager::new(home.path());
        write_tiny_model(local.path());
        manager.import_local_dir(spec, local.path()).unwrap();
        let local_config = EmbeddingConfig {
            local_model_dir: Some(local.path().into()),
            ..config.clone()
        };
        let managed = OnnxProvider::load(home.path(), &config, spec)
            .await
            .unwrap();
        let external = OnnxProvider::load(home.path(), &local_config, spec)
            .await
            .unwrap();
        assert!(!Arc::ptr_eq(&managed.engine, &external.engine));
        assert_eq!(managed.fingerprint(), external.fingerprint());
        manager.delete_model("tiny").unwrap();
        assert!(
            OnnxProvider::load(home.path(), &config, spec)
                .await
                .is_err()
        );
        let current = OnnxProvider::load(home.path(), &local_config, spec)
            .await
            .unwrap();
        assert!(Arc::ptr_eq(&current.engine, &external.engine));
        manager.import_local_dir(spec, local.path()).unwrap();
        let reinstalled = OnnxProvider::load(home.path(), &config, spec)
            .await
            .unwrap();
        assert!(!Arc::ptr_eq(&managed.engine, &reinstalled.engine));
        assert_eq!(managed.fingerprint(), reinstalled.fingerprint());

        let path = local.path().join("config.json");
        std::fs::write(&path, br#"{"hidden_size":2,"max_position_embeddings":16}"#).unwrap();
        let changed = OnnxProvider::load(home.path(), &local_config, spec)
            .await
            .unwrap();
        assert_ne!(changed.fingerprint(), external.fingerprint());
        std::fs::remove_file(&path).unwrap();
        assert!(
            OnnxProvider::load(home.path(), &local_config, spec)
                .await
                .is_err()
        );
        write_tiny_model(local.path());
        let restored = OnnxProvider::load(home.path(), &local_config, spec)
            .await
            .unwrap();
        assert_eq!(restored.fingerprint(), external.fingerprint());
    }

    #[test]
    fn pooling_masks_padding_and_checks_shape_and_norm() {
        let values = [3., 0., 0., 4., 100., 100.];
        let mask = [1, 1, 0];
        assert_eq!(
            pool(&[1, 3, 2], &values, &mask, 2, Pooling::Mean).unwrap(),
            [0.6, 0.8]
        );
        assert_eq!(
            pool(&[1, 3, 2], &values, &mask, 2, Pooling::Cls).unwrap(),
            [1., 0.]
        );
        assert!(pool(&[1, 3, 2], &values, &[0, 0, 0], 2, Pooling::Mean).is_err());
        assert!(pool(&[1, 3, 2], &values, &mask, 3, Pooling::Cls).is_err());
        assert!(pool(&[1, 2], &[0., 0.], &mask, 2, Pooling::Mean).is_err());
        assert!(pool(&[1, 2], &[f32::NAN, 0.], &mask, 2, Pooling::Mean).is_err());
    }
}
