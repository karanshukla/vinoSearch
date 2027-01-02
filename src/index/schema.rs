//! Opening the index: its file modes, key, tables, triggers and the
//! changes that bring an older database up to date.

use super::Kind;
use anyhow::{Context, Result};
use rusqlite::{Connection, params};
use std::fs;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::Path;
use std::time::Duration;

/// Log entries kept. A Vectors further behind than this reloads in full,
/// which at that many changes is no slower than applying them.
const CHUNK_LOG_KEEP: i64 = 100_000;

/// Runs `write` so that a power cut can't undo it. `open` leaves other commits to reach the disk
/// later: a lost one only means indexing a file again (pinned by
/// `index::tests::only_a_lasting_write_waits_for_the_disk`).
pub fn lasting<T>(conn: &Connection, write: impl FnOnce() -> Result<T>) -> Result<T> {
    conn.execute_batch("PRAGMA synchronous = FULL")?;
    let done = write();
    conn.execute_batch("PRAGMA synchronous = NORMAL")?;
    done
}

/// The index holds copies of file contents, so only the user may read it:
/// the directory 0700, the database 0600 (SQLite gives its -wal and -shm
/// files the database's mode). Keyed with its sealed key when it has one; a
/// key that won't unseal is an error (`encryption::Unusable`), never an
/// empty or plaintext index.
pub fn open(path: &Path) -> Result<Connection> {
    let key = crate::index::encryption::key_for(path)?;
    make_private(path)?;
    let conn = Connection::open(path)?;
    crate::index::encryption::unlock(&conn, key.as_deref())?;
    conn.execute_batch(&format!(
        "PRAGMA journal_mode = WAL;
         PRAGMA synchronous = NORMAL;
         PRAGMA foreign_keys = ON;
         CREATE TABLE IF NOT EXISTS files (
             id INTEGER PRIMARY KEY,
             path TEXT NOT NULL UNIQUE,
             mtime INTEGER NOT NULL,
             size INTEGER NOT NULL
         );
         CREATE TABLE IF NOT EXISTS chunks (
             id INTEGER PRIMARY KEY,
             file_id INTEGER NOT NULL REFERENCES files(id) ON DELETE CASCADE,
             start_line INTEGER NOT NULL,
             text TEXT NOT NULL,
             embedding BLOB NOT NULL
         );
         CREATE TABLE IF NOT EXISTS roots (path TEXT PRIMARY KEY);
         -- Every chunk id inserted or deleted, in commit order, so a loaded
         -- Vectors can catch up without rereading the table. AUTOINCREMENT
         -- because seq must never be reused; chunks.id can be. The
         -- triggers also see deletes cascaded from files.
         CREATE TABLE IF NOT EXISTS chunk_log (
             seq INTEGER PRIMARY KEY AUTOINCREMENT,
             chunk_id INTEGER NOT NULL
         );
         CREATE TRIGGER IF NOT EXISTS chunk_log_insert AFTER INSERT ON chunks
         BEGIN INSERT INTO chunk_log (chunk_id) VALUES (NEW.id); END;
         CREATE TRIGGER IF NOT EXISTS chunk_log_delete AFTER DELETE ON chunks
         BEGIN INSERT INTO chunk_log (chunk_id) VALUES (OLD.id); END;
         CREATE TRIGGER IF NOT EXISTS chunk_log_prune AFTER INSERT ON chunk_log
         BEGIN DELETE FROM chunk_log WHERE seq <= NEW.seq - {CHUNK_LOG_KEEP}; END;
         -- Facts about the index as a whole: which model made each kind's
         -- vectors, under model.<kind>.
         CREATE TABLE IF NOT EXISTS meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);"
    ))?;
    add_column(&conn, "files", "sha256 BLOB")?;
    add_column(&conn, "files", "reindex INTEGER NOT NULL DEFAULT 0")?;
    add_column(&conn, "chunks", "kind INTEGER NOT NULL DEFAULT 0")?;
    conn.execute_batch(
        "CREATE INDEX IF NOT EXISTS files_sha256 ON files(sha256);
         -- Long documents indexed in part: `done` of their `total`
         -- parts have chunks, the rest wait for `index_rest`. Gone once the
         -- last part is in, and with the file. A copy takes it over with
         -- the chunks (`hand_over`). `media` marks media in part, which
         -- waits for every document's rest, and only on AC. `scan` marks a
         -- scanned PDF, its `total` pages OCR'd one a call, after documents'
         -- rest and before media, newest file first (#275). `tries` counts
         -- the times the model failed on a file's next run: one that keeps
         -- failing goes behind the others instead of ahead of them.
         CREATE TABLE IF NOT EXISTS partial (
             file_id INTEGER PRIMARY KEY REFERENCES files(id) ON DELETE CASCADE,
             done INTEGER NOT NULL,
             total INTEGER NOT NULL
         );
         -- How long each audio or video file runs, and whether it is
         -- left out for running over `formats.media.max_minutes`, so a change
         -- to that setting reaches files already seen (`media::fit`).
         CREATE TABLE IF NOT EXISTS media (
             file_id INTEGER PRIMARY KEY REFERENCES files(id) ON DELETE CASCADE,
             seconds REAL NOT NULL,
             too_long INTEGER NOT NULL DEFAULT 0
         );",
    )?;
    add_column(&conn, "partial", "media INTEGER NOT NULL DEFAULT 0")?;
    add_column(&conn, "partial", "tries INTEGER NOT NULL DEFAULT 0")?;
    add_column(&conn, "partial", "scan INTEGER NOT NULL DEFAULT 0")?;
    vectors_table(&conn)?;
    crate::index::ocr_cache::create(&conn)?;
    crate::index::photos::create(&conn)?;
    crate::index::opened::create(&conn)?;
    crate::index::searches::create(&conn)?;
    crate::index::names::create(&conn)?;
    crate::index::ocr_cache::prune(&conn)?;
    hand_over(&conn)?;
    words_table(&conn)?;
    kind_index(&conn)?;
    code_apart(&conn)?;
    Ok(conn)
}

/// Each chunk's embedding as `Vectors` holds it: int8, its scale and the
/// chunk's kind. Reading `chunks` for them reads four times the vector and
/// all the text. `insert_chunks` writes a row with its chunk; an index from
/// before this gets them from `Vectors::store_some`. The triggers keep a row no
/// longer than its chunk and embedding, for an older build's writes too.
fn vectors_table(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS chunk_vectors (
             id INTEGER PRIMARY KEY,
             kind INTEGER NOT NULL,
             scale REAL NOT NULL,
             q BLOB NOT NULL
         );
         CREATE TRIGGER IF NOT EXISTS chunk_vectors_delete AFTER DELETE ON chunks
         BEGIN DELETE FROM chunk_vectors WHERE id = OLD.id; END;
         CREATE TRIGGER IF NOT EXISTS chunk_vectors_kind AFTER UPDATE OF kind ON chunks
         BEGIN UPDATE chunk_vectors SET kind = NEW.kind WHERE id = NEW.id; END;
         CREATE TRIGGER IF NOT EXISTS chunk_vectors_embedding AFTER UPDATE OF embedding ON chunks
         BEGIN DELETE FROM chunk_vectors WHERE id = NEW.id; END;",
    )?;
    Ok(())
}

/// `path`'s folder 0700 and `path` 0600, created if missing.
fn make_private(path: &Path) -> Result<()> {
    if let Some(dir) = path.parent() {
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir)?;
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
    }
    fs::OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .open(path)
        .with_context(|| path.display().to_string())?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
    Ok(())
}

/// Adds the column `definition` names to `table`, for an index from before
/// it. Existing rows get its default, or NULL (a `sha256` until `index` next
/// sees the file).
fn add_column(conn: &Connection, table: &str, definition: &str) -> Result<()> {
    let column = definition.split_whitespace().next().unwrap_or_default();
    let has: bool = conn.query_row(
        &format!("SELECT count(*) FROM pragma_table_info('{table}') WHERE name = ?1"),
        [column],
        |r| r.get(0),
    )?;
    if !has {
        conn.execute_batch(&format!("ALTER TABLE {table} ADD COLUMN {definition}"))?;
    }
    Ok(())
}

/// A file whose content another file already has keeps no chunks of its
/// own. When the one holding them goes (deleted, changed, forgotten), they
/// pass to a copy instead of being dropped, and so do its partial row and
/// pending `reindex` mark. Chunk ids don't change, so loaded Vectors stay valid.
///
/// One trigger, so both go to the same copy, and only when no copy holds
/// chunks or a partial row of its own: the heir would hold every chunk
/// twice, or two partial rows.
fn has_hand_over_reindex(conn: &Connection) -> rusqlite::Result<bool> {
    conn.query_row(
        "SELECT count(*) FROM sqlite_master
         WHERE type = 'trigger' AND name = 'hand_over'
           AND sql LIKE '%reindex%'",
        [],
        |r| r.get(0),
    )
}

fn hand_over(conn: &Connection) -> Result<()> {
    drop_split_hand_over(conn)?;
    if has_hand_over_reindex(conn)? {
        return Ok(());
    }
    conn.busy_timeout(UPGRADE_WAIT)?;
    let upgrade = (|| -> Result<()> {
        let tx =
            rusqlite::Transaction::new_unchecked(conn, rusqlite::TransactionBehavior::Immediate)?;
        if !has_hand_over_reindex(&tx)? {
            tx.execute_batch(
                "DROP TRIGGER IF EXISTS hand_over;
                 CREATE TRIGGER hand_over BEFORE DELETE ON files
                 WHEN OLD.sha256 IS NOT NULL
                   AND NOT EXISTS (
                       SELECT 1 FROM files f WHERE f.sha256 = OLD.sha256 AND f.id != OLD.id
                         AND (EXISTS (SELECT 1 FROM chunks c WHERE c.file_id = f.id)
                              OR EXISTS (SELECT 1 FROM partial p WHERE p.file_id = f.id)))
                 BEGIN
                     UPDATE chunks
                     SET file_id = (SELECT min(id) FROM files WHERE sha256 = OLD.sha256 AND id != OLD.id)
                     WHERE file_id = OLD.id
                       AND EXISTS (SELECT 1 FROM files WHERE sha256 = OLD.sha256 AND id != OLD.id);
                     UPDATE partial
                     SET file_id = (SELECT min(id) FROM files WHERE sha256 = OLD.sha256 AND id != OLD.id)
                     WHERE file_id = OLD.id
                       AND EXISTS (SELECT 1 FROM files WHERE sha256 = OLD.sha256 AND id != OLD.id);
                     UPDATE files
                     SET reindex = 1
                     WHERE id = (SELECT min(id) FROM files WHERE sha256 = OLD.sha256 AND id != OLD.id)
                       AND OLD.reindex != 0;
                 END;",
            )?;
        }
        tx.commit()?;
        Ok(())
    })();
    conn.busy_timeout(BUSY_WAIT)?;
    upgrade
}

/// Drops the two triggers `hand_over` replaces, which could leave two copies
/// each holding the content (deleting either then failed on
/// `partial.file_id`): of files with the same content that each hold it, all
/// but the first become plain copies.
fn drop_split_hand_over(conn: &Connection) -> Result<()> {
    let old: i64 = conn.query_row(
        "SELECT count(*) FROM sqlite_master WHERE type = 'trigger'
         AND name IN ('files_hand_over', 'partial_hand_over')",
        [],
        |r| r.get(0),
    )?;
    if old > 0 {
        let holds = |f: &str| {
            format!(
                "(EXISTS (SELECT 1 FROM chunks c WHERE c.file_id = {f}.id)
                  OR EXISTS (SELECT 1 FROM partial p WHERE p.file_id = {f}.id))"
            )
        };
        conn.execute_batch(&format!(
            "BEGIN;
             DROP TRIGGER IF EXISTS files_hand_over;
             DROP TRIGGER IF EXISTS partial_hand_over;
             CREATE TEMP TABLE second_holders AS
                 SELECT f.id FROM files f
                 WHERE f.sha256 IS NOT NULL AND {}
                   AND EXISTS (SELECT 1 FROM files g
                               WHERE g.sha256 = f.sha256 AND g.id < f.id AND {});
             DELETE FROM chunks WHERE file_id IN (SELECT id FROM second_holders);
             DELETE FROM partial WHERE file_id IN (SELECT id FROM second_holders);
             DROP TABLE second_holders;
             COMMIT;",
            holds("f"),
            holds("g"),
        ))?;
    }
    Ok(())
}

/// Code indexed as text before it was a kind of its own, moved over
/// once: relabelled, not embedded again, since the model and the text it
/// embedded are the same. What indexing code leaves out now goes, though:
/// files git ignores or named as generated go at the next check of their
/// root, as anything no longer wanted does; those holding a key or token,
/// or generated or minified by their content, go here, since nothing reads
/// an unchanged file again. With code off (the default) the rest go at the
/// next `purge_types`, as images do when turned off. The key is new since
/// `CMakeLists.txt` became code, to move those indexed as text before (pinned
/// by `index::pipeline_tests::a_cmake_lists_indexed_as_text_moves_to_code`).
fn code_apart(conn: &Connection) -> Result<()> {
    const KEY: &str = "kind.code.by_name";
    let done = |c: &Connection| -> rusqlite::Result<bool> {
        c.query_row("SELECT count(*) FROM meta WHERE key = ?1", [KEY], |r| {
            r.get(0)
        })
    };
    if done(conn)? {
        return Ok(());
    }
    let tx = rusqlite::Transaction::new_unchecked(conn, rusqlite::TransactionBehavior::Immediate)?;
    if done(&tx)? {
        return Ok(());
    }
    let files = code_indexed_as_text(&tx)?;
    let mut text = tx.prepare("SELECT text FROM chunks WHERE file_id = ?1 ORDER BY id")?;
    let mut relabel = tx.prepare("UPDATE chunks SET kind = ?1 WHERE file_id = ?2")?;
    let mut log = tx.prepare(LOG_FILES_CHUNKS)?;
    let mut dropped = Vec::new();
    for (id, path) in &files {
        let all: String = text
            .query_map([id], |r| r.get::<_, String>(0))?
            .collect::<rusqlite::Result<_>>()?;
        if let Some(why) = crate::index::code::unwanted(&all) {
            eprintln!("dropping {path} from the index: {why}");
            dropped.push(*id);
            continue;
        }
        relabel.execute(params![Kind::Code as i64, id])?;
        log.execute([id])?;
    }
    drop((text, relabel, log));
    for id in &dropped {
        drop_with_copies(&tx, *id)?;
    }
    tx.execute("INSERT INTO meta (key, value) VALUES (?1, '1')", [KEY])?;
    tx.commit()?;
    if !files.is_empty() {
        eprintln!(
            "{} code files are a kind of their own now (#110): searched with code: while code is on, dropped while it's off",
            files.len() - dropped.len()
        );
    }
    Ok(())
}

/// Logs a file's chunks again, so loaded Vectors read their new kind
/// (`Vectors::catch_up`).
const LOG_FILES_CHUNKS: &str =
    "INSERT INTO chunk_log (chunk_id) SELECT id FROM chunks WHERE file_id = ?1";

/// Files with text chunks and a name or extension of code: `(id, path)`.
fn code_indexed_as_text(tx: &Connection) -> Result<Vec<(i64, String)>> {
    let mut files: Vec<(i64, String)> = tx
        .prepare(
            "SELECT DISTINCT f.id, f.path FROM files f JOIN chunks c ON c.file_id = f.id
             WHERE c.kind = ?1",
        )?
        .query_map([Kind::Text as i64], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    files.retain(|(_, p)| crate::index::code::is_code(Path::new(p)));
    Ok(files)
}

/// Drops file `id` and its copies: its chunks first, so they aren't handed
/// to a copy.
fn drop_with_copies(tx: &Connection, id: i64) -> Result<()> {
    tx.execute("DELETE FROM chunks WHERE file_id = ?1", [id])?;
    tx.execute(
        "DELETE FROM files WHERE sha256 = (SELECT sha256 FROM files WHERE id = ?1) OR id = ?1",
        [id],
    )?;
    Ok(())
}

/// How long a connection opening an older index waits for another bringing
/// it up to date: the word index took 16 s for 113k chunks in the VM
/// (2026-10-25).
const UPGRADE_WAIT: Duration = Duration::from_secs(300);
/// rusqlite's own busy timeout.
pub(super) const BUSY_WAIT: Duration = Duration::from_secs(5);

/// Chunks by file and kind, so counting each kind for the settings window
/// reads the index alone (pinned by
/// `index::tests::counting_kinds_reads_the_index_and_not_the_chunks`): `kind`
/// comes after the embedding in a row, so reading it there reads the row.
/// Takes the place of an older build's index on `file_id` only, which
/// that build puts back when it next opens the index.
fn kind_index(conn: &Connection) -> Result<()> {
    let replaced: bool = conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM sqlite_master WHERE name = 'chunks_file_kind')
            AND NOT EXISTS (SELECT 1 FROM sqlite_master WHERE name = 'chunks_file')",
        [],
        |r| r.get(0),
    )?;
    if replaced {
        return Ok(());
    }
    conn.busy_timeout(UPGRADE_WAIT)?;
    let tx = rusqlite::Transaction::new_unchecked(conn, rusqlite::TransactionBehavior::Immediate)?;
    tx.execute_batch(
        "CREATE INDEX IF NOT EXISTS chunks_file_kind ON chunks(file_id, kind);
         DROP INDEX IF EXISTS chunks_file;",
    )?;
    tx.commit()?;
    conn.busy_timeout(BUSY_WAIT)?;
    Ok(())
}

/// A chunk's file name, from `files f`: what follows the last `/`.
const FILE_NAME: &str = "substr(f.path, length(rtrim(f.path, replace(f.path, '/', ''))) + 1)";

/// `unicode61 remove_diacritics 2` leaves `ё` distinct from `е`, which Russian
/// text uses for each other; `words::phrase` folds the query's words the same way.
fn fold_yo(expr: &str) -> String {
    format!("replace(replace({expr}, 'ё', 'е'), 'Ё', 'Е')")
}

/// The word index: FTS5 over each chunk's text and its file's name,
/// rowid = chunk id, for the exact strings embeddings lose (invoice numbers,
/// error codes, names). Contentless, so the text is not stored a second time;
/// `contentless_delete` lets the triggers drop a row by its id alone. A chunk
/// handed to a copy (`hand_over`) is reindexed under the copy's name. An
/// index from before it is filled once, in an immediate transaction that
/// creates it, so two connections opening it at once can't both fill it. The
/// table and its triggers come into being together, so with the current
/// triggers there is nothing to do, and no write lock to wait for.
fn words_table(conn: &Connection) -> Result<()> {
    if has_folding_triggers(conn)? {
        return Ok(());
    }
    conn.busy_timeout(UPGRADE_WAIT)?;
    let tx = rusqlite::Transaction::new_unchecked(conn, rusqlite::TransactionBehavior::Immediate)?;
    if !has_folding_triggers(&tx)? {
        let had_words = tx.query_row(
            "SELECT count(*) FROM sqlite_master WHERE name = 'chunk_words'",
            [],
            |r| r.get(0),
        )?;
        if had_words {
            words_triggers(&tx)?;
            refold_yo(&tx)?;
        } else {
            tx.execute_batch(
                "CREATE VIRTUAL TABLE chunk_words USING fts5(
                     name, text, content = '', contentless_delete = 1,
                     tokenize = 'unicode61 remove_diacritics 2'
                 );",
            )?;
            words_triggers(&tx)?;
            tx.execute(&add_chunks_where("true"), [])?;
        }
    }
    tx.commit()?;
    conn.busy_timeout(BUSY_WAIT)?;
    Ok(())
}

fn has_folding_triggers(conn: &Connection) -> rusqlite::Result<bool> {
    conn.query_row(
        "SELECT count(*) FROM sqlite_master
         WHERE type = 'trigger' AND name = 'chunk_words_insert'
           AND sql LIKE '%''ё''%'",
        [],
        |r| r.get(0),
    )
}

fn words_triggers(tx: &Connection) -> Result<()> {
    let name = fold_yo(FILE_NAME);
    let text = fold_yo("NEW.text");
    let add = format!(
        "INSERT INTO chunk_words (rowid, name, text)
         SELECT NEW.id, {name}, {text} FROM files f WHERE f.id = NEW.file_id;"
    );
    tx.execute_batch(&format!(
        "DROP TRIGGER IF EXISTS chunk_words_insert;
         DROP TRIGGER IF EXISTS chunk_words_delete;
         DROP TRIGGER IF EXISTS chunk_words_update;
         CREATE TRIGGER chunk_words_insert AFTER INSERT ON chunks
         BEGIN {add} END;
         CREATE TRIGGER chunk_words_delete AFTER DELETE ON chunks
         BEGIN DELETE FROM chunk_words WHERE rowid = OLD.id; END;
         CREATE TRIGGER chunk_words_update AFTER UPDATE OF file_id, text ON chunks
         BEGIN DELETE FROM chunk_words WHERE rowid = OLD.id; {add} END;"
    ))?;
    Ok(())
}

fn add_chunks_where(which: &str) -> String {
    let name = fold_yo(FILE_NAME);
    let text = fold_yo("c.text");
    format!(
        "INSERT INTO chunk_words (rowid, name, text)
         SELECT c.id, {name}, {text} FROM chunks c JOIN files f ON f.id = c.file_id
         WHERE {which}"
    )
}

/// Rewrites only the rows the fold changes. On 100,000 chunks, filling the
/// index again took 26-34 s; this took 0.6 s with no `ё` and 5-11 s with it
/// in 5,000 of them (2 vCPU VM, 2026-12-29) (pinned by
/// `tests::folding_yo_in_place_gives_the_same_words_as_filling_afresh`,
/// `tests::folding_yo_leaves_chunks_without_it_alone`).
fn refold_yo(tx: &Connection) -> Result<()> {
    let with_yo: Vec<i64> = tx
        .prepare(
            "SELECT c.id FROM chunks c JOIN files f ON f.id = c.file_id
             WHERE instr(c.text, 'ё') OR instr(c.text, 'Ё')
                OR instr(f.path, 'ё') OR instr(f.path, 'Ё')",
        )?
        .query_map([], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    let mut remove = tx.prepare("DELETE FROM chunk_words WHERE rowid = ?1")?;
    let mut add = tx.prepare(&add_chunks_where("c.id = ?1"))?;
    for id in with_yo {
        remove.execute([id])?;
        add.execute([id])?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::index::words::Words;

    const TABLES: &str =
        "CREATE TABLE files (id INTEGER PRIMARY KEY, path TEXT NOT NULL);
         CREATE TABLE chunks (id INTEGER PRIMARY KEY, file_id INTEGER NOT NULL, text TEXT NOT NULL);";
    const CHUNKS: &str = "INSERT INTO files (id, path) VALUES
             (1, '/docs/plain.md'), (2, '/docs/ёлка.md'), (3, '/Ёжик/café.md');
         INSERT INTO chunks (id, file_id, text) VALUES
             (1, 1, 'invoice INV-2043 for the café'),
             (2, 1, 'зелёная трава и ёж'),
             (3, 1, 'ЁЛКА and Ёжик, twice ёлка'),
             (4, 2, 'no such letter in the text'),
             (5, 3, 'only a folder has it'),
             (6, 1, 'зеленая трава');
         DELETE FROM chunks WHERE id = 6;";

    fn before_the_fold() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(TABLES).unwrap();
        conn.execute_batch(&format!(
            "CREATE VIRTUAL TABLE chunk_words USING fts5(
                 name, text, content = '', contentless_delete = 1,
                 tokenize = 'unicode61 remove_diacritics 2'
             );
             CREATE TRIGGER chunk_words_insert AFTER INSERT ON chunks
             BEGIN
                 INSERT INTO chunk_words (rowid, name, text)
                 SELECT NEW.id, {FILE_NAME}, NEW.text FROM files f WHERE f.id = NEW.file_id;
             END;
             CREATE TRIGGER chunk_words_delete AFTER DELETE ON chunks
             BEGIN DELETE FROM chunk_words WHERE rowid = OLD.id; END;
             {CHUNKS}"
        ))
        .unwrap();
        conn
    }

    /// Every word with its chunk, column and place, then the ids `query` ranks.
    fn words_and_ranks(conn: &Connection, query: &str) -> (Vec<String>, Vec<(i64, String)>) {
        conn.execute_batch(
            "CREATE VIRTUAL TABLE temp.places USING fts5vocab(main, 'chunk_words', 'instance');",
        )
        .unwrap();
        let places = conn
            .prepare("SELECT term || ' ' || doc || ' ' || col || ' ' || offset FROM temp.places ORDER BY 1")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        let ranks = conn
            .prepare("SELECT rowid, printf('%.6f', rank) FROM chunk_words WHERE chunk_words MATCH ?1 ORDER BY rowid")
            .unwrap()
            .query_map([query], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        (places, ranks)
    }

    #[test]
    fn folding_yo_in_place_gives_the_same_words_as_filling_afresh() {
        let upgraded = before_the_fold();
        words_table(&upgraded).unwrap();
        let fresh = Connection::open_in_memory().unwrap();
        fresh.execute_batch(TABLES).unwrap();
        fresh.execute_batch(CHUNKS).unwrap();
        words_table(&fresh).unwrap();

        let (places, ranks) = words_and_ranks(&upgraded, "елка OR трава OR cafe");
        assert!(places.iter().all(|p| !p.contains('ё')), "{places:?}");
        assert_eq!(ranks.len(), 5);
        assert_eq!(
            (places, ranks),
            words_and_ranks(&fresh, "елка OR трава OR cafe")
        );
    }

    #[test]
    fn folding_yo_leaves_chunks_without_it_alone() {
        let conn = before_the_fold();
        conn.execute_batch(
            "DELETE FROM chunk_words WHERE rowid IN (1, 2);
             INSERT INTO chunk_words (rowid, text) VALUES (1, 'marker'), (2, 'marker');",
        )
        .unwrap();
        words_table(&conn).unwrap();
        assert_eq!(Words::find(&conn, "marker").unwrap().ids, [1]);
    }

    #[test]
    fn chunks_added_and_changed_after_the_upgrade_are_folded() {
        let conn = before_the_fold();
        words_table(&conn).unwrap();
        conn.execute_batch(
            "INSERT INTO chunks (id, file_id, text) VALUES (7, 1, 'тренажёр');
             UPDATE chunks SET text = 'чёрный' WHERE id = 1;",
        )
        .unwrap();
        assert_eq!(Words::find(&conn, "тренажер").unwrap().ids, [7]);
        assert_eq!(Words::find(&conn, "черный").unwrap().ids, [1]);
    }

    #[test]
    fn migrates_legacy_chunk_words_without_yo_fold() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE files (id INTEGER PRIMARY KEY, path TEXT NOT NULL, mtime INTEGER NOT NULL, size INTEGER NOT NULL, sha256 BLOB);
             CREATE TABLE chunks (id INTEGER PRIMARY KEY, file_id INTEGER NOT NULL, kind INTEGER NOT NULL, line INTEGER NOT NULL, text TEXT NOT NULL, embedding BLOB);
             CREATE VIRTUAL TABLE chunk_words USING fts5(
                 name, text, content = '', contentless_delete = 1,
                 tokenize = 'unicode61 remove_diacritics 2'
             );
             CREATE TRIGGER chunk_words_insert AFTER INSERT ON chunks
             BEGIN
                 INSERT INTO chunk_words (rowid, name, text)
                 SELECT NEW.id, substr(f.path, length(rtrim(f.path, replace(f.path, '/', ''))) + 1), NEW.text
                 FROM files f WHERE f.id = NEW.file_id;
             END;
             INSERT INTO files (id, path, mtime, size) VALUES (1, '/docs/ёлка.md', 0, 10);
             INSERT INTO chunks (id, file_id, kind, line, text) VALUES (1, 1, 0, 1, 'зелёная ёлка');",
        )
        .unwrap();

        words_table(&conn).unwrap();

        let by_ye = Words::find(&conn, "елка").expect("should match after ё->е migration");
        assert!(by_ye.ids.contains(&1));
        let by_yo = Words::find(&conn, "ёлка").expect("should also match original ё");
        assert!(by_yo.ids.contains(&1));
    }
}
