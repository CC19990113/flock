//! Public model metadata and private installation manifests.

use super::{EmbedError, Result};
use flock_sessiongraph::embed::MAX_EMBED_DIM;
use serde::Serialize;
use std::path::PathBuf;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pooling {
    Mean,
    Cls,
}

#[derive(Clone, Debug, Serialize)]
pub struct MirrorPreset {
    pub id: &'static str,
    pub label: &'static str,
    pub base_url: &'static str,
}

pub const HUGGING_FACE: &str = "https://huggingface.co";

pub fn mirror_presets() -> [MirrorPreset; 2] {
    [
        MirrorPreset {
            id: "huggingface",
            label: "Hugging Face",
            base_url: HUGGING_FACE,
        },
        MirrorPreset {
            id: "hf-mirror",
            label: "hf-mirror.com",
            base_url: "https://hf-mirror.com",
        },
    ]
}

#[derive(Clone, Debug, Serialize)]
pub struct ModelSpec {
    pub id: String,
    pub name: String,
    pub dimensions: usize,
    pub size_mb: u64,
    pub languages: Vec<String>,
    pub query_prefix: String,
    pub passage_prefix: String,
    pub recommended: bool,
    pub installed: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub local_path: Option<PathBuf>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
    #[serde(skip)]
    pub repo_id: String,
    #[serde(skip)]
    pub revision: String,
    #[serde(skip)]
    pub model_file: String,
    #[serde(skip)]
    pub pooling: Pooling,
    #[serde(skip)]
    pub tokenizer_sha256: Option<String>,
    #[serde(skip)]
    pub config_sha256: Option<String>,
}

impl ModelSpec {
    pub fn custom(id: &str, repo_id: &str, dimensions: usize, pooling: Pooling) -> Self {
        Self {
            id: id.into(),
            name: id.into(),
            dimensions,
            size_mb: 0,
            languages: Vec::new(),
            query_prefix: String::new(),
            passage_prefix: String::new(),
            recommended: false,
            installed: false,
            local_path: None,
            sha256: None,
            repo_id: repo_id.into(),
            revision: "main".into(),
            model_file: "model.onnx".into(),
            pooling,
            tokenizer_sha256: None,
            config_sha256: None,
        }
    }

    pub fn files(&self) -> [(&str, Option<&str>); 3] {
        [
            (&self.model_file, self.sha256.as_deref()),
            ("tokenizer.json", self.tokenizer_sha256.as_deref()),
            ("config.json", self.config_sha256.as_deref()),
        ]
    }

    pub fn validate(&self) -> Result<()> {
        validate_component(&self.id)?;
        validate_component(&self.revision)?;
        let (owner, repo) = self
            .repo_id
            .split_once('/')
            .ok_or(EmbedError::Invalid("repo_id"))?;
        validate_component(owner)?;
        validate_component(repo)?;
        // A single optional onnx/ directory is the only nested layout.
        let filename = self
            .model_file
            .strip_prefix("onnx/")
            .unwrap_or(&self.model_file);
        validate_component(filename)?;
        if !filename.ends_with(".onnx")
            || !(1..=MAX_EMBED_DIM).contains(&self.dimensions)
            || self.query_prefix.len() > 128
            || self.passage_prefix.len() > 128
        {
            return Err(EmbedError::Invalid("model manifest"));
        }
        for (_, digest) in self.files() {
            if digest.is_some_and(|s| s.len() != 64 || !s.bytes().all(|b| b.is_ascii_hexdigit())) {
                return Err(EmbedError::Invalid("SHA256"));
            }
        }
        Ok(())
    }
}

pub(super) fn validate_component(value: &str) -> Result<()> {
    if value.len() > 128
        || !value
            .as_bytes()
            .first()
            .is_some_and(u8::is_ascii_alphanumeric)
        || value.contains("..")
        || value.ends_with('.')
        || !value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
    {
        return Err(EmbedError::UnsafePath);
    }
    Ok(())
}

#[derive(Clone, Debug)]
pub struct ModelCatalog(Vec<ModelSpec>);

impl Default for ModelCatalog {
    fn default() -> Self {
        let e5 = ModelSpec {
            name: "Multilingual E5 Small".into(),
            languages: vec!["zh".into(), "en".into(), "multilingual".into()],
            size_mb: 487,
            recommended: true,
            query_prefix: "query: ".into(),
            passage_prefix: "passage: ".into(),
            model_file: "onnx/model.onnx".into(),
            revision: "614241f622f53c4eeff9890bdc4f31cfecc418b3".into(),
            sha256: Some("ca456c06b3a9505ddfd9131408916dd79290368331e7d76bb621f1cba6bc8665".into()),
            tokenizer_sha256: Some(
                "0b44a9d7b51c3c62626640cda0e2c2f70fdacdc25bbbd68038369d14ebdf4c39".into(),
            ),
            config_sha256: Some(
                "69137736cab8b8903a07fe8afaafdda25aac55415a12a55d1bffa9f581abf959".into(),
            ),
            ..ModelSpec::custom(
                "multilingual-e5-small",
                "intfloat/multilingual-e5-small",
                384,
                Pooling::Mean,
            )
        };
        let bge = ModelSpec {
            name: "BGE Small Chinese v1.5".into(),
            languages: vec!["zh".into()],
            size_mb: 95,
            query_prefix: "为这个句子生成表示以用于检索相关文章：".into(),
            model_file: "onnx/model.onnx".into(),
            revision: "75c43b069aac4d136ba6bc1122f995fedcfd2781".into(),
            sha256: Some("69a0b846f4f116b5e6aabf9546ea6754d02264f3211a13a1bd69b31b8040749a".into()),
            tokenizer_sha256: Some(
                "48cea5d44424912a6fd1ea647bf4fe50b55ab8b1e5879c3275f80e339e8fae26".into(),
            ),
            config_sha256: Some(
                "d4193ead3a810fd694fa8a31d7fc72fbaebc0668b603e398734bf2f6538ff42f".into(),
            ),
            ..ModelSpec::custom(
                "bge-small-zh-v1.5",
                "Xenova/bge-small-zh-v1.5",
                512,
                Pooling::Cls,
            )
        };
        Self(vec![e5, bge])
    }
}

impl ModelCatalog {
    pub fn register(&mut self, model: ModelSpec) -> Result<()> {
        model.validate()?;
        if self.0.iter().any(|m| m.id.eq_ignore_ascii_case(&model.id)) {
            return Err(EmbedError::Invalid("duplicate model"));
        }
        self.0.push(model);
        Ok(())
    }

    pub fn resolve(&self, id: &str) -> Result<&ModelSpec> {
        validate_component(id)?;
        self.0
            .iter()
            .find(|m| m.id == id)
            .ok_or(EmbedError::Invalid("unknown model"))
    }

    pub fn entries(&self) -> &[ModelSpec] {
        &self.0
    }

    pub fn default_prefix(&self, id: &str, query: bool) -> &str {
        self.0
            .iter()
            .find(|m| m.id == id)
            .map(|spec| {
                if query {
                    spec.query_prefix.as_str()
                } else {
                    spec.passage_prefix.as_str()
                }
            })
            .unwrap_or("")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn presets_serialize_only_public_fields_and_accept_custom_models() {
        let mut catalog = ModelCatalog::default();
        let e5 = catalog.resolve("multilingual-e5-small").unwrap();
        assert_eq!(e5.dimensions, 384);
        assert_eq!(e5.query_prefix, "query: ");
        assert_eq!(e5.passage_prefix, "passage: ");
        assert!(e5.recommended);
        let json = serde_json::to_value(e5).unwrap();
        assert_eq!(json.as_object().unwrap().len(), 10);
        assert!(json.get("repo_id").is_none());
        assert!(json.get("local_path").is_none());
        let bge = catalog.resolve("bge-small-zh-v1.5").unwrap();
        assert_eq!((bge.dimensions, bge.pooling), (512, Pooling::Cls));
        assert!(!bge.recommended);
        assert_eq!(mirror_presets()[1].base_url, "https://hf-mirror.com");
        let custom = ModelSpec::custom("bge-m3", "example/bge-m3", 1024, Pooling::Cls);
        catalog.register(custom.clone()).unwrap();
        assert_eq!(catalog.resolve("bge-m3").unwrap().dimensions, 1024);
        assert!(catalog.register(custom).is_err());
    }
}
