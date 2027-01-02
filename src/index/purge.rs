use super::{FileTypes, Kind, compact, media, names, remove, tokens, wanted};
use crate::config::Excludes;
use anyhow::Result;
use rusqlite::{Connection, OptionalExtension, params};
use std::collections::BTreeSet;
use std::path::Path;
use vinosearch_shared::programs::{self, Program};

/// Drop everything indexed under an excluded path. Returns files removed.
pub fn purge(conn: &Connection, ex: &Excludes) -> Result<usize> {
    let mut n = 0;
    for p in ex.paths() {
        n += remove(conn, p)?;
    }
    if n > 0 {
        compact(conn)?;
    }
    Ok(n)
}

/// Drop every indexed file `types` no longer takes (images, once turned
/// off), every name once those are off, and hold media to the longest it now
/// allows (`media::fit`).
/// Returns files removed.
pub fn purge_types(conn: &Connection, types: &FileTypes) -> Result<usize> {
    let paths: Vec<String> = conn
        .prepare("SELECT path FROM files")?
        .query_map([], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    let tx = conn.unchecked_transaction()?;
    let mut n = 0;
    for p in paths.iter().filter(|p| !wanted(Path::new(p), types)) {
        n += tx.execute("DELETE FROM files WHERE path = ?1", [p])?;
    }
    tx.commit()?;
    let names = if types.names { 0 } else { names::clear(conn)? };
    let left_out = if types.media {
        media::fit(conn, types.max_media_seconds)?.left_out
    } else {
        0
    };
    if n + left_out + names > 0 {
        compact(conn)?;
    }
    Ok(n)
}

/// Drop the vectors of every kind made by a model other than this build's,
/// and record this build's. The files holding them go too (with their
/// copies), so the next check of each root indexes them afresh. An index
/// with no record for a kind is taken as this build's and tagged: nothing
/// else has shipped for it. Returns (kind, files dropped) per kind purged.
pub fn purge_other_models(conn: &Connection) -> Result<Vec<(Kind, usize)>> {
    let tags: Vec<(Kind, String)> = Kind::ALL.iter().map(|k| (*k, k.model_tag())).collect();
    purge_models_but(conn, &tags)
}

fn image_ocr_only_change(was: &str, now: &str) -> bool {
    match (was.split_once("+ocr:"), now.split_once("+ocr:")) {
        (Some((w_vec, w_ocr)), Some((n_vec, n_ocr))) => w_vec == n_vec && w_ocr != n_ocr,
        _ => false,
    }
}

fn purge_models_but(conn: &Connection, tags: &[(Kind, String)]) -> Result<Vec<(Kind, usize)>> {
    let mut out = Vec::new();
    let mut dropped_any = false;
    let tx = conn.unchecked_transaction()?;
    for (kind, tag) in tags {
        let was: Option<String> = tx
            .query_row(
                "SELECT value FROM meta WHERE key = ?1",
                [kind.meta_key()],
                |r| r.get(0),
            )
            .optional()?;
        if let Some(w) = was.as_deref()
            && w != tag
        {
            if *kind == Kind::Image && image_ocr_only_change(w, tag) {
                out.push((*kind, mark_kind_stale(&tx, *kind)?));
            } else {
                let n = drop_kind(&tx, *kind)?;
                if n > 0 {
                    dropped_any = true;
                }
                out.push((*kind, n));
            }
        }
        tx.execute(
            "INSERT OR REPLACE INTO meta (key, value) VALUES (?1, ?2)",
            params![kind.meta_key(), tag],
        )?;
    }
    tx.commit()?;
    if dropped_any {
        compact(conn)?;
    }
    Ok(out)
}

/// Marks only chunk holders of `kind` with `reindex = 1`, leaving `mtime`,
/// `sha256`, existing chunks, and duplicate copies intact so search keeps
/// working until each holder is refreshed in place (pinned by
/// `tests::ocr_only_image_tag_change_marks_holder_without_dropping_chunks`).
fn mark_kind_stale(tx: &Connection, kind: Kind) -> Result<usize> {
    Ok(tx.execute(
        "UPDATE files SET reindex = 1
         WHERE id IN (SELECT DISTINCT file_id FROM chunks WHERE kind = ?1)",
        [kind as i64],
    )?)
}

/// Every chunk of `kind`, and the files holding them and their copies.
/// Returns files removed. The chunks go first: deleting a file with chunks
/// hands them to a copy (`hand_over`), and these must go (pinned by
/// `tests::vectors_from_another_model_are_dropped_with_their_files`).
fn drop_kind(tx: &Connection, kind: Kind) -> Result<usize> {
    tx.execute_batch(
        "CREATE TEMP TABLE IF NOT EXISTS dropped (id INTEGER, sha BLOB); DELETE FROM dropped;",
    )?;
    tx.execute(
        "INSERT INTO dropped SELECT DISTINCT f.id, f.sha256 FROM files f
         JOIN chunks c ON c.file_id = f.id WHERE c.kind = ?1",
        [kind as i64],
    )?;
    tx.execute("DELETE FROM chunks WHERE kind = ?1", [kind as i64])?;
    let n = tx.execute(
        "DELETE FROM files WHERE id IN (SELECT id FROM dropped)
         OR sha256 IN (SELECT sha FROM dropped WHERE sha IS NOT NULL)",
        [],
    )?;
    tx.execute_batch("DROP TABLE dropped")?;
    Ok(n)
}

/// A program some images need installed to be decoded.
struct Decoder {
    program: &'static Program,
    extensions: &'static [&'static str],
    installed: bool,
    /// In `meta` once the images skipped without it were tried again.
    retried: &'static str,
}

fn decoders() -> [Decoder; 2] {
    [
        Decoder {
            program: &programs::HEIF_CONVERT,
            extensions: crate::ml::vision::HEIF_EXTENSIONS,
            installed: crate::ml::vision::heif_convert().is_some(),
            retried: "retried.heif",
        },
        Decoder {
            program: &programs::RSVG_CONVERT,
            extensions: &["svg"],
            installed: crate::extract::svg::rsvg_convert().is_some(),
            retried: "retried.svg",
        },
    ]
}

/// Files `f` with the extension of the pattern ?1 recorded without chunks,
/// leaving out copies of a file that did decode and icons, which are never
/// drawn (pinned by `tests::icons_are_not_waiting_for_a_decoder`).
fn undecoded() -> String {
    let icon = crate::extract::svg::ICON_SIDE;
    format!(
        "lower(f.path) LIKE ?1
           AND NOT EXISTS (SELECT 1 FROM chunks c WHERE c.file_id = f.id)
           AND NOT EXISTS (SELECT 1 FROM files g JOIN chunks c ON c.file_id = g.id
                           WHERE g.sha256 = f.sha256)
           AND NOT (lower(f.path) LIKE '%.svg' AND EXISTS (
               SELECT 1 FROM photos p WHERE p.file_id = f.id
                  AND max(p.width, p.height) <= {icon}))"
    )
}

/// Files recorded without chunks, by the program that reads them. Those of an
/// installed one are broken, or about to be tried again.
#[derive(Clone, Debug, Default)]
pub struct Unread {
    images: Vec<(&'static Program, i64)>,
    pdfs: i64,
}

impl Unread {
    pub fn of(conn: &Connection) -> Result<Self> {
        let images = decoders()
            .iter()
            .map(|d| Ok((d.program, count_undecoded(conn, d.extensions)?)))
            .collect::<Result<_>>()?;
        let pdfs = conn.query_row(
            &format!("SELECT count(*) FROM files WHERE {PDF_WITHOUT_TEXT}"),
            [],
            |r| r.get(0),
        )?;
        Ok(Unread { images, pdfs })
    }

    /// Images waiting for a program that isn't installed.
    pub fn undecodable(&self, installed: impl Fn(&Program) -> bool) -> i64 {
        let waiting = self.images.iter().filter(|(p, _)| !installed(p));
        waiting.map(|(_, n)| n).sum()
    }

    /// The programs that aren't installed and have files waiting for them.
    /// Without the `ocr` model poppler would change nothing.
    pub fn missing(
        &self,
        ocr: bool,
        installed: impl Fn(&Program) -> bool,
    ) -> Vec<&'static Program> {
        let scans = (&programs::PDFTOPPM, if ocr { self.pdfs } else { 0 });
        self.images
            .iter()
            .copied()
            .chain([scans])
            .filter(|(p, n)| *n > 0 && !installed(p))
            .map(|(p, _)| p)
            .collect()
    }
}

/// Whether the indexer can use `program` now.
pub fn is_installed(program: &Program) -> bool {
    if *program == programs::PDFTOPPM {
        return crate::ml::ocr::poppler();
    }
    decoders()
        .iter()
        .any(|d| d.program == program && d.installed)
}

/// How many of the programs that files wait for are installed.
pub fn readers_installed() -> usize {
    [
        &programs::HEIF_CONVERT,
        &programs::RSVG_CONVERT,
        &programs::PDFTOPPM,
    ]
    .into_iter()
    .filter(|p| is_installed(p))
    .count()
}

fn count_undecoded(conn: &Connection, extensions: &[&str]) -> Result<i64> {
    let count = format!("SELECT count(*) FROM files f WHERE {}", undecoded());
    let mut n = 0;
    for extension in extensions {
        n += conn.query_row(&count, [format!("%.{extension}")], |r| r.get::<_, i64>(0))?;
    }
    Ok(n)
}

/// Forget the images recorded as undecodable once their decoder is there, so
/// the next check of each root indexes them. Once for each time it is
/// installed, as those it can't decode either would be tried at every start
/// (pinned by `tests::undecoded_images_are_tried_again_once_per_install`).
/// Returns files dropped.
pub fn retry_undecodable(conn: &Connection) -> Result<usize> {
    let mut n = 0;
    for decoder in decoders() {
        n += retry_once(conn, &decoder)?;
    }
    Ok(n)
}

fn retry_once(conn: &Connection, decoder: &Decoder) -> Result<usize> {
    if !decoder.installed {
        conn.execute("DELETE FROM meta WHERE key = ?1", [decoder.retried])?;
        return Ok(0);
    }
    let tx = conn.unchecked_transaction()?;
    let first_time = tx.execute(
        "INSERT OR IGNORE INTO meta (key, value) VALUES (?1, '')",
        [decoder.retried],
    )? > 0;
    let n = if first_time {
        forget_undecoded(&tx, decoder.extensions)?
    } else {
        0
    };
    tx.commit()?;
    Ok(n)
}

/// An image was skipped for want of a decoder. A service running since before
/// it was installed skips images after another process has retried them, so
/// they are to be retried again.
pub fn skipped_without_decoder(conn: &Connection) -> Result<()> {
    for decoder in decoders().iter().filter(|d| !d.installed) {
        conn.execute("DELETE FROM meta WHERE key = ?1", [decoder.retried])?;
    }
    Ok(())
}

fn forget_undecoded(conn: &Connection, extensions: &[&str]) -> Result<usize> {
    let forget = format!(
        "DELETE FROM files WHERE id IN (SELECT f.id FROM files f WHERE {})",
        undecoded()
    );
    let mut n = 0;
    for extension in extensions {
        n += conn.execute(&forget, [format!("%.{extension}")])?;
    }
    Ok(n)
}

const PDF_WITHOUT_TEXT: &str = "lower(path) LIKE '%.pdf'
   AND NOT EXISTS (SELECT 1 FROM chunks c WHERE c.file_id = files.id)
   AND NOT EXISTS (SELECT 1 FROM files g JOIN chunks c ON c.file_id = g.id
                   WHERE g.sha256 = files.sha256)";

/// Forget the PDFs recorded with no text once OCR could read them as scans:
/// with this OCR model, and poppler installed. Recorded in `meta`, so
/// it happens once for each, not at every start. Returns files dropped.
pub fn retry_scans(conn: &Connection, ocr: bool) -> Result<usize> {
    if !ocr || !crate::ml::ocr::poppler() {
        return Ok(0);
    }
    let key = "reading.scans";
    let now = format!(
        "{}/{}",
        crate::ml::model::OCR_REVISION,
        crate::ml::ocr::READING
    );
    let now = now.as_str();
    let was: Option<String> = conn
        .query_row("SELECT value FROM meta WHERE key = ?1", [key], |r| r.get(0))
        .optional()?;
    if was.as_deref() == Some(now) {
        return Ok(0);
    }
    let tx = conn.unchecked_transaction()?;
    let n = tx.execute(&format!("DELETE FROM files WHERE {PDF_WITHOUT_TEXT}"), [])?;
    tx.execute(
        "INSERT OR REPLACE INTO meta (key, value) VALUES (?1, ?2)",
        params![key, now],
    )?;
    tx.commit()?;
    Ok(n)
}

/// A format whose text is read differently now. Mtime and size don't show
/// the change, so files read the old way are dropped once instead.
struct Reading {
    format: &'static str,
    extensions: &'static [&'static str],
    version: u32,
}

/// HTML through `extract::html` since 1; PDFs without their headers, footers
/// and page numbers since 1.
const READINGS: &[Reading] = &[
    Reading {
        format: "html",
        extensions: &["html", "htm"],
        version: 1,
    },
    Reading {
        format: "pdf",
        extensions: &["pdf"],
        version: 1,
    },
];

/// Forget the files of each format in `READINGS` indexed under an older
/// reading, so the next check of each root indexes them again. Returns files
/// dropped.
pub fn reread_formats(conn: &Connection) -> Result<usize> {
    let mut n = 0;
    let tx = conn.unchecked_transaction()?;
    for Reading {
        format,
        extensions,
        version,
    } in READINGS
    {
        let key = format!("reading.{format}");
        let was: Option<String> = tx
            .query_row("SELECT value FROM meta WHERE key = ?1", [&key], |r| {
                r.get(0)
            })
            .optional()?;
        if was == Some(version.to_string()) {
            continue;
        }
        for e in *extensions {
            n += tx.execute(
                "DELETE FROM files WHERE lower(path) LIKE ?1",
                [format!("%.{e}")],
            )?;
        }
        tx.execute(
            "INSERT OR REPLACE INTO meta (key, value) VALUES (?1, ?2)",
            params![key, version.to_string()],
        )?;
    }
    tx.commit()?;
    if n > 0 {
        compact(conn)?;
    }
    Ok(n)
}

/// Marks files affected by chunking changes to be indexed again, once:
/// files holding a chunk longer than the model reads (from before chunks were
/// held to `tokens::fits`), and documents indexed in part whose parts are
/// counted in chunks (including after rebalancing tiny trailing chunks).
/// Their chunks stay searchable until then (pinned by
/// `tests::files_with_a_chunk_over_the_token_limit_are_indexed_again_once`,
/// `tests::partial_documents_are_read_again_once_after_balanced_tail_change`).
/// Copies are marked too, so whichever is read first holds the new chunks.
/// Returns the files marked.
pub fn rechunk(conn: &Connection) -> Result<usize> {
    const TOKEN_LIMIT_KEY: &str = "chunks.token_limit";
    const BALANCED_TAIL_KEY: &str = "chunks.balanced_tail";
    let tx = conn.unchecked_transaction()?;
    let token_limit_done: bool = tx.query_row(
        "SELECT EXISTS (SELECT 1 FROM meta WHERE key = ?1)",
        [TOKEN_LIMIT_KEY],
        |r| r.get(0),
    )?;
    let balanced_tail_done: bool = tx.query_row(
        "SELECT EXISTS (SELECT 1 FROM meta WHERE key = ?1)",
        [BALANCED_TAIL_KEY],
        |r| r.get(0),
    )?;
    if token_limit_done && balanced_tail_done {
        return Ok(0);
    }
    let mut files: BTreeSet<i64> = tx
        .prepare("SELECT file_id FROM partial WHERE media = 0 AND scan = 0")?
        .query_map([], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    if !token_limit_done {
        let mut chunks = tx.prepare("SELECT file_id, text FROM chunks")?;
        let mut rows = chunks.query([])?;
        while let Some(row) = rows.next()? {
            let file: i64 = row.get(0)?;
            if !files.contains(&file) && !tokens::fits(row.get_ref(1)?.as_str()?) {
                files.insert(file);
            }
        }
    }
    let mut n = 0;
    for id in files {
        n += tx.execute(
            "UPDATE files SET mtime = -1, sha256 = NULL
             WHERE id = ?1 OR sha256 = (SELECT sha256 FROM files WHERE id = ?1)",
            [id],
        )?;
    }
    if !token_limit_done {
        tx.execute(
            "INSERT INTO meta (key, value) VALUES (?1, '1')",
            [TOKEN_LIMIT_KEY],
        )?;
    }
    if !balanced_tail_done {
        tx.execute(
            "INSERT INTO meta (key, value) VALUES (?1, '1')",
            [BALANCED_TAIL_KEY],
        )?;
    }
    tx.commit()?;
    Ok(n)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::index::tests::{add_file, axis, file_with};
    use crate::index::{counts, is_indexed, open};
    use std::fs;

    #[test]
    fn pdfs_with_no_text_are_read_again_once_ocr_can() {
        let dir = std::env::temp_dir().join(format!("vinosearch-scans-{}", std::process::id()));
        let conn = open(&dir.join("i.sqlite")).unwrap();
        file_with(&conn, "/scan.PDF", &[]);
        file_with(&conn, "/text.pdf", &[(Kind::Document, 1)]);
        file_with(&conn, "/broken.jpg", &[]);
        let paths = |conn: &Connection| -> Vec<String> {
            conn.prepare("SELECT path FROM files ORDER BY path")
                .unwrap()
                .query_map([], |r| r.get(0))
                .unwrap()
                .collect::<rusqlite::Result<_>>()
                .unwrap()
        };
        assert_eq!(retry_scans(&conn, false).unwrap(), 0);
        if crate::ml::ocr::poppler() {
            assert_eq!(retry_scans(&conn, true).unwrap(), 1);
            assert_eq!(paths(&conn), ["/broken.jpg", "/text.pdf"]);
            file_with(&conn, "/scan.PDF", &[]);
            assert_eq!(
                retry_scans(&conn, true).unwrap(),
                0,
                "once per OCR model, not at every start"
            );
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn files_with_a_chunk_over_the_token_limit_are_indexed_again_once() {
        let dir = std::env::temp_dir().join(format!("vinosearch-rechunk-{}", std::process::id()));
        let conn = open(&dir.join("i.sqlite")).unwrap();
        for (path, sha) in [
            ("/long", "a"),
            ("/copy", "a"),
            ("/short", "b"),
            ("/part", "c"),
        ] {
            file_with(&conn, path, &[(Kind::Text, 1)]);
            conn.execute("UPDATE files SET sha256 = ?1 WHERE path = ?2", [sha, path])
                .unwrap();
        }
        conn.execute(
            "UPDATE chunks SET text = ?1 WHERE file_id = (SELECT id FROM files WHERE path = '/long')",
            ["1,2;".repeat(200)],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO partial (file_id, done, total)
             SELECT id, 1, 2 FROM files WHERE path = '/part'",
            [],
        )
        .unwrap();

        assert_eq!(rechunk(&conn).unwrap(), 3);
        let marked: Vec<String> = conn
            .prepare("SELECT path FROM files WHERE mtime = -1 AND sha256 IS NULL ORDER BY path")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert_eq!(marked, ["/copy", "/long", "/part"]);
        let chunks: i64 = conn
            .query_row("SELECT count(*) FROM chunks", [], |r| r.get(0))
            .unwrap();
        assert_eq!(chunks, 4, "searchable until read again");
        assert_eq!(rechunk(&conn).unwrap(), 0);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn partial_documents_are_read_again_once_after_balanced_tail_change() {
        let dir =
            std::env::temp_dir().join(format!("vinosearch-rechunk-tail-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let conn = open(&dir.join("i.sqlite")).unwrap();
        // Existing index that already completed the earlier token-limit migration.
        conn.execute(
            "INSERT INTO meta (key, value) VALUES ('chunks.token_limit', '1')",
            [],
        )
        .unwrap();
        for (path, sha) in [
            ("/book.docx", "a"),
            ("/copy.docx", "a"),
            ("/done.docx", "b"),
            ("/scan.pdf", "c"),
            ("/clip.mp4", "d"),
        ] {
            file_with(&conn, path, &[(Kind::Document, 1)]);
            conn.execute("UPDATE files SET sha256 = ?1 WHERE path = ?2", [sha, path])
                .unwrap();
        }
        conn.execute(
            "INSERT INTO partial (file_id, done, total, media, scan)
             SELECT id, 1, 3, 0, 0 FROM files WHERE path = '/book.docx'",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO partial (file_id, done, total, media, scan)
             SELECT id, 1, 3, 0, 1 FROM files WHERE path = '/scan.pdf'",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO partial (file_id, done, total, media, scan)
             SELECT id, 1, 3, 1, 0 FROM files WHERE path = '/clip.mp4'",
            [],
        )
        .unwrap();

        assert_eq!(rechunk(&conn).unwrap(), 2);
        let marked: Vec<String> = conn
            .prepare("SELECT path FROM files WHERE mtime = -1 AND sha256 IS NULL ORDER BY path")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert_eq!(marked, ["/book.docx", "/copy.docx"]);
        let chunks: i64 = conn
            .query_row("SELECT count(*) FROM chunks", [], |r| r.get(0))
            .unwrap();
        assert_eq!(chunks, 5, "existing chunks stay searchable until replaced");

        // A later partial document is not re-marked: migration runs once.
        file_with(&conn, "/later.docx", &[(Kind::Document, 1)]);
        conn.execute(
            "INSERT INTO partial (file_id, done, total, media, scan)
             SELECT id, 1, 2, 0, 0 FROM files WHERE path = '/later.docx'",
            [],
        )
        .unwrap();
        assert_eq!(rechunk(&conn).unwrap(), 0);
        let later_mtime: i64 = conn
            .query_row(
                "SELECT mtime FROM files WHERE path = '/later.docx'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_ne!(later_mtime, -1);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn html_indexed_before_it_was_read_as_html_is_indexed_again_once() {
        let dir = std::env::temp_dir().join(format!("vinosearch-reread-{}", std::process::id()));
        let conn = open(&dir.join("i.sqlite")).unwrap();
        for p in [
            "/site/index.html",
            "/site/OLD.HTM",
            "/notes.md",
            "/docs/a.pdf",
        ] {
            add_file(&conn, p, &[0]);
        }
        assert_eq!(reread_formats(&conn).unwrap(), 3);
        assert!(is_indexed(&conn, "/notes.md").unwrap());
        assert!(!is_indexed(&conn, "/site/index.html").unwrap());
        add_file(&conn, "/site/index.html", &[0]);
        assert_eq!(reread_formats(&conn).unwrap(), 0);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn undecodable_photos_are_counted_but_not_their_decoded_copies() {
        let dir = std::env::temp_dir().join(format!("vinosearch-heif-{}", std::process::id()));
        let conn = open(&dir.join("i.sqlite")).unwrap();
        let file = |path: &str, hash: &[u8]| {
            conn.execute(
                "INSERT INTO files (path, mtime, size, sha256) VALUES (?1, 0, 0, ?2)",
                params![path, hash],
            )
            .unwrap();
            conn.last_insert_rowid()
        };
        file("/p/IMG_1.HEIC", b"a");
        file("/p/IMG_2.heic", b"b");
        file("/p/render.avif", b"c");
        let decoded = file("/p/IMG_3.heic", b"d");
        conn.execute(
            "INSERT INTO chunks (file_id, start_line, text, embedding, kind) VALUES (?1, 0, '', ?2, 1)",
            params![decoded, axis(0)],
        )
        .unwrap();
        let _copy_of_decoded = file("/p/copy.heic", b"d");
        let _not_heif = file("/p/scan.pdf", b"e");
        let unread = Unread::of(&conn).unwrap();
        assert_eq!(unread.undecodable(|_| false), 3);
        assert_eq!(unread.undecodable(|_| true), 0);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_program_is_missing_only_while_files_wait_for_it() {
        let dir = super::super::test_support::Scratch::new("missing-programs");
        let conn = dir.db();
        let missing = |ocr, installed: fn(&Program) -> bool| -> Vec<&str> {
            let unread = Unread::of(&conn).unwrap();
            let missing = unread.missing(ocr, installed);
            missing.iter().map(|p| p.name).collect()
        };
        assert!(missing(true, |_| false).is_empty());
        for path in ["/plan.svg", "/scan.pdf"] {
            conn.execute(
                "INSERT INTO files (path, mtime, size, sha256) VALUES (?1, 0, 0, ?1)",
                [path],
            )
            .unwrap();
        }
        assert_eq!(missing(true, |_| false), ["rsvg-convert", "pdftoppm"]);
        assert_eq!(missing(false, |_| false), ["rsvg-convert"]);
        assert_eq!(missing(true, |p| p.name == "rsvg-convert"), ["pdftoppm"]);
        assert!(missing(true, |_| true).is_empty());
    }

    #[test]
    fn icons_are_not_waiting_for_a_decoder() {
        let dir = super::super::test_support::Scratch::new("undecoded-icons");
        let conn = dir.db();
        for (path, side) in [("/icon.svg", 64), ("/plan.SVG", 65)] {
            conn.execute(
                "INSERT INTO files (path, mtime, size, sha256) VALUES (?1, 0, 0, ?1)",
                [path],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO photos (file_id, camera, width, height) VALUES (?1, '', ?2, 10)",
                [conn.last_insert_rowid(), side],
            )
            .unwrap();
        }
        assert_eq!(count_undecoded(&conn, &["svg"]).unwrap(), 1);
        assert_eq!(forget_undecoded(&conn, &["svg"]).unwrap(), 1);
        assert!(is_indexed(&conn, "/icon.svg").unwrap());
        assert!(!is_indexed(&conn, "/plan.SVG").unwrap());
    }

    #[test]
    fn undecoded_images_are_tried_again_once_per_install() {
        let dir = super::super::test_support::Scratch::new("undecoded-once");
        let conn = dir.db();
        let start = |installed| {
            conn.execute(
                "INSERT OR IGNORE INTO files (path, mtime, size, sha256) VALUES ('/broken.svg', 0, 0, x'01')",
                [],
            )
            .unwrap();
            let decoder = Decoder {
                program: &programs::RSVG_CONVERT,
                extensions: &["svg"],
                installed,
                retried: "retried.svg",
            };
            retry_once(&conn, &decoder).unwrap()
        };
        let tried_again = [false, true, true, false, true, true].map(start);
        assert_eq!(tried_again, [0, 1, 0, 0, 1, 0]);
    }

    /// A byte-identical copy of `of` at `path`, holding no chunks of its own.
    fn copy_holding_no_chunks(conn: &Connection, of: &str, path: &str) {
        conn.execute("UPDATE files SET sha256 = x'01' WHERE path = ?1", [of])
            .unwrap();
        conn.execute(
            "INSERT INTO files (path, mtime, size, sha256) VALUES (?1, 0, 0, x'01')",
            [path],
        )
        .unwrap();
    }

    #[test]
    fn vectors_from_another_model_are_dropped_with_their_files() {
        let dir = std::env::temp_dir().join(format!("vinosearch-model-{}", std::process::id()));
        let conn = open(&dir.join("i.sqlite")).unwrap();
        let tag = |kind: Kind, t: &str| (kind, t.to_owned());
        let v1 = [
            tag(Kind::Text, "text-1"),
            tag(Kind::Document, "text-1"),
            tag(Kind::Image, "text-1+vision-1/140"),
        ];
        assert!(
            purge_models_but(&conn, &v1).unwrap().is_empty(),
            "a fresh index has no record: nothing dropped"
        );
        add_file(&conn, "/notes.md", &[0, 1]);
        add_file(&conn, "/cat.png", &[2]);
        conn.execute("UPDATE chunks SET kind = 1 WHERE file_id = (SELECT id FROM files WHERE path = '/cat.png')", []).unwrap();
        copy_holding_no_chunks(&conn, "/cat.png", "/copy.png");
        assert!(
            purge_models_but(&conn, &v1).unwrap().is_empty(),
            "the same models again: nothing dropped"
        );
        assert_eq!(counts(&conn).unwrap(), (3, 3));

        let v2 = [
            tag(Kind::Text, "text-1"),
            tag(Kind::Document, "text-1"),
            tag(Kind::Image, "text-1+vision-2/140"),
        ];
        assert_eq!(
            purge_models_but(&conn, &v2).unwrap(),
            [(Kind::Image, 2)],
            "a new vision encoder: the images go, the copy included"
        );
        assert_eq!(counts(&conn).unwrap(), (1, 2), "text stays");
        assert!(is_indexed(&conn, "/notes.md").unwrap());
        assert!(purge_models_but(&conn, &v2).unwrap().is_empty());

        let v3 = [
            tag(Kind::Text, "text-2"),
            tag(Kind::Document, "text-2"),
            tag(Kind::Image, "text-1+vision-2/140"),
        ];
        let purged = purge_models_but(&conn, &v3).unwrap();
        assert_eq!(purged, [(Kind::Text, 1), (Kind::Document, 0)]);
        assert_eq!(
            counts(&conn).unwrap(),
            (0, 0),
            "a new text model: everything of that kind goes"
        );
        let recorded: String = conn
            .query_row("SELECT value FROM meta WHERE key = 'model.text'", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(recorded, "text-2");
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn ocr_only_image_tag_change_marks_holder_without_dropping_chunks() {
        let dir = std::env::temp_dir().join(format!("vinosearch-ocr-soft-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let cat_path = dir.join("cat.png");
        fs::write(&cat_path, b"img-bytes").unwrap();
        let (disk_mtime, disk_size) =
            crate::index::stamp_of(&fs::metadata(&cat_path).unwrap()).unwrap();
        let mut conn = open(&dir.join("i.sqlite")).unwrap();
        let tag = |kind: Kind, t: &str| (kind, t.to_owned());
        let v1 = [
            tag(Kind::Text, "text-1"),
            tag(Kind::Document, "text-1"),
            tag(Kind::Image, "text-1+vision-1/140+ocr:v1/4"),
        ];
        assert!(purge_models_but(&conn, &v1).unwrap().is_empty());

        add_file(&conn, "/notes.md", &[0]);
        let cat_key = cat_path.to_str().unwrap().to_owned();
        let copy_path = dir.join("copy.png");
        let copy_key = copy_path.to_str().unwrap().to_owned();
        add_file(&conn, &cat_key, &[1, 2]);
        conn.execute(
            "UPDATE files SET mtime = ?1, size = ?2 WHERE path = ?3",
            params![disk_mtime, disk_size, &cat_key],
        )
        .unwrap();
        let cat_id: i64 = conn
            .query_row("SELECT id FROM files WHERE path = ?1", [&cat_key], |r| {
                r.get(0)
            })
            .unwrap();
        conn.execute(
            "UPDATE chunks SET kind = ?1 WHERE id = (SELECT min(id) FROM chunks WHERE file_id = ?2)",
            params![Kind::Image as i64, cat_id],
        )
        .unwrap();
        conn.execute(
            "UPDATE chunks SET kind = ?1 WHERE id = (SELECT max(id) FROM chunks WHERE file_id = ?2)",
            params![Kind::Document as i64, cat_id],
        )
        .unwrap();
        copy_holding_no_chunks(&conn, &cat_key, &copy_key);

        let v2 = [
            tag(Kind::Text, "text-1"),
            tag(Kind::Document, "text-1"),
            tag(Kind::Image, "text-1+vision-1/140+ocr:v1/5"),
        ];
        assert_eq!(purge_models_but(&conn, &v2).unwrap(), [(Kind::Image, 1)]);

        let (mtime, has_sha, reindex): (i64, bool, i64) = conn
            .query_row(
                "SELECT mtime, sha256 IS NOT NULL, reindex FROM files WHERE path = ?1",
                [&cat_key],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap();
        assert_eq!(mtime, disk_mtime, "mtime stays intact");
        assert!(has_sha, "sha256 stays intact");
        assert_eq!(reindex, 1, "holder is marked for reindex");

        let copy_reindex: i64 = conn
            .query_row(
                "SELECT reindex FROM files WHERE path = ?1",
                [&copy_key],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(copy_reindex, 0, "duplicate copy is not marked");

        let holder_chunks_before: i64 = conn
            .query_row(
                "SELECT count(*) FROM chunks WHERE file_id = ?1",
                [cat_id],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(
            holder_chunks_before, 2,
            "existing chunks remain searchable until refresh"
        );
        assert!(is_indexed(&conn, &cat_key).unwrap());

        let image_types = crate::index::FileTypes::new(&vinosearch_shared::config::Formats {
            images: vinosearch_shared::config::ImageFormat {
                enabled: Some(true),
                ..Default::default()
            },
            ..Default::default()
        })
        .unwrap();
        let stale = crate::index::stale_with_mtime(&conn, &dir, &Excludes::default(), &image_types)
            .unwrap();
        assert!(
            stale.contains(&(cat_path.clone(), disk_mtime)),
            "stale_with_mtime() queues marked holder with its disk mtime"
        );
        assert!(
            stale.contains(&(copy_path.clone(), i64::MAX)),
            "stale_with_mtime() still detects deleted copy"
        );

        let seen = crate::index::Seen {
            path: &cat_path,
            key: &cat_key,
            kind: Kind::Image,
            mtime: disk_mtime,
            size: disk_size,
        };
        let hash: Vec<u8> = conn
            .query_row(
                "SELECT sha256 FROM files WHERE path = ?1",
                [&cat_key],
                |r| r.get(0),
            )
            .unwrap();
        let chunked = crate::index::Chunked::for_test(vec![(1, "updated ocr".into())]);
        crate::index::write_file(&mut conn, &seen, &hash, &chunked).unwrap();

        let (id_after, reindex_after): (i64, i64) = conn
            .query_row(
                "SELECT id, reindex FROM files WHERE path = ?1",
                [&cat_key],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(id_after, cat_id, "write_file refreshes holder in place");
        assert_eq!(reindex_after, 0, "reindex flag cleared after refresh");
        let stale_after =
            crate::index::stale_with_mtime(&conn, &dir, &Excludes::default(), &image_types)
                .unwrap();
        assert!(
            !stale_after.iter().any(|(p, _)| p == &cat_path),
            "stale_with_mtime() no longer queues holder after refresh"
        );
        let copy_chunks: i64 = conn
            .query_row(
                "SELECT count(*) FROM chunks c JOIN files f ON f.id = c.file_id WHERE f.path = ?1",
                [&copy_key],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(
            copy_chunks, 0,
            "hand_over must not duplicate chunks onto copy"
        );

        let v3 = [
            tag(Kind::Text, "text-1"),
            tag(Kind::Document, "text-1"),
            tag(Kind::Image, "text-1+vision-2/140+ocr:v1/5"),
        ];
        conn.execute(
            "UPDATE chunks SET kind = ?1 WHERE file_id = ?2",
            params![Kind::Image as i64, cat_id],
        )
        .unwrap();
        assert_eq!(purge_models_but(&conn, &v3).unwrap(), [(Kind::Image, 2)]);
        assert!(!is_indexed(&conn, &cat_key).unwrap());
        assert!(!is_indexed(&conn, &copy_key).unwrap());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn deleting_marked_holder_hands_reindex_flag_to_copy() {
        let dir =
            std::env::temp_dir().join(format!("vinosearch-ocr-handover-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let conn = open(&dir.join("i.sqlite")).unwrap();
        add_file(&conn, "/a.png", &[1]);
        copy_holding_no_chunks(&conn, "/a.png", "/b.png");
        conn.execute("UPDATE files SET reindex = 1 WHERE path = '/a.png'", [])
            .unwrap();
        conn.execute("DELETE FROM files WHERE path = '/a.png'", [])
            .unwrap();
        let (copy_reindex, copy_chunks): (i64, i64) = conn
            .query_row(
                "SELECT f.reindex, (SELECT count(*) FROM chunks c WHERE c.file_id = f.id)
                 FROM files f WHERE f.path = '/b.png'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(copy_chunks, 1);
        assert_eq!(copy_reindex, 1, "copy inherits reindex mark");
        let _ = fs::remove_dir_all(&dir);
    }
}
