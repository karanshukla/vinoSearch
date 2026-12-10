//! What OCR read, kept by the content's hash and page, so a page is read once
//! (#272). OCR is the slowest step there is (about 0.6 s a page on the NPU,
//! seconds on the CPU), and without this its text goes with the file's
//! chunks: a model change that drops vectors, a re-index, or a scan stopped
//! at page 80 of 100 would read every page again. Inside `index.sqlite`, so
//! encryption at rest covers it as it covers the chunks.

use crate::ml::embed::Embed;
use anyhow::Result;
use image::RgbImage;
use rusqlite::{Connection, OptionalExtension, params};
use std::borrow::Borrow;
use std::time::{SystemTime, UNIX_EPOCH};

/// What a page's text was read with: the OCR model's revision and what this
/// build keeps of what it reads. A change to either reads pages again.
pub fn reader() -> String {
    format!(
        "{}/{}",
        crate::ml::model::OCR_REVISION,
        crate::ml::ocr::READING
    )
}

/// An entry whose content no indexed file has any more is kept this long
/// after it was last used, so a file deleted and put back, or an index
/// rebuilt, still finds it.
pub const KEEP_UNUSED_SECONDS: i64 = 30 * 24 * 3600;

pub fn create(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS ocr_cache (
             sha256 BLOB NOT NULL,
             page INTEGER NOT NULL,
             reader TEXT NOT NULL,
             text TEXT NOT NULL,
             used INTEGER NOT NULL,
             PRIMARY KEY (sha256, page, reader)
         ) WITHOUT ROWID;",
    )?;
    Ok(())
}

/// The lines OCR reads in page `page` of the content hashed `hash` (0 for an
/// image), from the cache, else drawn by `draw`, read, and kept. An Err from
/// `draw` or the OCR is returned as is and nothing is kept (pinned by
/// `tests::a_page_is_read_once`, `tests::a_page_with_no_text_is_kept_too`,
/// `tests::a_page_that_does_not_draw_is_not_kept`).
pub fn read<E: Embed, I: Borrow<RgbImage>>(
    conn: &Connection,
    emb: &mut E,
    hash: &[u8],
    page: usize,
    draw: impl FnOnce() -> Result<I>,
) -> Result<Vec<String>> {
    let reader = reader();
    let now = now();
    let kept: Option<String> = conn
        .query_row(
            "SELECT text FROM ocr_cache WHERE sha256 = ?1 AND page = ?2 AND reader = ?3",
            params![hash, page as i64, reader],
            |r| r.get(0),
        )
        .optional()?;
    if let Some(text) = kept {
        conn.execute(
            "UPDATE ocr_cache SET used = ?4 WHERE sha256 = ?1 AND page = ?2 AND reader = ?3",
            params![hash, page as i64, reader, now],
        )?;
        return Ok(lines(&text));
    }
    let img = draw()?;
    let lines = emb.read_text(img.borrow())?;
    conn.execute(
        "INSERT OR REPLACE INTO ocr_cache (sha256, page, reader, text, used)
         VALUES (?1, ?2, ?3, ?4, ?5)",
        params![hash, page as i64, reader, lines.join("\n"), now],
    )?;
    Ok(lines)
}

fn lines(text: &str) -> Vec<String> {
    if text.is_empty() {
        Vec::new()
    } else {
        text.split('\n').map(str::to_owned).collect()
    }
}

/// Drops what another reader read, and what no indexed file holds and wasn't
/// used for KEEP_UNUSED_SECONDS (pinned by
/// `tests::prune_drops_other_readers_and_long_unused_content_no_file_holds`).
pub fn prune(conn: &Connection) -> Result<usize> {
    Ok(conn.execute(
        "DELETE FROM ocr_cache
         WHERE reader != ?1
            OR (used < ?2 AND NOT EXISTS (SELECT 1 FROM files f WHERE f.sha256 = ocr_cache.sha256))",
        params![reader(), now() - KEEP_UNUSED_SECONDS],
    )?)
}

fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::index::test_support::Scratch;
    use crate::ml::embed::FakeEmbed;

    fn reading(text: &str) -> FakeEmbed {
        FakeEmbed {
            reads: Some(text.to_owned()),
            ..FakeEmbed::default()
        }
    }

    #[test]
    fn a_page_is_read_once() {
        let dir = Scratch::new("ocr-cache-once");
        let conn = dir.db();
        let mut emb = reading("invoice 20431");
        let first = read(&conn, &mut emb, b"hash", 3, || Ok(RgbImage::new(1, 1))).unwrap();
        let again = read(&conn, &mut emb, b"hash", 3, || -> Result<RgbImage> {
            panic!("drawn again")
        })
        .unwrap();
        assert_eq!(
            (first, again),
            (
                vec!["invoice 20431".to_owned()],
                vec!["invoice 20431".to_owned()]
            )
        );
        assert_eq!(emb.ocr_reads, 1);
        read(&conn, &mut emb, b"hash", 4, || Ok(RgbImage::new(1, 1))).unwrap();
        read(&conn, &mut emb, b"other", 3, || Ok(RgbImage::new(1, 1))).unwrap();
        assert_eq!(emb.ocr_reads, 3, "another page or content is read");
    }

    #[test]
    fn a_page_with_no_text_is_kept_too() {
        let dir = Scratch::new("ocr-cache-empty");
        let conn = dir.db();
        let mut emb = FakeEmbed::default();
        assert!(
            read(&conn, &mut emb, b"h", 1, || Ok(RgbImage::new(1, 1)))
                .unwrap()
                .is_empty()
        );
        let again = read(&conn, &mut emb, b"h", 1, || -> Result<RgbImage> {
            panic!("drawn again")
        });
        assert!(again.unwrap().is_empty());
    }

    #[test]
    fn a_page_that_does_not_draw_is_not_kept() {
        let dir = Scratch::new("ocr-cache-err");
        let conn = dir.db();
        let mut emb = reading("x");
        let err = read(&conn, &mut emb, b"h", 1, || -> Result<RgbImage> {
            anyhow::bail!("pdftoppm stopped")
        });
        assert!(err.is_err());
        let n: i64 = conn
            .query_row("SELECT count(*) FROM ocr_cache", [], |r| r.get(0))
            .unwrap();
        assert_eq!(n, 0);
    }

    #[test]
    fn prune_drops_other_readers_and_long_unused_content_no_file_holds() {
        let dir = Scratch::new("ocr-cache-prune");
        let conn = dir.db();
        let old = now() - KEEP_UNUSED_SECONDS - 60;
        conn.execute(
            "INSERT INTO files (path, mtime, size, sha256) VALUES ('/a.pdf', 0, 0, x'aa')",
            [],
        )
        .unwrap();
        let rows = [
            (vec![0xaau8], reader(), old),
            (vec![0xbb], reader(), old),
            (vec![0xcc], reader(), now()),
            (vec![0xaa], "an older model/1".to_owned(), now()),
        ];
        for (hash, reader, used) in &rows {
            conn.execute(
                "INSERT INTO ocr_cache (sha256, page, reader, text, used) VALUES (?1, 1, ?2, 't', ?3)",
                params![hash, reader, used],
            )
            .unwrap();
        }
        assert_eq!(prune(&conn).unwrap(), 2);
        let left: Vec<Vec<u8>> = conn
            .prepare("SELECT sha256 FROM ocr_cache ORDER BY sha256")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert_eq!(
            left,
            [vec![0xaa], vec![0xcc]],
            "held by a file, or used lately"
        );
    }
}
