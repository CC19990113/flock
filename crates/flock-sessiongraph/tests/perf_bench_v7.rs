//! Reproducible v7 workloads. Run with --nocapture. For a heavy run set
//! SG_BENCH_SESSIONS=2000, SG_BENCH_SAMPLES=60 and SG_BENCH_CHARS=200000.
//! Ranges: sessions 32..=10000, samples 8..=300, chars 50000..=200000.
//! Invalid overrides print a warning and fall back to that setting's default.
//! Keep build profile, machine and workload fixed for before/after comparisons.

use std::hint::black_box;
use std::path::Path;
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use flock_sessiongraph::digest::{
    MAX_DIGEST_TEXT_CHARS, build_entry_fts_text, extract_observations_with_workspace,
    extract_session_digests_with_workspace, scan_source_paths,
};
use flock_sessiongraph::embed::{cosine_similarity_i8, quantize_i8};
use flock_sessiongraph::query::hybrid_search_digests;
use flock_sessiongraph::write::{
    IndexedSession, WritePlan, write_index, write_index_with_progress,
};
use flock_sessiongraph::{
    HashedCharNgramEmbedder, LocalEmbedder, ParsedEntry, ParsedSession, SCHEMA_VERSION,
    SessionGraphConfig, SessionGraphEngine, SessionGraphQuery, build_session_start_context,
    db_quick_check, memory_index, tokenize,
};
use rusqlite::{Connection, OpenFlags};

const SEED: u64 = 0x5e55_10a7;
const EPOCH: i64 = 1_700_000_000_000;
const WORKSPACE: &str = "/bench/project";
const TOP_K: usize = 5;
const ENTRIES: usize = 12;
const TOPICS: [(&str, &str); 4] = [
    ("缓存失效", "cache"),
    ("索引迁移", "migration"),
    ("向量检索", "vector"),
    ("并发回放", "replay"),
];

fn parse_size(raw: &str, min: usize, max: usize) -> Option<usize> {
    raw.trim().parse().ok().filter(|n| (min..=max).contains(n))
}

fn size(name: &str, default: usize, min: usize, max: usize) -> usize {
    let Some(raw) = std::env::var_os(name) else {
        return default;
    };
    raw.to_str()
        .and_then(|s| parse_size(s, min, max))
        .unwrap_or_else(|| {
            eprintln!("{name} must be an integer in {min}..={max}, using {default}");
            default
        })
}

#[test]
fn benchmark_size_bounds() {
    for invalid in [
        "",
        "0",
        "-1",
        "7",
        "301",
        "12x",
        "1.5",
        "18446744073709551616",
    ] {
        assert_eq!(parse_size(invalid, 8, 300), None);
    }
    assert_eq!(parse_size(" 8 ", 8, 300), Some(8));
    assert_eq!(parse_size("300", 8, 300), Some(300));
}

#[derive(Default)]
struct Samples(Vec<Duration>);

impl Samples {
    fn measure<T>(&mut self, work: impl FnOnce() -> T) -> T {
        let start = Instant::now();
        let result = black_box(work());
        self.0.push(start.elapsed());
        result
    }

    fn report(mut self, label: &str, units: usize, unit: &str) {
        assert!(!self.0.is_empty(), "missing samples for {label}");
        self.0.sort_unstable();
        let n = self.0.len();
        let total = self.0.iter().sum::<Duration>().as_secs_f64();
        let ms = |p: usize| self.0[(n * p).div_ceil(100) - 1].as_secs_f64() * 1e3;
        println!(
            "{label:17} n={n:4} total={:9.3}ms p50={:9.5} p95={:9.5} max={:9.5} {:11.1} {unit}/s",
            total * 1e3,
            ms(50),
            ms(95),
            ms(100),
            (n * units) as f64 / total,
        );
    }
}

fn entry(i: usize, turn: usize, kind: &'static str, text: String) -> ParsedEntry {
    ParsedEntry {
        seq: i as i64,
        time: EPOCH + i as i64,
        turn: Some(turn as i64),
        kind,
        text,
        clipped: false,
    }
}

fn session(id: usize, revision: usize, mut entries: Vec<ParsedEntry>) -> IndexedSession {
    let (zh, en) = TOPICS[id % TOPICS.len()];
    for e in &mut entries {
        e.time += id as i64 * 1000;
    }
    let last = entries.last().unwrap();
    IndexedSession {
        source: "bench",
        source_path: format!("{WORKSPACE}/s{id}.jsonl"),
        mtime: last.time + revision as i64,
        size: entries.iter().map(|e| e.text.len() as i64).sum(),
        session: ParsedSession {
            id: format!("s{id}"),
            cwd: WORKSPACE.into(),
            created_at: entries[0].time,
            last_at: last.time,
            title: Some(format!("{zh} {en} revision {revision}")),
            parent_session: None,
            origin: None,
            agent_preset: None,
            turns: last.turn.unwrap() + 1,
            entries,
        },
    }
}

fn mixed_session(id: usize, revision: usize) -> IndexedSession {
    let (zh, en) = TOPICS[id % TOPICS.len()];
    let mut state = SEED ^ ((id as u64) << 16) ^ revision as u64;
    let entries = (0..ENTRIES)
        .map(|i| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            let part = state % 97;
            let (kind, text) = if i % 2 == 0 {
                (
                    "user",
                    format!("排查{zh} {en} module{part} in src/{en}/worker_{part}.rs 🧭"),
                )
            } else {
                (
                    "assistant",
                    format!("已验证 {en} runBatch({part}) and check_result() 第{revision}版"),
                )
            };
            entry(i, i / 2, kind, text)
        })
        .collect();
    session(id, revision, entries)
}

fn plan<'a>(path: &'a Path, sessions: &'a [IndexedSession], step: usize) -> WritePlan<'a> {
    WritePlan {
        index_path: path,
        force: step == 0,
        preserve_existing: false,
        sessions,
        removed: &[],
        workspaces: &[],
        workspace_sources: &[],
        discovered: sessions.len(),
        failed: 0,
        indexed_at: EPOCH + step as i64,
    }
}

fn reader(path: &Path) -> Connection {
    let conn = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    conn.busy_timeout(Duration::from_secs(5)).unwrap();
    conn
}

fn request(term: &str) -> SessionGraphQuery {
    SessionGraphQuery {
        query: Some(term.into()),
        limit: Some(TOP_K),
        max_snippet_chars: Some(64),
        ..Default::default()
    }
}

fn retrieval(path: &Path, sessions: usize, samples: usize) {
    let corpus: Vec<_> = (0..sessions).map(|id| mixed_session(id, 0)).collect();
    let start = Instant::now();
    let summary = write_index(&plan(path, &corpus, 0)).unwrap();
    let elapsed = start.elapsed().as_secs_f64();
    assert_eq!(summary.sessions, sessions as i64);
    assert_eq!(summary.entries, (sessions * ENTRIES) as i64);
    assert_eq!(summary.digests, (sessions * 2) as i64);
    println!(
        "build {:.3}ms {} entries {} digests {:.1} entries/s",
        elapsed * 1e3,
        summary.entries,
        summary.digests,
        summary.entries as f64 / elapsed
    );
    let engine = SessionGraphEngine::with_scanners(SessionGraphConfig::isolated(path), vec![]);
    let mut bm25 = Samples::default();
    let mut hybrid = Samples::default();
    let mut l1 = Samples::default();
    let mut l3 = Samples::default();
    for (id, term) in ["缓存失效", "migration", "向量检索 vector", "并发回放"]
        .iter()
        .enumerate()
    {
        let search = request(term);
        let index = SessionGraphQuery {
            operation: Some("memory_index".into()),
            ..search.clone()
        };
        let details = SessionGraphQuery {
            operation: Some("memory_details".into()),
            session_id: Some(format!("s{id}")),
            around_seq: Some(6),
            max_chars: Some(160),
            limit: Some(TOP_K),
            max_snippet_chars: Some(48),
            ..Default::default()
        };
        // Warm the vector cache. Compare the entire ordered page outside the timer.
        let hits = engine.query(search.clone()).unwrap();
        let rrf = engine.hybrid_search(&search).unwrap();
        let previews = engine.query(index.clone()).unwrap();
        let excerpts = engine.query(details.clone()).unwrap();
        let rows = hits["hits"].as_array().unwrap();
        assert_eq!(rows.len(), TOP_K);
        for row in rows {
            let snippet = row["snippet"].as_str().unwrap().replace(['[', ']'], "");
            assert!(snippet.encode_utf16().count() <= 64);
            if id == 0 {
                assert!(snippet.contains("缓存失效"));
            }
        }
        assert_eq!(rrf.hits.len(), TOP_K);
        assert!(rrf.hits.iter().any(|h| h.bm25_rank.is_some()));
        // The two capped candidate sets can be disjoint on large indexes.
        // Probe a known matching session separately to verify both branches.
        let probe = engine
            .hybrid_search(&SessionGraphQuery {
                session_id: Some(format!("s{id}")),
                ..search.clone()
            })
            .unwrap();
        assert!(
            probe
                .hits
                .iter()
                .any(|h| h.bm25_rank.is_some() && h.vec_rank.is_some()),
            "missing fused result for {term} in s{id}"
        );
        assert!(
            rrf.hits
                .iter()
                .all(|h| h.digest_text.chars().count() <= MAX_DIGEST_TEXT_CHARS)
        );
        let items = previews["items"].as_array().unwrap();
        assert_eq!(items.len(), TOP_K);
        assert!(
            items
                .iter()
                .all(|v| v["digest"].as_str().unwrap().chars().count() <= 96)
        );
        let items = excerpts["items"].as_array().unwrap();
        assert!((1..=TOP_K).contains(&items.len()));
        assert!(
            items
                .iter()
                .map(|v| v["text"].as_str().unwrap().chars().count())
                .sum::<usize>()
                <= 160
        );
        for _ in (id..samples).step_by(TOPICS.len()) {
            let actual = bm25.measure(|| engine.query(search.clone()).unwrap());
            assert_eq!(actual, hits);
            let actual = hybrid.measure(|| engine.hybrid_search(&search).unwrap());
            assert!(
                actual
                    .hits
                    .iter()
                    .map(|h| h.digest_id)
                    .eq(rrf.hits.iter().map(|h| h.digest_id))
            );
            assert_eq!(
                l1.measure(|| engine.query(index.clone()).unwrap()),
                previews
            );
            assert_eq!(
                l3.measure(|| engine.query(details.clone()).unwrap()),
                excerpts
            );
        }
    }
    bm25.report("BM25", 1, "query");
    hybrid.report("hybrid-RRF", 1, "query");
    l1.report("memory_index", 1, "query");
    l3.report("memory_details", 1, "query");
}

fn count(conn: &Connection, table: &str) -> i64 {
    conn.query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r.get(0))
        .unwrap()
}

fn wal_read(mut conn: Connection, samples: usize, batches: mpsc::Receiver<()>) -> Samples {
    let embedder = HashedCharNgramEmbedder::default();
    let mut reads = Samples::default();
    // A fixed burst per transaction bounds reader pressure on TRUNCATE
    // checkpoints and keeps the number and mix of queries reproducible.
    for _ in 0..samples {
        batches.recv_timeout(Duration::from_secs(15)).unwrap();
        for (zh, en) in TOPICS {
            let query = request(zh);
            // Keep candidate IDs and detail lookups on the same WAL snapshot.
            // Release it before the next topic or waiting for another write.
            let tx = conn.transaction().unwrap();
            let row: i64 = reads.measure(|| {
                tx.query_row(
                    "SELECT rowid FROM entry_fts WHERE entry_fts MATCH ?1
                     ORDER BY bm25(entry_fts), rowid LIMIT 1",
                    [en],
                    |r| r.get(0),
                )
                .unwrap()
            });
            let hits = reads.measure(|| hybrid_search_digests(&tx, &query, &embedder).unwrap());
            let page = reads.measure(|| memory_index(&tx, &query).unwrap());
            tx.commit().unwrap();
            assert!(row > 0);
            assert_eq!(hits.hits.len(), TOP_K);
            assert_eq!(page["items"].as_array().unwrap().len(), TOP_K);
        }
    }
    reads
}

fn wal(path: &Path, samples: usize) {
    const INITIAL: usize = 48;
    const READERS: usize = 4;
    let corpus: Vec<_> = (0..INITIAL).map(|id| mixed_session(id, 0)).collect();
    write_index(&plan(path, &corpus, 0)).unwrap();
    let conn = reader(path);
    let mode: String = conn
        .query_row("PRAGMA journal_mode", [], |r| r.get(0))
        .unwrap();
    assert_eq!(mode, "wal");
    let version: String = conn
        .query_row(
            "SELECT value FROM meta WHERE key='schema_version'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(version, "7");

    // Engine queries take a shared file lock that excludes the writer. Use
    // independent SQLite readers here to exercise WAL during real write plans.
    thread::scope(|scope| {
        let (ready, acks) = mpsc::channel();
        let mut readers = Vec::new();
        let mut triggers = Vec::new();
        let mut writes = Samples::default();
        let mut reads = Samples::default();
        // Untimed rendezvous inside BEGIN IMMEDIATE: all readers must see the
        // previous snapshot while the first insert is still uncommitted.
        write_index_with_progress(
            &plan(path, &[mixed_session(INITIAL, 0)], 1),
            |_, _, _, _| {
                for _ in 0..READERS {
                    let ready = ready.clone();
                    let (trigger, rx) = mpsc::channel();
                    triggers.push(trigger);
                    readers.push(scope.spawn(move || {
                        let db = reader(path);
                        assert_eq!(count(&db, "session"), INITIAL as i64);
                        ready.send(()).unwrap();
                        wal_read(db, samples, rx)
                    }));
                }
                for _ in 0..READERS {
                    acks.recv_timeout(Duration::from_secs(10)).unwrap();
                }
            },
        )
        .unwrap();
        let start = Instant::now();
        for i in 0..samples {
            // Alternate replacements and inserts. Changing revision also
            // changes indexed text, while each source identity stays stable.
            let batch = [mixed_session(INITIAL + i.div_ceil(2), i + 1)];
            let summary = writes.measure(|| {
                write_index_with_progress(&plan(path, &batch, i + 2), |_, _, _, _| {
                    for trigger in &triggers {
                        trigger.send(()).unwrap();
                    }
                })
                .unwrap()
            });
            assert_eq!(summary.sessions, (INITIAL + 1 + i.div_ceil(2)) as i64);
        }
        drop(triggers);
        for handle in readers {
            reads.0.extend(handle.join().unwrap().0);
        }
        let elapsed = start.elapsed().as_secs_f64();
        assert_eq!(reads.0.len(), READERS * TOPICS.len() * samples * 3);
        println!(
            "WAL wall {:.3}ms {:.1} mixed ops/s (4 readers + 1 writer)",
            elapsed * 1e3,
            (reads.0.len() + writes.0.len()) as f64 / elapsed
        );
        reads.report("WAL-read", 1, "query");
        writes.report("WAL-write", 1, "session");
    });
    let expected = (INITIAL + 1 + samples / 2) as i64;
    assert_eq!(count(&conn, "session"), expected);
    for table in ["entry", "entry_fts"] {
        assert_eq!(count(&conn, table), expected * ENTRIES as i64);
    }
    for table in ["session_digest", "digest_fts"] {
        assert_eq!(count(&conn, table), expected * 2);
    }
    // Counts alone would also pass if a replacement silently kept stale rows.
    for offset in 0..=samples / 2 {
        let id = INITIAL + offset;
        let revision = (2 * offset + 1).min(samples);
        let latest: String = conn
            .query_row(
                "SELECT text FROM entry WHERE session_id = ?1 AND seq = 1",
                [format!("s{id}")],
                |row| row.get(0),
            )
            .unwrap();
        assert!(latest.ends_with(&format!("第{revision}版")));
    }
    let check = db_quick_check(path).unwrap();
    assert!(check.ok, "{check:?}");
}

fn long_session(id: usize, chars: usize, single_turn: bool) -> IndexedSession {
    let body = "检查中文路径 🧭 src/模块/query.rs:18 and tests/reader.rs\n\
        fn readBatch(i: usize) { run_check(i); } 🦀\n\
        error[E0308]: mismatched types in src/worker.rs:42\n\
        修复查询后重新运行 cargo test，保留完整的输出和回归测试。\n";
    let mut remaining = chars;
    let mut entries = Vec::new();
    while remaining > 0 {
        let i = entries.len();
        // Short entries exercise the 24-row cut before the character cut.
        let len = remaining.min(if i < 30 { 160 } else { 930 });
        let kind = if i == 0 || (!single_turn && i % 4 == 0) {
            "user"
        } else if i % 4 == 3 {
            "assistant"
        } else {
            "tool_result"
        };
        entries.push(entry(
            i,
            if single_turn { 0 } else { i / 4 },
            kind,
            body.chars().cycle().take(len).collect(),
        ));
        remaining -= len;
    }
    session(id, 0, entries)
}

fn long_workload(path: &Path, chars: usize, rounds: usize) {
    let data = [long_session(0, chars, true), long_session(1, chars, false)];
    write_index(&plan(path, &data, 0)).unwrap();
    let conn = reader(path);
    let mut digest = Samples::default();
    let mut observations = Samples::default();
    let mut fts = Samples::default();
    let mut context = Samples::default();
    let mut paths = Samples::default();
    for item in &data {
        let s = &item.session;
        let entries = &s.entries;
        let title = s.title.as_deref();
        let chunks = extract_session_digests_with_workspace(title, WORKSPACE, entries);
        let obs = extract_observations_with_workspace(title, WORKSPACE, entries);
        assert_eq!(obs.len(), chunks.len());
        let mut next = 0;
        for (idx, (chunk, o)) in chunks.iter().zip(&obs).enumerate() {
            assert_eq!(chunk.chunk_idx, idx as i64);
            assert_eq!(chunk.start_seq, next as i64);
            let end = chunk.end_seq as usize + 1;
            let rows = &entries[next..end];
            assert!((1..=24).contains(&rows.len()));
            assert!(rows.iter().map(|e| e.text.chars().count()).sum::<usize>() <= 6000);
            assert!(chunk.digest_text.chars().count() <= MAX_DIGEST_TEXT_CHARS);
            assert_eq!((o.start_seq, o.end_seq), (chunk.start_seq, chunk.end_seq));
            assert_eq!(o.summary, chunk.digest_text);
            next = end;
        }
        assert_eq!(next, entries.len());
        if s.turns == 1 {
            assert_eq!(chunks[0].end_seq, 23);
        }
        let start = build_session_start_context(&conn, &s.id).unwrap();
        assert!(start.len() <= 1000 && start.contains("Recent entries:"));
        for _ in 0..rounds {
            let actual = digest
                .measure(|| extract_session_digests_with_workspace(title, WORKSPACE, entries));
            assert_eq!(actual, chunks);
            let actual = observations
                .measure(|| extract_observations_with_workspace(title, WORKSPACE, entries));
            assert_eq!(actual, obs);
            let texts = fts.measure(|| {
                entries
                    .iter()
                    .map(|e| build_entry_fts_text(e.kind, &e.text))
                    .collect::<Vec<_>>()
            });
            for (e, text) in entries.iter().zip(texts) {
                if e.kind == "tool_result" {
                    assert!(text.chars().count() <= 400);
                } else {
                    assert_eq!(text, e.text);
                }
            }
            let found = paths.measure(|| {
                entries
                    .iter()
                    .map(|e| scan_source_paths(&e.text).len())
                    .sum::<usize>()
            });
            assert!(found >= 2 * (entries.len() - 1));
            assert_eq!(
                context.measure(|| build_session_start_context(&conn, &s.id).unwrap()),
                start
            );
        }
    }
    digest.report("digests", chars, "char");
    observations.report("observations", chars, "char");
    paths.report("scan_paths", chars, "char");
    fts.report("entry_FTS", chars, "char");
    context.report("start_context", 1, "context");
}

fn text_workload(samples: usize) {
    let embedder = HashedCharNgramEmbedder::default();
    let mut tokens = Samples::default();
    let mut joined = Samples::default();
    let mut embedding = Samples::default();
    let mut quantization = Samples::default();
    let mut similarity = Samples::default();
    let mut vectors = Vec::new();
    const CHARS: usize = 512;
    for i in 0..samples * 4 {
        let (zh, en) = TOPICS[i % TOPICS.len()];
        let body = match i % 3 {
            0 => format!("{zh}优化长会话中文检索分词以及重叠词组第{i}次回归测试"),
            1 => format!("{zh} {en} 🦀 解析 HTTPServer::readBatch({i}) src/worker.rs "),
            _ => format!(r"src/{en}/worker_{i}.rs crates/session/query.rs C:\work\{zh}\cache.ts "),
        };
        let text: String = body.chars().cycle().take(CHARS).collect();
        let words = tokens.measure(|| tokenize::tokenize(&text));
        let bigram: String = zh.chars().take(2).collect();
        assert!(words.contains(&bigram));
        assert_eq!(joined.measure(|| tokenize::joined(&text)), words.join(" "));
        let vector = embedding.measure(|| embedder.embed(&text));
        assert_eq!(vector.len(), embedder.dim());
        let (blob, norm) = quantization.measure(|| quantize_i8(&vector));
        assert!(norm > 0.0 && norm.is_finite());
        let signed: Vec<_> = blob.into_iter().map(|b| b as i8).collect();
        vectors.push((signed, norm));
    }
    for (q, qn) in &vectors {
        for (doc, dn) in &vectors {
            let score = similarity.measure(|| cosine_similarity_i8(q, *qn, doc, *dn));
            assert!((-1.0..=1.0).contains(&score));
            if std::ptr::eq(q, doc) {
                assert!((score - 1.0).abs() < 1e-12);
            }
        }
    }
    tokens.report("tokenize", CHARS, "char");
    joined.report("joined", CHARS, "char");
    embedding.report("embed", CHARS, "char");
    quantization.report("quantize_i8", 1, "vector");
    similarity.report("cosine_i8", 1, "pair");
}

// One harness prevents independent timed phases competing for the same CPU.
#[test]
fn perf_bench_v7() {
    assert_eq!(SCHEMA_VERSION, 7);
    let sessions = size("SG_BENCH_SESSIONS", 240, 32, 10000);
    let samples = size("SG_BENCH_SAMPLES", 24, 8, 300);
    let chars = size("SG_BENCH_CHARS", 50000, 50000, 200000);
    println!(
        "v7 seed={SEED} sessions={sessions} entries={ENTRIES} samples={samples} chars={chars} latencies in ms"
    );
    let tmp = tempfile::tempdir().unwrap();
    retrieval(&tmp.path().join("search.db"), sessions, samples);
    wal(&tmp.path().join("wal.db"), samples);
    long_workload(&tmp.path().join("long.db"), chars, samples.div_ceil(2));
    text_workload(samples);
    tmp.close().unwrap();
}
