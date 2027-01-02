//! Process-wide CPU sessions. The sidecar resolves a provider per operation,
//! so a weak reference alone would reload the entire graph on each request.

use super::{
    Arc, EmbedError, Engine, LoadedEngine, ModelSpec, Mutex, Path, Pooling, Result, checked_file,
    model_dir,
};
use std::{collections::VecDeque, path::PathBuf, sync::Mutex as StdMutex, time::SystemTime};

// Keep both bundled models warm, but bound resident weights when switching
// between many user-selected directories. Eviction doesn't stop in-flight work.
const CAPACITY: usize = 2;
static CACHE: StdMutex<VecDeque<Entry>> = StdMutex::new(VecDeque::new());
// A second simultaneous graph initialization can double peak memory usage.
// Warm hits never wait for this gate or for another session's inference.
static INITIALIZING: Mutex<()> = Mutex::const_new(());

struct Entry {
    key: Key,
    engine: Arc<LoadedEngine>,
}

#[derive(PartialEq, Eq)]
struct Key {
    dir: PathBuf,
    model_file: String,
    dimensions: usize,
    pooling: Pooling,
    expected: [Option<String>; 3],
    files: [Stamp; 3],
}

#[derive(PartialEq, Eq)]
struct Stamp {
    size: u64,
    modified: SystemTime,
    #[cfg(windows)]
    created: SystemTime,
    #[cfg(unix)]
    identity: (u64, u64, i64, i64),
}

struct Source {
    home: PathBuf,
    local_dir: Option<PathBuf>,
    spec: ModelSpec,
}

impl Source {
    fn key(&self) -> Result<Key> {
        let spec = &self.spec;
        let dir = match &self.local_dir {
            Some(dir) => dir.clone(),
            None => model_dir(&self.home, &spec.id)?,
        };
        let stamp = |name: &str| -> Result<Stamp> {
            let (_, meta) = checked_file(&dir, name).inspect_err(|_| invalidate(&dir))?;
            Ok(Stamp {
                size: meta.len(),
                modified: meta.modified()?,
                #[cfg(windows)]
                created: meta.created()?,
                #[cfg(unix)]
                identity: {
                    use std::os::unix::fs::MetadataExt;
                    (meta.dev(), meta.ino(), meta.ctime(), meta.ctime_nsec())
                },
            })
        };
        let files = [
            stamp(&spec.model_file)?,
            stamp("tokenizer.json")?,
            stamp("config.json")?,
        ];
        Ok(Key {
            dir,
            model_file: spec.model_file.clone(),
            dimensions: spec.dimensions,
            pooling: spec.pooling,
            expected: spec.files().map(|(_, digest)| digest.map(str::to_owned)),
            files,
        })
    }
}

fn lookup(key: &Key) -> Option<Arc<LoadedEngine>> {
    let mut cache = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    let index = cache.iter().position(|entry| entry.key == *key)?;
    let entry = cache.remove(index)?;
    let hit = entry.engine.clone();
    cache.push_front(entry);
    Some(hit)
}

pub(in crate::embed) fn invalidate(dir: &Path) {
    let removed = {
        let mut cache = CACHE.lock().unwrap_or_else(|e| e.into_inner());
        cache
            .iter()
            .position(|entry| entry.key.dir == dir)
            .and_then(|i| cache.remove(i))
    };
    // Releasing an ORT session can be expensive. Never do it under the cache lock.
    drop(removed);
}

pub(super) async fn load(
    home: &Path,
    local_dir: Option<&Path>,
    spec: &ModelSpec,
) -> Result<Arc<LoadedEngine>> {
    spec.validate()?;
    let source = Source {
        home: home.to_owned(),
        local_dir: local_dir.map(Path::to_owned),
        spec: spec.clone(),
    };
    let failed = |_| EmbedError::Onnx("initialization worker failed");
    let (source, hit) = tokio::task::spawn_blocking(move || -> Result<_> {
        let key = source.key()?;
        Ok((source, lookup(&key)))
    })
    .await
    .map_err(failed)??;
    if let Some(hit) = hit {
        return Ok(hit);
    }
    let gate = INITIALIZING.lock().await;
    tokio::task::spawn_blocking(move || {
        // Retain the gate even when the caller cancels the awaiting future.
        let _gate = gate;
        let key = source.key()?;
        if let Some(hit) = lookup(&key) {
            return Ok(hit);
        }
        invalidate(&key.dir);
        let engine = Arc::new(Engine::load(&key.dir, &source.spec)?);
        if source.key()? != key {
            return Err(EmbedError::Onnx(
                "model files changed during initialization",
            ));
        }
        let evicted = {
            let mut cache = CACHE.lock().unwrap_or_else(|e| e.into_inner());
            cache.push_front(Entry {
                key,
                engine: engine.clone(),
            });
            if cache.len() > CAPACITY {
                cache.pop_back()
            } else {
                None
            }
        };
        drop(evicted);
        Ok(engine)
    })
    .await
    .map_err(failed)?
}
