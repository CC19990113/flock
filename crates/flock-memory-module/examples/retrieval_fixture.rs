//! Seed a new disposable SessionGraph for scripts/tests/evaluate-memory-retrieval.py.
//! Each labeled passage is a separate synthetic historical digest.
use flock_sessiongraph::{
    HashedCharNgramEmbedder, LocalEmbedder, SessionGraphConfig, SessionGraphEngine,
    embed::quantize_i8, tokenize,
};
use rusqlite::{Connection, params};
use std::{fs, io, path::PathBuf};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let home = PathBuf::from(
        std::env::args_os()
            .nth(1)
            .ok_or("expected a new fixture directory")?,
    );
    let notes: Vec<(String, String)> = serde_json::from_reader(io::stdin().lock())?;
    fs::create_dir(&home)?;
    let path = home.join("sessiongraph.db");
    SessionGraphEngine::new(SessionGraphConfig::isolated(&path)).index(Default::default())?;
    let mut db = Connection::open(path)?;
    let tx = db.transaction()?;
    let model = HashedCharNgramEmbedder::new();
    for (key, text) in notes {
        let (blob, norm) = quantize_i8(&model.embed(&text));
        tx.execute(
            "INSERT INTO session_digest(source,session_id,chunk_idx,workspace,start_seq,end_seq,
              start_time,end_time,digest_text,vec_blob,vec_norm)
              VALUES('codex',?1,0,'/eval/one/api',1,1,1,1,?2,?3,?4)",
            params![key, text, blob, norm],
        )?;
        tx.execute(
            "INSERT INTO digest_fts(rowid,tokens) VALUES(?1,?2)",
            params![tx.last_insert_rowid(), tokenize::joined(&text)],
        )?;
    }
    tx.commit()?;
    Ok(())
}
