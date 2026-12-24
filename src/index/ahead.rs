//! A long document's parsed text, held between the runs of parts that embed
//! it. Every format but PDF is parsed whole whichever run is wanted, about
//! 0.9 s for a 6 MB spreadsheet, and that one takes 79 runs.
//!
//! In memory only: the text is as private as the index, which may be encrypted.

use super::document_parts;
use crate::extract::{Extract, PART_CHUNKS, PARTS_AT_ONCE, Parser, paged};
use anyhow::Result;
use std::path::{Path, PathBuf};

/// Parts read at once: 3,600 chunks, some 3 MB of text. Not the whole file,
/// to bound what is held and what the extractor sends back.
const PARTS_AHEAD: usize = 40 * PARTS_AT_ONCE;

/// One file's text is enough, as `index_rest` finishes a file before the next.
#[derive(Default)]
pub struct ReadAhead(Option<Held>);

struct Held {
    path: PathBuf,
    hash: Vec<u8>,
    from: usize,
    chunks: Vec<(usize, String)>,
    /// How many parts the whole file has.
    parts: usize,
}

impl Held {
    fn has(&self, path: &Path, hash: &[u8], from: usize) -> bool {
        self.path == path
            && self.hash == hash
            && from >= self.from
            && from + PARTS_AT_ONCE <= self.from + PARTS_AHEAD
    }
}

impl ReadAhead {
    /// Parts `from..from + PARTS_AT_ONCE` of `path`, whose content is `bytes`
    /// and hashes to `hash`, parsed by `parse` only if they aren't held (pinned
    /// by `tests::runs_within_what_is_held_parse_once`). Pages, slides and
    /// chapters go through `document_parts` a run at a time: one can be any
    /// length, where another part is PART_CHUNKS chunks.
    pub(super) fn run(
        &mut self,
        path: &Path,
        (bytes, hash): (&[u8], &[u8]),
        from: usize,
        parse: Parser,
    ) -> Result<Extract> {
        if paged(path) {
            self.clear();
            return document_parts(path, bytes, from, parse);
        }
        let held = match self.0.take().filter(|h| h.has(path, hash, from)) {
            Some(held) => held,
            None => {
                let run = parse(path, bytes, from, PARTS_AHEAD)?;
                Held {
                    path: path.to_owned(),
                    hash: hash.to_owned(),
                    from,
                    chunks: run.chunks,
                    parts: run.parts,
                }
            }
        };
        let held = self.0.insert(held);
        Ok(Extract {
            parts: held.parts,
            chunks: held
                .chunks
                .iter()
                .skip((from - held.from) * PART_CHUNKS)
                .take(PARTS_AT_ONCE * PART_CHUNKS)
                .cloned()
                .collect(),
            ..Extract::default()
        })
    }

    pub(super) fn clear(&mut self) {
        self.0 = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    thread_local! {
        static PARSES: Cell<usize> = const { Cell::new(0) };
    }

    fn counted(path: &Path, bytes: &[u8], from: usize, count: usize) -> Result<Extract> {
        PARSES.set(PARSES.get() + 1);
        crate::extract::parts(path, bytes, from, count)
    }

    /// A CSV with a row to a chunk.
    fn csv(rows: usize) -> Vec<u8> {
        let mut out = String::from("n,text\n");
        for i in 0..rows {
            out.push_str(&format!("{i},{}\n", "w".repeat(700)));
        }
        out.into_bytes()
    }

    #[test]
    fn runs_within_what_is_held_parse_once() {
        let (path, bytes) = (Path::new("/a.csv"), csv(1000));
        let mut ahead = ReadAhead::default();
        for from in (0..334).step_by(PARTS_AT_ONCE) {
            let run = ahead.run(path, (&bytes, b"1"), from, counted).unwrap();
            let alone = crate::extract::parts(path, &bytes, from, PARTS_AT_ONCE).unwrap();
            assert_eq!(run, alone, "from part {from}");
        }
        assert_eq!(PARSES.get(), 1);
    }

    #[test]
    fn a_file_longer_than_is_held_is_read_on_with_nothing_missed() {
        let rows = (PARTS_AHEAD + PARTS_AT_ONCE) * PART_CHUNKS;
        let (path, bytes) = (Path::new("/a.csv"), csv(rows));
        let mut ahead = ReadAhead::default();
        let mut got = Vec::new();
        // From a part the runs don't line up on, as an older build may leave.
        for from in (7..PARTS_AHEAD + PARTS_AT_ONCE).step_by(PARTS_AT_ONCE) {
            got.extend(
                ahead
                    .run(path, (&bytes, b"1"), from, counted)
                    .unwrap()
                    .chunks,
            );
        }
        let all = crate::extract::chunks(path, &bytes).unwrap();
        assert_eq!(got, all[7 * PART_CHUNKS..]);
        assert_eq!(PARSES.get(), 2);
    }

    #[test]
    fn another_file_or_changed_content_is_parsed_again() {
        let mut ahead = ReadAhead::default();
        let (old, new) = (csv(400), csv(500));
        let mut parts = |path: &str, bytes: &[u8], hash: &[u8]| {
            let run = ahead.run(Path::new(path), (bytes, hash), 30, counted);
            (run.unwrap().parts, PARSES.get())
        };
        assert_eq!(parts("/a.csv", &old, b"1"), (134, 1));
        assert_eq!(parts("/a.csv", &new, b"2"), (167, 2));
        assert_eq!(parts("/b.csv", &new, b"2"), (167, 3));
    }

    #[test]
    fn a_document_that_does_not_parse_leaves_nothing_held() {
        let mut ahead = ReadAhead::default();
        let bytes = csv(10);
        let path = Path::new("/a.csv");
        ahead.run(path, (&bytes, b"1"), 0, counted).unwrap();
        let broken = ahead.run(Path::new("/a.xlsx"), (b"not a sheet", b"2"), 0, counted);
        assert!(broken.is_err());
        assert!(ahead.0.is_none());
    }
}
