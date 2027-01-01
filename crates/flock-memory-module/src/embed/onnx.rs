//! Local CPU inference with ONNX Runtime and Hugging Face tokenizers.

use super::{
    EmbedError, EmbedPurpose, EmbeddingConfig, ModelSpec, Pooling, Result,
    model_manager::{model_dir, model_file, verify},
    normalize,
};
use ort::{session::Session, value::Tensor};
use sha2::{Digest, Sha256};
use std::{
    path::Path,
    sync::{Arc, Mutex},
};
use tokenizers::{Tokenizer, TruncationParams};

// The macOS 1.22 static archive includes CoreML objects. ort-sys only
// declares this framework for its separate provider library layout.
#[cfg(target_os = "macos")]
#[link(name = "CoreML", kind = "framework")]
unsafe extern "C" {}

pub struct OnnxProvider {
    engine: Arc<Mutex<Engine>>,
    pub(super) model: String,
    pub(super) dimensions: usize,
    query_prefix: String,
    passage_prefix: String,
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
        let dir = match &config.local_model_dir {
            Some(dir) => dir.clone(),
            None => model_dir(home, &spec.id)?,
        };
        let spec = spec.clone();
        let query_prefix = config
            .query_prefix
            .clone()
            .unwrap_or_else(|| spec.query_prefix.clone());
        let passage_prefix = config
            .passage_prefix
            .clone()
            .unwrap_or_else(|| spec.passage_prefix.clone());
        let engine = tokio::task::spawn_blocking(move || Engine::load(&dir, &spec))
            .await
            .map_err(|_| EmbedError::Onnx("initialization worker failed"))??;
        Ok(Self {
            engine: Arc::new(Mutex::new(engine)),
            model: config.model.clone(),
            dimensions: config.dimensions,
            query_prefix,
            passage_prefix,
        })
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
        let inputs: Vec<_> = texts.iter().map(|text| format!("{prefix}{text}")).collect();
        let engine = self.engine.clone();
        tokio::task::spawn_blocking(move || {
            let mut engine = engine
                .lock()
                .map_err(|_| EmbedError::Onnx("session unavailable"))?;
            inputs.iter().map(|s| engine.infer(s)).collect()
        })
        .await
        .map_err(|_| EmbedError::Onnx("inference worker failed"))?
    }
}

impl Engine {
    fn load(dir: &Path, spec: &ModelSpec) -> Result<Self> {
        spec.validate()?;
        let read = |name: &str, digest: Option<&str>| -> Result<Vec<u8>> {
            let data = std::fs::read(model_file(dir, name)?)?;
            if digest.is_some() {
                verify(Sha256::new().chain_update(&data), digest)?;
            }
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
        Ok(engine)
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
        EmbeddingConfigUpdate, EmbeddingProviderKind, ModelCatalog, resolve_with_catalog,
    };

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
        let home = tempfile::tempdir().unwrap();
        let (catalog, config) = tiny_config();
        write_tiny_model(&home.path().join("models/tiny"));
        let provider = OnnxProvider::load(home.path(), &config, catalog.resolve("tiny").unwrap())
            .await
            .unwrap();
        // Even a busy session must not make an empty batch wait for an inference worker.
        let _busy = provider.engine.lock().unwrap();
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
