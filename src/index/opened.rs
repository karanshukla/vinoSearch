//! Files opened from vinoSearch's results, so among results that match about
//! equally well the ones used before come first (#273). Each open adds one
//! to a file's weight, which halves every HALF_LIFE, so a file opened daily
//! last year gives way to one opened twice this week. The bonus grows with
//! the log of the weight and stops at MAX_BOOST: it decides near ties and
//! never carries a weak match past a good one. Kept in `index.sqlite`, so it
//! is encrypted with the index and, in the Flatpak, stays in the app's own
//! data directory. Adapted from Anything's `usage.rs`.

use anyhow::Result;
use rusqlite::{Connection, OptionalExtension, params};
use std::collections::HashMap;
use std::time::{SystemTime, UNIX_EPOCH};

pub const HALF_LIFE_SECONDS: f64 = 30.0 * 24.0 * 3600.0;
/// Added to a result's score per doubling of its weight: one recent open is
/// BOOST_PER_DOUBLING, three are twice that.
pub const BOOST_PER_DOUBLING: f32 = 0.02;
/// The most an opened file's score is raised: WORDS_BOOST's size, the gap
/// between a good result and the next few.
pub const MAX_BOOST: f32 = super::words::WORDS_BOOST;
/// Files remembered at most; the lightest go first.
pub const KEEP: i64 = 2000;
/// A weight that has decayed under this (about five half-lives after one
/// open) is dropped.
const FORGOTTEN: f64 = 0.03;

pub fn create(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS opened (
             path TEXT PRIMARY KEY,
             weight REAL NOT NULL,
             at INTEGER NOT NULL
         ) WITHOUT ROWID;",
    )?;
    Ok(())
}

fn decayed(weight: f64, at: i64, now: i64) -> f64 {
    weight * 0.5f64.powf((now - at).max(0) as f64 / HALF_LIFE_SECONDS)
}

/// One more use of `path`, at `now` (Unix seconds) (pinned by
/// `tests::uses_add_up_and_fade`, `tests::only_the_heaviest_are_kept`).
pub fn record(conn: &Connection, path: &str, now: i64) -> Result<()> {
    let old: Option<(f64, i64)> = conn
        .query_row(
            "SELECT weight, at FROM opened WHERE path = ?1",
            [path],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let weight = old.map_or(0.0, |(w, at)| decayed(w, at, now)) + 1.0;
    conn.execute(
        "INSERT OR REPLACE INTO opened (path, weight, at) VALUES (?1, ?2, ?3)",
        params![path, weight, now],
    )?;
    let count: i64 = conn.query_row("SELECT count(*) FROM opened", [], |r| r.get(0))?;
    if count > KEEP {
        let mut rows: Vec<(String, f64)> = conn
            .prepare("SELECT path, weight, at FROM opened")?
            .query_map([], |r| {
                Ok((r.get::<_, String>(0)?, decayed(r.get(1)?, r.get(2)?, now)))
            })?
            .collect::<rusqlite::Result<_>>()?;
        rows.sort_by(|a, b| a.1.total_cmp(&b.1));
        let mut drop = conn.prepare("DELETE FROM opened WHERE path = ?1")?;
        for (p, _) in rows.iter().take((count - KEEP) as usize) {
            drop.execute([p])?;
        }
    }
    Ok(())
}

/// The bonus each of `paths` that was opened before gets now (pinned by
/// `tests::the_bonus_grows_slowly_and_stops`).
pub fn bonuses<'a>(
    conn: &Connection,
    paths: impl IntoIterator<Item = &'a str>,
    now: i64,
) -> Result<HashMap<String, f32>> {
    let mut stmt = conn.prepare("SELECT weight, at FROM opened WHERE path = ?1")?;
    let mut out = HashMap::new();
    for path in paths {
        let row: Option<(f64, i64)> = stmt
            .query_row([path], |r| Ok((r.get(0)?, r.get(1)?)))
            .optional()?;
        if let Some((w, at)) = row {
            let w = decayed(w, at, now);
            if w >= FORGOTTEN {
                out.insert(path.to_owned(), bonus(w));
            }
        }
    }
    Ok(out)
}

fn bonus(weight: f64) -> f32 {
    (BOOST_PER_DOUBLING * (1.0 + weight).log2() as f32).min(MAX_BOOST)
}

/// Forgets every use, for the setting turned off. Writes only when there is
/// something to forget, since this runs with every search while it's off.
pub fn forget(conn: &Connection) -> Result<()> {
    let any: bool = conn.query_row("SELECT EXISTS (SELECT 1 FROM opened)", [], |r| r.get(0))?;
    if any {
        conn.execute("DELETE FROM opened", [])?;
    }
    Ok(())
}

pub fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::index::test_support::Scratch;

    const DAY: i64 = 24 * 3600;

    fn weight(conn: &Connection, path: &str) -> f64 {
        conn.query_row("SELECT weight FROM opened WHERE path = ?1", [path], |r| {
            r.get(0)
        })
        .unwrap()
    }

    #[test]
    fn uses_add_up_and_fade() {
        let dir = Scratch::new("opened-fade");
        let conn = dir.db();
        record(&conn, "/a.md", 0).unwrap();
        record(&conn, "/a.md", 0).unwrap();
        assert!((weight(&conn, "/a.md") - 2.0).abs() < 1e-9);
        record(&conn, "/a.md", 30 * DAY).unwrap();
        assert!(
            (weight(&conn, "/a.md") - 2.0).abs() < 1e-9,
            "2 halved, plus 1"
        );
        let b = bonuses(&conn, ["/a.md", "/never.md"], 30 * DAY).unwrap();
        assert_eq!(b.len(), 1);
        let later = bonuses(&conn, ["/a.md"], 300 * DAY).unwrap();
        assert!(later.is_empty(), "ten half-lives on, it's forgotten");
    }

    #[test]
    fn the_bonus_grows_slowly_and_stops() {
        assert!((bonus(1.0) - BOOST_PER_DOUBLING).abs() < 1e-6);
        assert!((bonus(3.0) - 2.0 * BOOST_PER_DOUBLING).abs() < 1e-6);
        assert_eq!(bonus(1000.0), MAX_BOOST);
        assert!(bonus(1.0) < bonus(2.0));
    }

    #[test]
    fn only_the_heaviest_are_kept() {
        let dir = Scratch::new("opened-keep");
        let conn = dir.db();
        record(&conn, "/heavy.md", 0).unwrap();
        record(&conn, "/heavy.md", 0).unwrap();
        let tx = conn.unchecked_transaction().unwrap();
        for i in 0..KEEP {
            record(&tx, &format!("/{i}.md"), 0).unwrap();
        }
        tx.commit().unwrap();
        let n: i64 = conn
            .query_row("SELECT count(*) FROM opened", [], |r| r.get(0))
            .unwrap();
        assert_eq!(n, KEEP);
        assert!((weight(&conn, "/heavy.md") - 2.0).abs() < 1e-9);
    }

    #[test]
    fn forgetting_empties_it() {
        let dir = Scratch::new("opened-forget");
        let conn = dir.db();
        record(&conn, "/a.md", 0).unwrap();
        forget(&conn).unwrap();
        forget(&conn).unwrap();
        assert!(bonuses(&conn, ["/a.md"], 0).unwrap().is_empty());
    }
}
