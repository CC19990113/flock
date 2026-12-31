//! Optional, resumable local inference for explicitly selected historical digests.
//! The SessionGraph database remains read-only. A digest ID can be reused on rebuild.
use super::*;
use rusqlite::OptionalExtension;

impl Config {
    pub(super) fn history_generation(&self) -> String {
        blake3::hash(
            json!(["history-v1", self.generation(), self.history_workspaces])
                .to_string()
                .as_bytes(),
        )
        .to_hex()
        .to_string()
    }
}
fn partition(workspace: &str) -> String {
    blake3::hash(workspace.as_bytes()).to_hex().to_string()
}
fn fingerprint(text: &str) -> String {
    blake3::hash(text.as_bytes()).to_hex().to_string()
}
fn current(db: &Connection, workspace: &str, id: i64, tag: &str) -> rusqlite::Result<bool> {
    db.prepare_cached("SELECT digest_text FROM session_digest WHERE workspace=?1 AND id=?2")?
        .query_row(params![workspace, id], |r| {
            Ok(fingerprint(&r.get::<_, String>(0)?) == tag)
        })
        .optional()
        .map(|v| v.unwrap_or(false))
}
struct Digest {
    id: i64,
    workspace: String,
    key: String,
    tag: String,
    text: String,
}
#[derive(Default)]
struct Batch {
    items: Vec<Digest>,
    cursor: Option<(i64, i64)>,
}

// Removed digests are absent from the backfill scan. Walk the cache independently
// in bounded pages, and never hold a cache write lock while reading SessionGraph.
fn prune_page(
    index: &Connection,
    cache: &Connection,
    cfg: &Config,
    generation: &str,
) -> rusqlite::Result<bool> {
    let partitions: HashMap<_, _> = cfg
        .history_workspaces
        .iter()
        .map(|ws| (partition(ws), ws))
        .collect();
    let mut stmt = cache.prepare(
        "SELECT note_key,etag FROM vector WHERE generation=?1
        AND note_key > COALESCE((SELECT cursor FROM history_gc WHERE generation=?1),'')
        ORDER BY note_key LIMIT 256",
    )?;
    let page = stmt
        .query_map([generation], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut stale = Vec::new();
    for (key, tag) in &page {
        if let Some((prefix, id)) = key.split_once(':')
            && let Some(ws) = partitions.get(prefix)
            && let Ok(id) = id.parse()
            && current(index, ws, id, tag)?
        {
            continue;
        }
        stale.push((key, tag));
    }
    let tx = cache.unchecked_transaction()?;
    for (key, tag) in stale {
        tx.execute(
            "DELETE FROM vector WHERE generation=?1 AND note_key=?2 AND etag=?3",
            params![generation, key, tag],
        )?;
    }
    if page.len() == 256 {
        tx.execute(
            "INSERT OR REPLACE INTO history_gc VALUES(?1,?2)",
            params![generation, page[255].0],
        )?;
    } else {
        tx.execute("DELETE FROM history_gc WHERE generation=?1", [generation])?;
    }
    tx.commit()?;
    Ok(page.len() == 256)
}

fn select(
    index: &Connection,
    cache: &Connection,
    cfg: &Config,
    generation: &str,
) -> rusqlite::Result<Batch> {
    cache.execute_batch(
        "CREATE TABLE IF NOT EXISTS history_progress(
            generation TEXT PRIMARY KEY, end_time INTEGER NOT NULL, id INTEGER NOT NULL);
         CREATE TABLE IF NOT EXISTS history_gc(generation TEXT PRIMARY KEY, cursor TEXT NOT NULL);",
    )?;
    // Finish the current sweep before restarting at the newest digest.
    if cache
        .prepare("SELECT 1 FROM history_gc WHERE generation=?1")?
        .exists([generation])?
    {
        return Ok(Batch::default());
    }
    let (time, id) = cache
        .query_row(
            "SELECT end_time,id FROM history_progress WHERE generation=?1",
            [generation],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?
        .unwrap_or((i64::MAX, i64::MAX));
    let mut stmt = index.prepare(
        "SELECT id,workspace,digest_text,end_time FROM session_digest
        WHERE (end_time,id)<(?1,?2) AND workspace IN (SELECT value FROM json_each(?3))
        ORDER BY end_time DESC,id DESC LIMIT 257",
    )?;
    let mut rows = stmt.query(params![time, id, json!(cfg.history_workspaces).to_string()])?;
    let mut known =
        cache.prepare("SELECT 1 FROM vector WHERE generation=?1 AND note_key=?2 AND etag=?3")?;
    let mut batch = Batch::default();
    for _ in 0..256 {
        let Some(r) = rows.next()? else {
            batch.cursor = None;
            return Ok(batch);
        };
        let id = r.get(0)?;
        let workspace: String = r.get(1)?;
        let raw: String = r.get(2)?;
        batch.cursor = Some((r.get(3)?, id));
        let key = format!("{}:{id}", partition(&workspace));
        let tag = fingerprint(&raw);
        if known.exists(params![generation, key, tag])?
            || raw.trim().is_empty()
            || scan_for_secrets(&raw)
        {
            continue;
        }
        batch.items.push(Digest {
            id,
            workspace,
            key,
            tag,
            text: bounded(&cfg.passage_prefix, &raw),
        });
        if batch.items.len() == BATCH {
            break;
        }
    }
    if rows.next()?.is_none() {
        batch.cursor = None
    }
    Ok(batch)
}

pub(super) async fn backfill(store: VaultStore, cfg: Config) -> Result<Value, String> {
    if cfg.history_workspaces.is_empty() {
        return Err("set history_workspaces before embedding historical digests".into());
    }
    let path = store
        .index_path()
        .ok_or("no associated SessionGraph index")?
        .to_owned();
    let root = store.root().to_owned();
    let generation = cfg.history_generation();
    let (cfg, batch) = tokio::task::spawn_blocking({
        let root = root.clone();
        let generation = generation.clone();
        let path = path.clone();
        move || {
            let db = flock_sessiongraph::query::open_index(&path).map_err(|e| e.to_string())?;
            let batch =
                select(&db, &cache(&root, true)?, &cfg, &generation).map_err(|e| e.to_string())?;
            Ok::<_, String>((cfg, batch))
        }
    })
    .await
    .map_err(|_| "could not read digest batch")??;
    let vectors = if batch.items.is_empty() {
        vec![]
    } else {
        cfg.embed(
            batch.items.iter().map(|d| d.text.clone()).collect(),
            Duration::from_secs(25),
        )
        .await?
    };
    tokio::task::spawn_blocking(move || {
        if Config::load(&root)?.is_none_or(|c| c.history_generation() != generation) {
            return Err("embedding configuration changed during inference".into());
        }
        let db = flock_sessiongraph::query::open_index(&path).map_err(|e| e.to_string())?;
        let cache = cache(&root, true)?;
        let save = || -> rusqlite::Result<usize> {
            let tx = cache.unchecked_transaction()?;
            let mut embedded = 0;
            for (d, v) in batch.items.into_iter().zip(vectors) {
                if !current(&db, &d.workspace, d.id, &d.tag)? {
                    continue;
                }
                let (blob, norm) = quantize_i8(&v);
                tx.execute(
                    "INSERT OR REPLACE INTO vector VALUES(?1,?2,?3,?4,?5)",
                    params![generation, d.key, d.tag, blob, norm],
                )?;
                embedded += 1;
            }
            if let Some((time, id)) = batch.cursor {
                tx.execute(
                    "INSERT OR REPLACE INTO history_progress VALUES(?1,?2,?3)",
                    params![generation, time, id],
                )?;
            } else {
                tx.execute(
                    "DELETE FROM history_progress WHERE generation=?1",
                    [&generation],
                )?;
            }
            tx.commit()?;
            Ok(embedded)
        };
        let embedded = save().map_err(|e| e.to_string())?;
        let more = batch.cursor.is_some()
            || prune_page(&db, &cache, &cfg, &generation).map_err(|e| e.to_string())?;
        Ok(json!({"generation":generation,"embedded":embedded,"more":more}))
    })
    .await
    .map_err(|_| "could not save digest batch")?
}

impl QueryVector {
    pub(crate) fn history_scores(
        &self,
        index: &Connection,
        workspace: &str,
    ) -> Option<Vec<(i64, f64)>> {
        if !self.workspaces.iter().any(|w| w == workspace) {
            return None;
        }
        let db = cache(&self.root, false).ok()?;
        let mut stmt = db.prepare(
            "SELECT note_key,etag,blob,norm FROM vector WHERE generation=?1 AND note_key GLOB ?2",
        ).ok()?;
        let mut rows = stmt
            .query(params![
                self.history_generation,
                format!("{}:*", partition(workspace))
            ])
            .ok()?;
        let mut hits = Vec::new();
        let mut present = false;
        while let Some(row) = rows.next().ok()? {
            present = true;
            let blob: Vec<u8> = row.get(2).ok()?;
            let score = cosine_similarity_quantized(&self.values, &blob, row.get(3).ok()?);
            if score >= self.minimum_cosine {
                let id = row
                    .get::<_, String>(0)
                    .ok()?
                    .split_once(':')?
                    .1
                    .parse::<i64>()
                    .ok()?;
                hits.push((id, score, row.get::<_, String>(1).ok()?));
            }
        }
        if !present {
            return None;
        }
        hits.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        let mut verified = vec![];
        for (id, score, tag) in hits {
            if current(index, workspace, id, &tag).ok()? {
                verified.push((id, score));
            }
            if verified.len() > 200 {
                break;
            }
        }
        Some(verified)
    }
}
