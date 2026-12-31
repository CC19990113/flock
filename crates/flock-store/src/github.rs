//! Local observations on github.com. PRs don't require a goal or a room.
use crate::FlockStore;
use flock_core::{FlockError, Result};
use rusqlite::{Connection, OptionalExtension, params};

fn db(e: rusqlite::Error) -> FlockError {
    FlockError::Storage(e.to_string())
}

pub(crate) fn init(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS github_projects (
            root TEXT PRIMARY KEY, repo TEXT NOT NULL, repo_id INTEGER NOT NULL
         );
         CREATE INDEX IF NOT EXISTS github_repo ON github_projects(repo_id);
         CREATE TABLE IF NOT EXISTS github_queues (
            repo_id INTEGER PRIMARY KEY, version INTEGER NOT NULL, payload TEXT NOT NULL
         );
         CREATE TABLE IF NOT EXISTS github_pulls (
            repo_id INTEGER NOT NULL, number INTEGER NOT NULL,
            requested INTEGER NOT NULL, answered INTEGER NOT NULL DEFAULT 0,
            revision INTEGER NOT NULL DEFAULT 0, snapshot TEXT, fault TEXT, expectation TEXT,
            checked_at INTEGER NOT NULL DEFAULT 0,
            PRIMARY KEY(repo_id,number)
         );",
    )
    .map_err(db)
}

#[derive(Debug)]
pub struct ReadTicket {
    repo_id: i64,
    number: u32,
    sequence: i64,
    pub expectation: Option<String>,
    pub previous: Option<String>,
}

pub struct ListTicket {
    repo_id: i64,
    versions: Vec<(u32, i64, i64)>,
}

impl ListTicket {
    pub fn retain_numbers(&mut self, numbers: &[u32]) {
        self.versions
            .retain(|(number, _, _)| numbers.contains(number));
    }
}

#[derive(Debug)]
pub struct Observation {
    pub root: String,
    pub repo: String,
    pub repo_id: i64,
    pub number: u32,
    requested: i64,
    pub pending: bool,
    pub revision: i64,
    pub snapshot: Option<String>,
    pub fault: Option<String>,
    pub checked_at: i64,
}

impl FlockStore {
    pub fn github_queue(&self, id: i64) -> Result<Option<(i64, String)>> {
        self.lock_conn()?
            .query_row(
                "SELECT version,payload FROM github_queues WHERE repo_id=?1",
                [id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()
            .map_err(db)
    }

    // One queue per repository, including when multiple projects reference it.
    // Check the local observation and claim the operation in the same statement.
    pub fn github_save_queue(
        &self,
        root: &str,
        repo: &str,
        id: i64,
        version: i64,
        payload: &str,
        evidence: Option<(u32, i64)>,
    ) -> Result<bool> {
        self.lock_conn()?
            .execute(
                "INSERT INTO github_queues(repo_id,version,payload)
             SELECT ?3,?4+1,?5 WHERE EXISTS(
                SELECT 1 FROM github_projects WHERE root=?1 AND repo=?2 AND repo_id=?3)
             AND ?4=coalesce((SELECT version FROM github_queues WHERE repo_id=?3),0)
             AND (?6 IS NULL OR EXISTS(
                SELECT 1 FROM github_pulls WHERE repo_id=?3 AND number=?6 AND revision=?7
                AND requested=answered AND fault IS NULL AND snapshot IS NOT NULL))
             ON CONFLICT(repo_id) DO UPDATE SET version=excluded.version,payload=excluded.payload",
                params![
                    root,
                    repo,
                    id,
                    version,
                    payload,
                    evidence.map(|v| v.0),
                    evidence.map(|v| v.1)
                ],
            )
            .map(|n| n == 1)
            .map_err(db)
    }

    // Do not let an old list response silently rebind a different project.
    pub fn github_map_if_current(
        &self,
        root: &str,
        repo: &str,
        id: i64,
        prior: Option<&(String, i64)>,
    ) -> Result<bool> {
        let conn = self.lock_conn()?;
        let rows=match prior{
            Some((name,old))=>conn.execute(
                "UPDATE github_projects SET repo=?2,repo_id=?3 WHERE root=?1 AND repo=?4 AND repo_id=?5",
                params![root,repo,id,name,old]),
            None=>conn.execute(
                "INSERT INTO github_projects(root,repo,repo_id) VALUES(?1,?2,?3) ON CONFLICT(root) DO NOTHING",
                params![root,repo,id]),
        }.map_err(db)?;
        Ok(rows == 1)
    }

    // A failed list invalidates only snapshots present when it started.
    // Wall time is not a sequence: clocks can jump and reads can share a millisecond.
    pub fn github_begin_list(&self, repo_id: i64) -> Result<ListTicket> {
        let conn = self.lock_conn()?;
        let mut query = conn
            .prepare(
                "SELECT number,requested,revision FROM github_pulls
             WHERE repo_id=?1 AND requested=answered",
            )
            .map_err(db)?;
        let versions = query
            .query_map([repo_id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .map_err(db)?
            .collect::<rusqlite::Result<_>>()
            .map_err(db)?;
        Ok(ListTicket { repo_id, versions })
    }

    pub fn github_stale(&self, ticket: &ListTicket, fault: &str) -> Result<()> {
        let mut conn = self.lock_conn()?;
        let tx = conn.transaction().map_err(db)?;
        {
            let mut update = tx
                .prepare(
                    "UPDATE github_pulls SET fault=?5, revision=revision+1
                 WHERE repo_id=?1 AND number=?2 AND requested=?3 AND revision=?4
                 AND requested=answered AND fault IS NOT ?5",
                )
                .map_err(db)?;
            for &(number, request, revision) in &ticket.versions {
                update
                    .execute(params![ticket.repo_id, number, request, revision, fault])
                    .map_err(db)?;
            }
        }
        tx.commit().map_err(db)
    }

    pub fn github_mapping(&self, root: &str) -> Result<Option<(String, i64)>> {
        self.lock_conn()?
            .query_row(
                "SELECT repo,repo_id FROM github_projects WHERE root=?1",
                [root],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()
            .map_err(db)
    }

    // Reserve before starting I/O. Every reader, including restart recovery,
    // uses the same monotonically increasing sequence in SQLite.
    pub fn github_begin(&self, root: &str, id: i64, number: u32) -> Result<ReadTicket> {
        self.github_begin_comparison(root, id, number, None)
    }

    pub fn github_begin_comparison(
        &self,
        root: &str,
        id: i64,
        number: u32,
        comparison: Option<&str>,
    ) -> Result<ReadTicket> {
        let (sequence,expectation,previous) = self
            .lock_conn()?
            .query_row(
                "INSERT INTO github_pulls(repo_id,number,requested,expectation)
             SELECT repo_id,?3,1,?4 FROM github_projects WHERE root=?1 AND repo_id=?2
             ON CONFLICT(repo_id,number) DO UPDATE SET requested=requested+1,
                expectation=coalesce(expectation,excluded.expectation)
             WHERE excluded.expectation IS NULL OR expectation IS NULL OR expectation=excluded.expectation
             RETURNING requested,expectation,snapshot",
                params![root, id, number,comparison],
                |row| Ok((row.get(0)?,row.get(1)?,row.get(2)?)),
            )
            .optional()
            .map_err(db)?
            .ok_or_else(|| FlockError::InvalidRequest("Repository mapping or comparison changed".into()))?;
        Ok(ReadTicket {
            repo_id: id,
            number,
            sequence,
            expectation,
            previous,
        })
    }

    // A bulk-queued PR may have no observation. Only claim its first read
    // if the selection is still mapped and no other reader has appeared.
    pub fn github_begin_queued(
        &self,
        root: &str,
        id: i64,
        number: u32,
    ) -> Result<Option<ReadTicket>> {
        self.lock_conn()?
            .query_row(
                "INSERT INTO github_pulls(repo_id,number,requested)
             SELECT repo_id,?3,1 FROM github_projects WHERE root=?1 AND repo_id=?2
             ON CONFLICT(repo_id,number) DO NOTHING RETURNING requested",
                params![root, id, number],
                |r| {
                    Ok(ReadTicket {
                        repo_id: id,
                        number,
                        sequence: r.get(0)?,
                        expectation: None,
                        previous: None,
                    })
                },
            )
            .optional()
            .map_err(db)
    }

    // A window may have refreshed or remapped this PR since the startup scan.
    pub fn github_begin_recovery(&self, row: &Observation) -> Result<Option<ReadTicket>> {
        self.lock_conn()?
            .query_row(
                "UPDATE github_pulls SET requested=requested+1
                 WHERE repo_id=?1 AND number=?2 AND requested=?3 AND EXISTS (
                    SELECT 1 FROM github_projects WHERE root=?4 AND repo_id=?1 AND repo=?5)
                 RETURNING requested,expectation,snapshot",
                params![row.repo_id, row.number, row.requested, row.root, row.repo],
                |r| {
                    Ok(ReadTicket {
                        repo_id: row.repo_id,
                        number: row.number,
                        sequence: r.get(0)?,
                        expectation: r.get(1)?,
                        previous: r.get(2)?,
                    })
                },
            )
            .optional()
            .map_err(db)
    }

    pub fn github_finish(
        &self,
        ticket: &ReadTicket,
        result: std::result::Result<&str, &str>,
        now: i64,
    ) -> Result<bool> {
        let (snapshot, fault) = match result {
            Ok(data) => (Some(data), None),
            Err(error) => (None, Some(error)),
        };
        // Duplicate evidence updates freshness only. A failed refresh preserves
        // the previous observation for display, but invalidates its conclusion.
        self.lock_conn()?
            .execute(
                "UPDATE github_pulls SET answered=?3,
                revision=revision+(fault IS NOT ?5 OR (?4 IS NOT NULL AND snapshot IS NOT ?4)),
                snapshot=coalesce(?4,snapshot),fault=?5,
                checked_at=CASE WHEN ?4 IS NULL THEN checked_at ELSE ?6 END
             WHERE repo_id=?1 AND number=?2 AND requested=?3 AND answered<?3",
                params![
                    ticket.repo_id,
                    ticket.number,
                    ticket.sequence,
                    snapshot,
                    fault,
                    now
                ],
            )
            .map(|n| n == 1)
            .map_err(db)
    }

    pub fn github_rows(&self, root: Option<&str>) -> Result<Vec<Observation>> {
        let conn = self.lock_conn()?;
        let mut query = conn
            .prepare(
                "SELECT p.root,p.repo,g.repo_id,g.number,g.requested<>g.answered,
                    g.revision,g.snapshot,g.fault,g.checked_at,g.requested
             FROM github_projects p JOIN github_pulls g USING(repo_id)
             WHERE ?1 IS NULL OR p.root=?1
             ORDER BY g.requested<>g.answered DESC, g.checked_at DESC, g.number, p.root",
            )
            .map_err(db)?;
        query
            .query_map([root], |r| {
                Ok(Observation {
                    root: r.get(0)?,
                    repo: r.get(1)?,
                    repo_id: r.get(2)?,
                    number: r.get(3)?,
                    pending: r.get(4)?,
                    revision: r.get(5)?,
                    snapshot: r.get(6)?,
                    fault: r.get(7)?,
                    checked_at: r.get(8)?,
                    requested: r.get(9)?,
                })
            })
            .map_err(db)?
            .collect::<rusqlite::Result<_>>()
            .map_err(db)
    }
}
