//! Pure Rust offline lightweight vector embedding (`LocalEmbedder`) with
//! deterministic feature hashing and i8 quantization.
//!
//! Zero external weights, zero network calls, zero extra crate dependencies, and
//! strictly byte-deterministic across macOS, Windows, and Linux.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::sync::{Arc, OnceLock, RwLock};

/// Default embedding dimension (`512` floats -> `512` bytes when quantized to `i8`).
pub const DEFAULT_EMBED_DIM: usize = 512;
/// Maximum supported embedding dimension.
pub const MAX_EMBED_DIM: usize = 4096;

const FNV_OFFSET_BASIS: u64 = 0xcbf2_9ce4_8422_2325;
const FNV_PRIME: u64 = 0x0000_0100_0000_01b3;
const SEED_BUCKET: u64 = 0x517c_c1b7_2722_0a95;
const SEED_SIGN: u64 = 0x9e37_79b9_7f4a_7c15;

const WEIGHT_CJK_1GRAM: f32 = 0.25;
const WEIGHT_CJK_2GRAM: f32 = 1.0;
const WEIGHT_CJK_3GRAM: f32 = 1.15;
const WEIGHT_WORD: f32 = 1.0;
const WEIGHT_EN_3GRAM: f32 = 0.7;
const WEIGHT_EN_4GRAM: f32 = 0.85;
const WEIGHT_PATH_SEGMENT: f32 = 1.15;
const WEIGHT_SYNONYM: f32 = 2.2;
const MAX_EN_NGRAM_WORD_LEN: usize = 48;

const STATIC_WORD_TABLE_MAGIC: &[u8; 8] = b"FSGWT001";

/// Return the stable model identifier for a hashed n-gram embedder dimension.
///
/// There are only `MAX_EMBED_DIM` possible identifiers. Each identifier is
/// allocated once and retained for the process lifetime, so repeated calls for
/// the same dimension return the same `&'static str` pointer.
pub fn hashed_char_ngram_model_id(dim: usize) -> &'static str {
    static IDS: [OnceLock<String>; MAX_EMBED_DIM] = [const { OnceLock::new() }; MAX_EMBED_DIM];
    let dim = dim.clamp(1, MAX_EMBED_DIM);
    IDS[dim - 1].get_or_init(|| format!("hashed-char-ngram-v2-{dim}d"))
}

fn parse_hashed_char_ngram_model_id(model_id: &str) -> Option<usize> {
    let suffix = model_id.strip_prefix("hashed-char-ngram-v2-")?;
    let dim = suffix.strip_suffix('d')?.parse::<usize>().ok()?;
    if !(1..=MAX_EMBED_DIM).contains(&dim) {
        return None;
    }
    (hashed_char_ngram_model_id(dim) == model_id).then_some(dim)
}

/// Pluggable offline local text embedder.
///
/// Implementations must be thread-safe, deterministic, and never perform
/// network requests or read/modify external harness configs.
pub trait LocalEmbedder: Send + Sync {
    /// Output vector dimensionality.
    fn dim(&self) -> usize;

    /// Compute an L2-normalized embedding vector for `text`.
    fn embed(&self, text: &str) -> Vec<f32>;

    /// Stable identifier for the embedding model/algorithm.
    fn model_id(&self) -> &'static str;
}

/// Default zero-dependency deterministic embedder combining:
/// - CJK 1/2/3-grams
/// - English `camelCase` / `snake_case` split subwords + 3/4-grams
/// - File path segments
/// - Static bilingual technical synonym normalization
/// - Sublinear TF (`1 + ln(tf)`) + dual-hash signed feature hashing + L2 normalization
#[derive(Debug, Clone)]
pub struct HashedCharNgramEmbedder {
    dim: usize,
}

impl HashedCharNgramEmbedder {
    /// Create an embedder with the default [`DEFAULT_EMBED_DIM`] (`512`) dimensions.
    pub fn new() -> Self {
        Self {
            dim: DEFAULT_EMBED_DIM,
        }
    }

    /// Create an embedder with a dimension count clamped to `1..=MAX_EMBED_DIM`.
    pub fn with_dim(dim: usize) -> Self {
        Self {
            dim: dim.clamp(1, MAX_EMBED_DIM),
        }
    }
}

impl Default for HashedCharNgramEmbedder {
    fn default() -> Self {
        Self::new()
    }
}

impl LocalEmbedder for HashedCharNgramEmbedder {
    fn dim(&self) -> usize {
        self.dim
    }

    fn embed(&self, text: &str) -> Vec<f32> {
        let mut out = vec![0.0_f32; self.dim];
        if text.trim().is_empty() {
            return out;
        }

        let counts = extract_feature_counts(text);
        if counts.is_empty() {
            return out;
        }

        for (feature, (tf, base_weight)) in counts {
            let tf_weight = 1.0_f32 + (tf as f32).ln();
            let weight = base_weight * tf_weight;
            let bucket = (hash_bytes_seeded(feature.as_bytes(), SEED_BUCKET) % (self.dim as u64))
                as usize;
            let sign = if (hash_bytes_seeded(feature.as_bytes(), SEED_SIGN) & 1) == 0 {
                1.0_f32
            } else {
                -1.0_f32
            };
            out[bucket] += sign * weight;
        }

        l2_normalize(&mut out);
        out
    }

    fn model_id(&self) -> &'static str {
        hashed_char_ngram_model_id(self.dim)
    }
}

/// Thread-safe cache of deterministic hashed n-gram embedders keyed by model ID.
///
/// The cache owns one `Arc` per supported dimension and can resolve either a
/// dimension or a generated `hashed-char-ngram-v2-{d}d` model ID. It does not
/// perform I/O or network requests.
#[derive(Debug, Default)]
pub struct EmbedderCache {
    embedders: RwLock<BTreeMap<&'static str, Arc<HashedCharNgramEmbedder>>>,
}

impl EmbedderCache {
    /// Create an empty embedder cache.
    pub fn new() -> Self {
        Self::default()
    }

    /// Get or create the hashed n-gram embedder for `dim`.
    pub fn get(&self, dim: usize) -> Arc<HashedCharNgramEmbedder> {
        let embedder = HashedCharNgramEmbedder::with_dim(dim);
        let model_id = embedder.model_id();

        if let Some(cached) = self
            .embedders
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(model_id)
            .cloned()
        {
            return cached;
        }

        let mut embedders = self
            .embedders
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        Arc::clone(
            embedders
                .entry(model_id)
                .or_insert_with(|| Arc::new(embedder)),
        )
    }

    /// Resolve a generated hashed n-gram model ID and return its cached embedder.
    pub fn get_by_model_id(&self, model_id: &str) -> Option<Arc<HashedCharNgramEmbedder>> {
        let dim = parse_hashed_char_ngram_model_id(model_id)?;
        Some(self.get(dim))
    }

    /// Resolve a generated model ID as a trait object for callers that use
    /// multiple local embedder implementations.
    pub fn get_dyn(&self, model_id: &str) -> Option<Arc<dyn LocalEmbedder>> {
        self.get_by_model_id(model_id)
            .map(|embedder| embedder as Arc<dyn LocalEmbedder>)
    }

    /// Number of cached hashed n-gram embedder instances.
    pub fn len(&self) -> usize {
        self.embedders
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .len()
    }

    /// Whether no embedders have been cached yet.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// Optional offline static quantized word-table embedder implementing [`LocalEmbedder`].
///
/// Loads a local binary word table (`FSGWT001` header + `dim: u32 LE` + `count: u32 LE` +
/// entries `[word_len: u16 LE, utf8 word bytes, i8[dim]]`). Never performs network requests;
/// the default engine embedder remains [`HashedCharNgramEmbedder`].
#[derive(Debug, Clone)]
pub struct StaticWordTableEmbedder {
    dim: usize,
    vectors: BTreeMap<String, Vec<i8>>,
}

impl StaticWordTableEmbedder {
    /// Load a quantized word table from `path`.
    pub fn load_from_file(path: &Path) -> Result<Self, String> {
        let bytes = fs::read(path)
            .map_err(|err| format!("read word table {}: {err}", path.display()))?;
        Self::from_bytes(&bytes)
    }

    /// Decode a quantized word table from raw bytes.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, String> {
        if bytes.len() < 16 || &bytes[0..8] != STATIC_WORD_TABLE_MAGIC {
            return Err("invalid static word table header".to_owned());
        }
        let dim = u32::from_le_bytes(bytes[8..12].try_into().unwrap()) as usize;
        let count = u32::from_le_bytes(bytes[12..16].try_into().unwrap()) as usize;
        if dim == 0 || dim > MAX_EMBED_DIM {
            return Err(format!("invalid static word table dimension: {dim}"));
        }
        let mut remaining = &bytes[16..];
        let mut vectors = BTreeMap::new();
        for _ in 0..count {
            let (len, rest) = remaining
                .split_first_chunk::<2>()
                .ok_or("truncated static word table entry length")?;
            let (word, rest) = rest
                .split_at_checked(usize::from(u16::from_le_bytes(*len)))
                .ok_or("truncated static word table entry payload")?;
            let (vector, rest) = rest
                .split_at_checked(dim)
                .ok_or("truncated static word table entry payload")?;
            let word = std::str::from_utf8(word)
                .map_err(|err| format!("invalid utf8 in word table: {err}"))?
                .to_ascii_lowercase();
            let vec_i8 = vector.iter().map(|&b| b as i8).collect();
            vectors.insert(word, vec_i8);
            remaining = rest;
        }
        Ok(Self { dim, vectors })
    }

    /// Number of loaded vocabulary terms.
    pub fn vocab_size(&self) -> usize {
        self.vectors.len()
    }
}

impl LocalEmbedder for StaticWordTableEmbedder {
    fn dim(&self) -> usize {
        self.dim
    }

    fn embed(&self, text: &str) -> Vec<f32> {
        let mut acc = vec![0.0_f32; self.dim];
        if text.trim().is_empty() || self.vectors.is_empty() {
            return acc;
        }
        let tokens = crate::tokenize::tokenize(text);
        let mut matched = 0usize;
        for tok in tokens {
            if let Some(vec_i8) = self.vectors.get(&tok) {
                for (dst, &val) in acc.iter_mut().zip(vec_i8.iter()) {
                    *dst += f32::from(val);
                }
                matched += 1;
            }
        }
        if matched > 0 {
            l2_normalize(&mut acc);
        }
        acc
    }

    fn model_id(&self) -> &'static str {
        "static-word-table-i8-v1"
    }
}

/// Quantize a floating-point embedding vector into signed 8-bit bytes (`[-127, 127]`)
/// and return `(vec_blob, vec_norm)`, where `vec_norm` is the Euclidean L2 norm of the
/// quantized `i8` vector (`0.0` for zero vectors).
pub fn quantize_i8(vec: &[f32]) -> (Vec<u8>, f64) {
    if vec.is_empty() {
        return (Vec::new(), 0.0);
    }

    let max_abs = vec
        .iter()
        .copied()
        .filter(|v| v.is_finite())
        .map(f32::abs)
        .fold(0.0_f32, f32::max);

    if max_abs <= 1e-12 {
        return (vec![0_u8; vec.len()], 0.0);
    }

    let mut blob = Vec::with_capacity(vec.len());
    let mut norm_sq = 0.0_f64;
    for &val in vec {
        let clean = if val.is_finite() { val } else { 0.0_f32 };
        let q = ((clean / max_abs) * 127.0_f32)
            .round()
            .clamp(-127.0_f32, 127.0_f32) as i8;
        blob.push(q as u8);
        let qf = f64::from(q);
        norm_sq += qf * qf;
    }

    (blob, norm_sq.sqrt())
}

/// Decode a quantized `i8` `vec_blob` and `vec_norm` back into an L2-normalized `f32` vector.
pub fn dequantize_i8(blob: &[u8], vec_norm: f64) -> Vec<f32> {
    if blob.is_empty() {
        return Vec::new();
    }
    if !vec_norm.is_finite() || vec_norm <= 1e-12 {
        return vec![0.0_f32; blob.len()];
    }

    blob.iter()
        .map(|&byte| (f64::from(byte as i8) / vec_norm) as f32)
        .collect()
}

/// Compute L2 norm of an `f32` slice.
pub fn l2_norm(vec: &[f32]) -> f64 {
    let sum_sq: f64 = vec
        .iter()
        .copied()
        .filter(|v| v.is_finite())
        .map(|v| {
            let vf = f64::from(v);
            vf * vf
        })
        .sum();
    sum_sq.sqrt()
}

/// Compute cosine similarity between two `f32` vectors.
pub fn cosine_similarity(a: &[f32], b: &[f32]) -> f32 {
    if a.is_empty() || a.len() != b.len() {
        return 0.0;
    }
    let mut dot = 0.0_f64;
    let mut norm_a = 0.0_f64;
    let mut norm_b = 0.0_f64;
    for (&va, &vb) in a.iter().zip(b.iter()) {
        if !va.is_finite() || !vb.is_finite() {
            continue;
        }
        let fa = f64::from(va);
        let fb = f64::from(vb);
        dot += fa * fb;
        norm_a += fa * fa;
        norm_b += fb * fb;
    }
    let denom = norm_a.sqrt() * norm_b.sqrt();
    if denom <= 1e-12 {
        0.0
    } else {
        (dot / denom).clamp(-1.0, 1.0) as f32
    }
}

/// Compute cosine similarity between a query `f32` vector and a quantized `i8` `(blob, vec_norm)`.
pub fn cosine_similarity_quantized(query_vec: &[f32], blob: &[u8], vec_norm: f64) -> f64 {
    if query_vec.is_empty()
        || blob.len() != query_vec.len()
        || !vec_norm.is_finite()
        || vec_norm <= 1e-12
    {
        return 0.0;
    }
    let mut dot = 0.0_f64;
    let mut q_norm_sq = 0.0_f64;
    for (&q, &b) in query_vec.iter().zip(blob.iter()) {
        if !q.is_finite() {
            continue;
        }
        let qf = f64::from(q);
        let bf = f64::from(b as i8);
        dot += qf * bf;
        q_norm_sq += qf * qf;
    }
    let denom = q_norm_sq.sqrt() * vec_norm;
    if denom <= 1e-12 {
        0.0
    } else {
        (dot / denom).clamp(-1.0, 1.0)
    }
}

/// Integer dot product over the common prefix of two quantized `i8` vectors.
#[inline]
pub fn dot_product_i8(a: &[i8], b: &[i8]) -> i32 {
    // Scan the common prefix in order, including for unequal slices. This
    // loop runs once per candidate, including on unoptimized desktop builds.
    let len = a.len().min(b.len());
    let mut sum = 0;
    let mut i = 0;
    while i < len {
        sum += i32::from(a[i]) * i32::from(b[i]);
        i += 1;
    }
    sum
}

/// Fast cosine similarity between two pre-quantized `i8` vectors using integer dot product.
#[inline]
pub fn cosine_similarity_i8(query_q: &[i8], query_norm: f64, doc_q: &[i8], doc_norm: f64) -> f64 {
    if query_q.is_empty()
        || query_q.len() != doc_q.len()
        || !query_norm.is_finite()
        || !doc_norm.is_finite()
        || query_norm <= 1e-12
        || doc_norm <= 1e-12
    {
        return 0.0;
    }
    let dot = f64::from(dot_product_i8(query_q, doc_q));
    (dot / (query_norm * doc_norm)).clamp(-1.0, 1.0)
}

fn l2_normalize(vec: &mut [f32]) {
    let norm = l2_norm(vec);
    if norm <= 1e-12 {
        vec.fill(0.0);
        return;
    }
    let inv = (1.0_f64 / norm) as f32;
    for v in vec.iter_mut() {
        *v *= inv;
    }
}

fn splitmix64(mut x: u64) -> u64 {
    x = x.wrapping_add(0x9e37_79b9_7f4a_7c15);
    x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    x ^ (x >> 31)
}

fn hash_bytes_seeded(bytes: &[u8], seed: u64) -> u64 {
    let mut h = FNV_OFFSET_BASIS ^ seed;
    for &b in bytes {
        h ^= u64::from(b);
        h = h.wrapping_mul(FNV_PRIME);
    }
    splitmix64(h)
}

fn is_cjk(c: char) -> bool {
    matches!(c as u32, 0x3400..=0x4dbf | 0x4e00..=0x9fff | 0xf900..=0xfaff)
}

fn add_feature(map: &mut BTreeMap<String, (u32, f32)>, key: String, base_weight: f32) {
    map.entry(key)
        .and_modify(|(tf, w)| {
            *tf = tf.saturating_add(1);
            if base_weight > *w {
                *w = base_weight;
            }
        })
        .or_insert((1, base_weight));
}

fn extract_feature_counts(text: &str) -> BTreeMap<String, (u32, f32)> {
    let mut features = BTreeMap::new();
    let mut idx = 0usize;
    let bytes = text.as_bytes();

    while idx < bytes.len() {
        let ch = text[idx..].chars().next().expect("valid utf8 boundary");
        if ch.is_whitespace() {
            idx += ch.len_utf8();
            continue;
        }
        if is_cjk(ch) {
            let start = idx;
            while idx < bytes.len() {
                let next = text[idx..].chars().next().expect("valid utf8 boundary");
                if !is_cjk(next) {
                    break;
                }
                idx += next.len_utf8();
            }
            extract_cjk_features(&text[start..idx], &mut features);
        } else {
            let start = idx;
            while idx < bytes.len() {
                let next = text[idx..].chars().next().expect("valid utf8 boundary");
                if next.is_whitespace() || is_cjk(next) {
                    break;
                }
                idx += next.len_utf8();
            }
            extract_ascii_span_features(&text[start..idx], &mut features);
        }
    }

    features
}

fn is_cjk_stopword(c: char) -> bool {
    matches!(
        c,
        '的' | '了' | '在' | '是' | '我' | '有' | '和' | '就' | '不' | '人' | '都' | '一' | '个'
            | '上' | '也' | '很' | '到' | '说' | '要' | '去' | '你' | '会' | '着' | '没' | '看'
            | '好' | '这' | '那' | '里' | '把' | '被' | '给' | '让' | '还' | '吗' | '呢' | '啊'
            | '吧' | '之' | '与' | '及' | '而' | '但' | '又' | '已' | '再'
    )
}

fn is_en_stopword(word: &str) -> bool {
    matches!(
        word,
        "a" | "an"
            | "the"
            | "and"
            | "or"
            | "but"
            | "if"
            | "in"
            | "on"
            | "at"
            | "to"
            | "for"
            | "of"
            | "with"
            | "by"
            | "from"
            | "as"
            | "is"
            | "are"
            | "was"
            | "were"
            | "be"
            | "been"
            | "being"
            | "it"
            | "its"
            | "this"
            | "that"
            | "these"
            | "those"
            | "do"
            | "does"
            | "did"
            | "have"
            | "has"
            | "had"
            | "will"
            | "would"
            | "can"
            | "could"
            | "should"
            | "not"
            | "no"
            | "so"
            | "we"
            | "you"
            | "i"
            | "my"
            | "our"
            | "your"
    )
}

fn extract_cjk_features(run: &str, features: &mut BTreeMap<String, (u32, f32)>) {
    let chars: Vec<char> = run.chars().collect();
    if chars.is_empty() {
        return;
    }

    // Drop noisy CJK 1-grams for multi-character runs; only keep standalone non-stopword 1-grams.
    if chars.len() == 1 {
        let c = chars[0];
        if !is_cjk_stopword(c) {
            add_feature(features, format!("c1:{c}"), WEIGHT_CJK_1GRAM);
        }
        return;
    }

    let mut buf = String::with_capacity(12);
    for pair in chars.windows(2) {
        if is_cjk_stopword(pair[0]) && is_cjk_stopword(pair[1]) {
            continue;
        }
        buf.clear();
        buf.push(pair[0]);
        buf.push(pair[1]);
        add_feature(features, format!("c2:{buf}"), WEIGHT_CJK_2GRAM);
        if let Some(syn) = lookup_synonym(&buf) {
            add_feature(features, format!("syn:{syn}"), WEIGHT_SYNONYM);
        }
    }

    for tri in chars.windows(3) {
        buf.clear();
        buf.push(tri[0]);
        buf.push(tri[1]);
        buf.push(tri[2]);
        add_feature(features, format!("c3:{buf}"), WEIGHT_CJK_3GRAM);
        if let Some(syn) = lookup_synonym(&buf) {
            add_feature(features, format!("syn:{syn}"), WEIGHT_SYNONYM);
        }
    }
}

fn extract_ascii_span_features(span: &str, features: &mut BTreeMap<String, (u32, f32)>) {
    let trimmed = span.trim_matches(|c: char| {
        !c.is_ascii_alphanumeric() && !matches!(c, '/' | '\\' | '_' | '-' | '.')
    });
    if trimmed.is_empty() {
        return;
    }

    if trimmed.contains('/') || trimmed.contains('\\') {
        for raw_seg in trimmed.split(['/', '\\']) {
            let seg = raw_seg.trim_matches(|c: char| {
                !c.is_ascii_alphanumeric() && !matches!(c, '_' | '-' | '.')
            });
            if seg.is_empty() || seg == "." || seg == ".." {
                continue;
            }
            let lower = seg.to_ascii_lowercase();
            if matches!(lower.as_str(), "http:" | "https:" | "file:" | "ws:" | "wss:") {
                continue;
            }
            add_feature(features, format!("p:{lower}"), WEIGHT_PATH_SEGMENT);
            extract_identifier_features(seg, features);
        }
        return;
    }

    extract_identifier_features(trimmed, features);
}

fn extract_identifier_features(token: &str, features: &mut BTreeMap<String, (u32, f32)>) {
    for raw_piece in token.split(|c: char| !c.is_ascii_alphanumeric()) {
        if raw_piece.is_empty() {
            continue;
        }
        let subwords = split_camel_case(raw_piece);
        if subwords.len() > 1 && raw_piece.len() <= 64 {
            let whole = raw_piece.to_ascii_lowercase();
            add_feature(features, format!("w:{whole}"), WEIGHT_WORD);
            if let Some(syn) = lookup_synonym(&whole) {
                add_feature(features, format!("syn:{syn}"), WEIGHT_SYNONYM);
            }
        }
        for sub in subwords {
            emit_subword_features(&sub, features);
        }
    }
}

fn emit_subword_features(sub: &str, features: &mut BTreeMap<String, (u32, f32)>) {
    if sub.is_empty() || is_en_stopword(sub) {
        return;
    }
    add_feature(features, format!("w:{sub}"), WEIGHT_WORD);
    if let Some(syn) = lookup_synonym(sub) {
        add_feature(features, format!("syn:{syn}"), WEIGHT_SYNONYM);
    }

    if sub.len() < 3 || sub.bytes().all(|b| b.is_ascii_digit()) {
        return;
    }

    let capped = &sub.as_bytes()[..sub.len().min(MAX_EN_NGRAM_WORD_LEN)];
    for tri in capped.windows(3) {
        let s = std::str::from_utf8(tri).expect("ascii");
        add_feature(features, format!("n3:{s}"), WEIGHT_EN_3GRAM);
    }
    for quad in capped.windows(4) {
        let s = std::str::from_utf8(quad).expect("ascii");
        add_feature(features, format!("n4:{s}"), WEIGHT_EN_4GRAM);
    }
}

fn split_camel_case(piece: &str) -> Vec<String> {
    let bytes = piece.as_bytes();
    if bytes.is_empty() {
        return Vec::new();
    }
    let mut parts = Vec::new();
    let mut start = 0usize;
    for i in 1..bytes.len() {
        let prev = bytes[i - 1];
        let curr = bytes[i];
        let next = bytes.get(i + 1).copied();

        let lower_or_digit_to_upper =
            (prev.is_ascii_lowercase() || prev.is_ascii_digit()) && curr.is_ascii_uppercase();
        let acronym_boundary = prev.is_ascii_uppercase()
            && curr.is_ascii_uppercase()
            && next.is_some_and(|n| n.is_ascii_lowercase());

        if lower_or_digit_to_upper || acronym_boundary {
            if i > start {
                parts.push(piece[start..i].to_ascii_lowercase());
            }
            start = i;
        }
    }
    if start < bytes.len() {
        parts.push(piece[start..].to_ascii_lowercase());
    }
    parts
}

/// Static bilingual (CN/EN) technical synonym normalization table.
///
/// All CJK entries are 2 or 3 characters so they match extracted CJK 2/3-grams directly;
/// all ASCII entries are lowercase so they match normalized English subwords.
pub fn lookup_synonym(term: &str) -> Option<&'static str> {
    match term {
        // Search / Recall / Retrieval
        "检索" | "搜索" | "查询" | "查找" | "召回" | "search" | "recall" | "query" | "lookup"
        | "find" | "bm25" | "fts" | "fts5" => Some("search"),

        // Error / Panic / Failure
        "报错" | "错误" | "异常" | "失败" | "崩溃" | "故障" | "error" | "errors" | "err"
        | "panic" | "panicked" | "panicking" | "fail" | "failed" | "failure" | "exception"
        | "crash" | "fatal" | "bug" => Some("error"),

        // Migration / Upgrade / Backfill
        "迁移" | "升级" | "回填" | "兼容" | "migration" | "migrate" | "migrating" | "upgrade"
        | "upgrading" | "backfill" | "schema" => Some("migration"),

        // Fold / Truncate / Compact / Digest
        "折叠" | "截断" | "压缩" | "精简" | "摘要" | "卡片" | "fold" | "folded" | "folding"
        | "truncate" | "truncated" | "truncation" | "clip" | "clipped" | "compact"
        | "compress" | "digest" | "summary" | "summarize" => Some("fold"),

        // Index / Scan / Parse
        "索引" | "重建" | "扫描" | "解析" | "index" | "indexing" | "indexed" | "reindex"
        | "scan" | "parse" => Some("index"),

        // Vector / Semantic / Embedding / RRF
        "向量" | "语义" | "嵌入" | "相似度" | "余弦" | "vector" | "vec" | "semantic"
        | "embed" | "embedding" | "embeddings" | "cosine" | "similarity" | "rrf" | "hybrid" => {
            Some("semantic")
        }

        // Context / Token / Budget / Window
        "上下文" | "预算" | "窗口" | "令牌" | "token" | "tokens" | "context" | "window"
        | "budget" | "prompt" => Some("context"),

        // Session / Conversation / Turn
        "会话" | "对话" | "轮次" | "转录" | "session" | "sessions" | "conversation" | "turn"
        | "turns" | "transcript" | "history" => Some("session"),

        // Workspace / Project / Directory
        "工作区" | "项目" | "目录" | "仓库" | "workspace" | "workspaces" | "project" | "repo"
        | "repository" | "cwd" | "dir" => Some("workspace"),

        // File / Path / Patch / Diff
        "文件" | "路径" | "代码" | "补丁" | "改动" | "file" | "files" | "path" | "paths"
        | "touched" | "patch" | "diff" | "edit" => Some("file"),

        // Tool / Command / Exec
        "工具" | "调用" | "命令" | "执行" | "tool" | "tools" | "call" | "exec" | "command"
        | "bash" | "shell" => Some("tool"),

        // Test / Verify / Lint
        "测试" | "验证" | "单测" | "断言" | "test" | "tests" | "testing" | "verify"
        | "verification" | "assert" | "clippy" | "lint" => Some("test"),

        // Database / SQLite / Table
        "数据库" | "sqlite" | "db" | "database" | "sql" | "table" | "wal" => Some("db"),

        // Fix / Resolve / Optimize
        "修复" | "解决" | "修正" | "优化" | "fix" | "fixed" | "resolve" | "resolved"
        | "optimize" => Some("fix"),

        // Build / Compile
        "编译" | "构建" | "打包" | "build" | "compile" | "cargo" | "pnpm" | "npm" | "vite"
        | "tsc" => Some("build"),

        // Network / Federation / RPC
        "网络" | "联邦" | "同步" | "请求" | "network" | "federation" | "federated" | "sync"
        | "http" | "ws" | "websocket" | "mcp" | "rpc" => Some("network"),

        // Timeout / Deadlock / Hang / Latency
        "超时" | "卡死" | "死锁" | "阻塞" | "缓慢" | "延迟" | "timeout" | "timedout"
        | "deadlock" | "hang" | "freeze" | "stall" | "slow" | "latency" => Some("timeout"),

        // Auth / Permission / Security / Redaction
        "权限" | "鉴权" | "认证" | "脱敏" | "密钥" | "auth" | "permission"
        | "forbidden" | "unauthorized" | "credential" | "credentials" | "secret"
        | "secrets" | "redact" | "redaction" | "sanitize" => Some("auth"),

        // Cache / Memory / Leak / OOM
        "缓存" | "内存" | "泄漏" | "溢出" | "cache" | "cached" | "stale" | "invalidate"
        | "memory" | "oom" | "leak" | "rss" => Some("cache"),

        // Concurrency / Lock / Race
        "并发" | "竞态" | "锁" | "线程" | "race" | "mutex" | "rwlock" | "lock" | "thread"
        | "async" | "tokio" => Some("concurrency"),

        // Pagination / Cursor / Scroll
        "分页" | "游标" | "翻页" | "滚动" | "pagination" | "paginate" | "cursor" | "offset"
        | "limit" | "scroll" => Some("pagination"),

        // Serialize / Decode / Format
        "解码" | "反序" | "序列化" | "格式" | "decode" | "encode" | "serialize"
        | "deserialize" | "serde" | "json" | "jsonl" => Some("serde"),

        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_embedder_is_deterministic_512d_and_unit_normalized() {
        let embedder = HashedCharNgramEmbedder::default();
        assert_eq!(DEFAULT_EMBED_DIM, 512);
        assert_eq!(embedder.dim(), DEFAULT_EMBED_DIM);
        assert!(std::ptr::eq(
            embedder.model_id(),
            hashed_char_ngram_model_id(DEFAULT_EMBED_DIM)
        ));
        assert_eq!(embedder.model_id(), "hashed-char-ngram-v2-512d");

        let sample = "修复 crates/flock-sessiongraph/src/write.rs 的 v4->v5 迁移报错 panic";
        let v1 = embedder.embed(sample);
        let v2 = embedder.embed(sample);
        assert_eq!(v1.len(), 512);
        assert_eq!(v1, v2);

        let norm = l2_norm(&v1);
        assert!((norm - 1.0).abs() < 1e-5, "expected unit norm, got {norm}");

        let empty = embedder.embed("   \n\t ");
        assert_eq!(empty.len(), 512);
        assert!(empty.iter().all(|&x| x == 0.0));
    }

    #[test]
    fn model_ids_are_stable_and_match_the_clamped_dimension() {
        for (requested, dim) in [
            (0, 1),
            (1, 1),
            (256, 256),
            (512, 512),
            (1024, 1024),
            (4096, 4096),
            (4097, 4096),
            (usize::MAX, 4096),
        ] {
            let embedder = HashedCharNgramEmbedder::with_dim(requested);
            assert_eq!(embedder.dim(), dim);
            assert_eq!(embedder.embed("hello").len(), dim);
            assert_eq!(embedder.model_id(), format!("hashed-char-ngram-v2-{dim}d"));
            assert!(std::ptr::eq(
                hashed_char_ngram_model_id(requested),
                embedder.model_id()
            ));
            let other = HashedCharNgramEmbedder::with_dim(dim);
            assert!(std::ptr::eq(embedder.model_id(), other.model_id()));
        }
    }

    #[test]
    fn cache_reuses_only_canonical_model_ids_across_threads() {
        let cache = EmbedderCache::new();
        for invalid in [
            "hashed-char-ngram-v2-0d",
            "hashed-char-ngram-v2-4097d",
            "hashed-char-ngram-v2-0256d",
            "hashed-char-ngram-v2-+256d",
            "hashed-char-ngram-v2-256",
            "hashed-char-ngram-v2-256d ",
            "hashed-char-ngram-v2-18446744073709551616d",
            "hashed-char-ngram-v1-512d",
            "",
            "static-word-table-i8-v1",
        ] {
            assert!(cache.get_by_model_id(invalid).is_none());
            assert!(cache.get_dyn(invalid).is_none());
        }
        assert!(cache.is_empty());
        std::thread::scope(|scope| {
            let threads: Vec<_> = (0..4)
                .map(|_| {
                    scope.spawn(|| cache.get_by_model_id("hashed-char-ngram-v2-256d").unwrap())
                })
                .collect();
            let first = cache.get(256);
            for thread in threads {
                assert!(Arc::ptr_eq(&first, &thread.join().unwrap()));
            }
            let other = cache.get(1024);
            assert_ne!(first.model_id(), other.model_id());
            assert!(!Arc::ptr_eq(&first, &other));
            let dynamic = cache.get_dyn(first.model_id()).unwrap();
            assert!(Arc::ptr_eq(&dynamic, &(first as Arc<dyn LocalEmbedder>)));
        });
        assert_eq!(cache.len(), 2);
    }

    #[test]
    fn cache_clamps_dimensions_but_never_aliases_out_of_range_ids() {
        let cache = EmbedderCache::new();
        for (requested, dim) in [(0, 1), (usize::MAX, MAX_EMBED_DIM)] {
            let first = cache.get(requested);
            assert_eq!(first.dim(), dim);
            assert!(Arc::ptr_eq(&first, &cache.get(dim)));
            let by_id = cache.get_by_model_id(first.model_id()).unwrap();
            assert!(Arc::ptr_eq(&first, &by_id));
            assert!(
                cache
                    .get_dyn(&format!("hashed-char-ngram-v2-{requested}d"))
                    .is_none()
            );
        }
        assert_eq!(cache.len(), 2);
    }

    #[test]
    fn static_word_table_checks_dimensions_and_truncated_entries() {
        let header = |dim: u32, count: u32| {
            let mut bytes = STATIC_WORD_TABLE_MAGIC.to_vec();
            bytes.extend_from_slice(&dim.to_le_bytes());
            bytes.extend_from_slice(&count.to_le_bytes());
            bytes
        };
        for dim in [0, MAX_EMBED_DIM as u32 + 1, u32::MAX] {
            assert!(StaticWordTableEmbedder::from_bytes(&header(dim, 0)).is_err());
        }
        let mut full = header(MAX_EMBED_DIM as u32, 1);
        full.extend_from_slice(&[1, 0, b'a']);
        full.resize(full.len() + MAX_EMBED_DIM, 1);
        let table = StaticWordTableEmbedder::from_bytes(&full).unwrap();
        assert_eq!(table.dim(), MAX_EMBED_DIM);
        assert_eq!(table.model_id(), "static-word-table-i8-v1");
        assert_eq!(table.vocab_size(), 1);
        assert!(StaticWordTableEmbedder::from_bytes(&full[..full.len() - 1]).is_err());
        let mut bytes = header(4, u32::MAX);
        assert!(StaticWordTableEmbedder::from_bytes(&bytes).is_err());
        bytes.extend_from_slice(&u16::MAX.to_le_bytes());
        assert!(StaticWordTableEmbedder::from_bytes(&bytes).is_err());
        let mut bytes = header(4, 1);
        bytes.extend_from_slice(&[1, 0, b'a', 1, 2, 3]);
        assert!(StaticWordTableEmbedder::from_bytes(&bytes).is_err());
    }

    #[test]
    fn integer_dot_handles_signed_extremes_and_empty_prefixes() {
        let a = [i8::MIN, i8::MAX, i8::MIN, i8::MAX];
        let b = [i8::MAX, i8::MIN, i8::MIN, i8::MAX];
        assert_eq!(dot_product_i8(&[], &[]), 0);
        assert_eq!(dot_product_i8(&a, &[]), 0);
        assert_eq!(dot_product_i8(&[], &b), 0);
        assert_eq!(dot_product_i8(&a, &b[..2]), -32_512);
        assert_eq!(dot_product_i8(&a[..3], &b), -16_128);
        assert_eq!(dot_product_i8(&a, &b), 1);
        assert_eq!(
            dot_product_i8(&[i8::MIN; MAX_EMBED_DIM], &[i8::MIN; MAX_EMBED_DIM]),
            16_384 * MAX_EMBED_DIM as i32
        );
    }

    #[test]
    fn integer_dot_matches_ordered_zip_for_mixed_signs_and_unequal_lengths() {
        let a: Vec<i8> = (0..MAX_EMBED_DIM).map(|i| i as i8).collect();
        let b: Vec<i8> = (0..MAX_EMBED_DIM).map(|i| (i * 37 + 5) as i8).collect();
        for n in [0, 1, 7, 511, 512, 513, MAX_EMBED_DIM] {
            let expected: i32 = a[..n]
                .iter()
                .zip(&b)
                .map(|(&x, &y)| i32::from(x) * i32::from(y))
                .sum();
            assert_eq!(dot_product_i8(&a[..n], &b), expected);
            assert_eq!(dot_product_i8(&a, &b[..n]), expected);
            assert_eq!(dot_product_i8(&a[..n], &b[..n]), expected);
        }
        assert_eq!(cosine_similarity_i8(&a, 1.0, &b[..511], 1.0), 0.0);
    }

    #[test]
    fn quantize_and_dequantize_preserve_cosine_and_512_byte_layout() {
        let embedder = HashedCharNgramEmbedder::default();
        let a = embedder.embed("session_digest RRF hybrid search recall");
        let b = embedder.embed("session_digest hybrid search BM25");
        let c = embedder.embed("unrelated banana smoothie recipe");

        let (blob_a, norm_a) = quantize_i8(&a);
        let (blob_b, norm_b) = quantize_i8(&b);
        let (blob_c, norm_c) = quantize_i8(&c);
        assert_eq!(blob_a.len(), 512);
        assert!(norm_a > 0.0);

        let dec_a = dequantize_i8(&blob_a, norm_a);
        let dec_b = dequantize_i8(&blob_b, norm_b);
        assert!((l2_norm(&dec_a) - 1.0).abs() < 1e-5);

        let cos_exact = cosine_similarity(&a, &b);
        let cos_deq = cosine_similarity(&dec_a, &dec_b);
        let cos_quant = cosine_similarity_quantized(&a, &blob_b, norm_b) as f32;
        assert!(
            (cos_exact - cos_deq).abs() < 0.02,
            "exact={cos_exact}, deq={cos_deq}"
        );
        assert!(
            (cos_exact - cos_quant).abs() < 0.02,
            "exact={cos_exact}, quant={cos_quant}"
        );

        let cos_unrelated = cosine_similarity_quantized(&a, &blob_c, norm_c) as f32;
        assert!(
            cos_quant > cos_unrelated + 0.2,
            "related={cos_quant} should beat unrelated={cos_unrelated}"
        );

        let (zero_blob, zero_norm) = quantize_i8(&vec![0.0_f32; 512]);
        assert_eq!(zero_blob.len(), 512);
        assert_eq!(zero_norm, 0.0);
        assert_eq!(cosine_similarity_quantized(&a, &zero_blob, zero_norm), 0.0);
    }

    #[test]
    fn static_word_table_embedder_decodes_and_embeds_offline() {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(STATIC_WORD_TABLE_MAGIC);
        bytes.extend_from_slice(&4u32.to_le_bytes());
        bytes.extend_from_slice(&2u32.to_le_bytes());
        for (word, vec) in [("rust", [100i8, 0, 0, 0]), ("cargo", [90i8, 40, 0, 0])] {
            bytes.extend_from_slice(&(word.len() as u16).to_le_bytes());
            bytes.extend_from_slice(word.as_bytes());
            bytes.extend_from_slice(&vec.iter().map(|&x| x as u8).collect::<Vec<_>>());
        }
        let table = StaticWordTableEmbedder::from_bytes(&bytes).unwrap();
        assert_eq!(table.dim(), 4);
        assert_eq!(table.vocab_size(), 2);
        assert_eq!(table.model_id(), "static-word-table-i8-v1");
        let v1 = table.embed("rust");
        let v2 = table.embed("cargo");
        assert!(cosine_similarity(&v1, &v2) > 0.8);
        assert!(table.embed("unknownword").iter().all(|&x| x == 0.0));
    }

    #[test]
    fn bilingual_synonyms_and_camel_snake_path_splitting_work() {
        let embedder = HashedCharNgramEmbedder::default();

        let zh_search = embedder.embed("历史对话检索");
        let en_search = embedder.embed("conversation history search recall");
        let unrelated = embedder.embed("css animation gradient border");
        assert!(
            cosine_similarity(&zh_search, &en_search)
                > cosine_similarity(&zh_search, &unrelated) + 0.15
        );

        let zh_err = embedder.embed("编译报错失败");
        let en_err = embedder.embed("cargo build panic failed error");
        assert!(cosine_similarity(&zh_err, &en_err) > 0.2);

        let camel = embedder.embed("HashedCharNgramEmbedder");
        let split = embedder.embed("hashed char ngram embedder");
        assert!(cosine_similarity(&camel, &split) > 0.8);

        let path_a = embedder.embed("crates/flock-sessiongraph/src/query.rs");
        let path_b = embedder.embed("query.rs sessiongraph");
        assert!(cosine_similarity(&path_a, &path_b) > 0.35);
    }

    #[test]
    fn pluggable_trait_supports_custom_embedder() {
        struct ConstEmbedder;
        impl LocalEmbedder for ConstEmbedder {
            fn dim(&self) -> usize {
                4
            }
            fn embed(&self, _text: &str) -> Vec<f32> {
                vec![0.5, 0.5, 0.5, 0.5]
            }
            fn model_id(&self) -> &'static str {
                "const-4"
            }
        }

        let custom: Box<dyn LocalEmbedder> = Box::new(ConstEmbedder);
        assert_eq!(custom.dim(), 4);
        assert_eq!(custom.model_id(), "const-4");
        assert_eq!(custom.embed("anything"), vec![0.5, 0.5, 0.5, 0.5]);
    }
}
