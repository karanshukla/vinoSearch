//! Files -> chunks -> embeddings in SQLite, and brute-force search over them.
//! A text file is many chunks; an image is one, embedded from its pixels.
//!
//! Embeddings can be partly inverted back to their text, so the index is as
//! sensitive as the files it covers: encrypted at rest when `encryption` is
//! on, plaintext readable only by the user otherwise.

mod ahead;
mod among;
pub mod code;
pub mod encryption;
pub mod estimate;
mod filter;
pub mod media;
pub mod names;
pub(crate) mod ocr_cache;
pub mod opened;
pub mod photos;
mod purge;
mod query;
mod schema;
pub mod seal;
pub mod searches;
mod similar;
pub(crate) mod tokens;
mod vectors;
mod words;

pub use ahead::ReadAhead;
pub use among::{Among, list};
pub use filter::Query;
pub use filter::listed_kind;
pub use purge::*;
pub use query::*;
pub use schema::open;
pub use similar::{similar, similar_images};
pub use vectors::Vectors;
pub use words::Words;

use crate::config::{Excludes, Formats};
use crate::extract::{Extract, MAX_PARTS, PARTS_AT_ONCE, Parser, cut};
use crate::ml::embed::{DIM, Embed, Embedder, document_text};
use anyhow::{Context, Result, bail};
use rusqlite::{Connection, OptionalExtension, params};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::ops::ControlFlow;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;
use tokens::Size;
use walkdir::WalkDir;

pub(crate) const CHUNK_CHARS: usize = 900;
pub(crate) const MAX_FILE_BYTES: u64 = 1 << 20;
/// A document's or prose file's text, all parts together: ~5,000 pages.
pub(crate) const MAX_TEXT_BYTES: u64 = 16 << 20;
const PROSE: &[&str] = &["txt", "md", "rst", "org", "tex"];
/// Prose and markup; code is `code::EXTENSIONS`. No config formats: they
/// are where credentials live (pinned by `tests::config_files_are_not_indexed`).
pub(crate) const TEXT_EXTENSIONS: &[&str] = &["md", "txt", "rst", "org", "tex", "html", "htm"];
/// Always build output, caches, reports or vendored code. Generic names
/// (`bin`, `out`, `lib`) are left out (pinned by
/// `tests::generated_trees_and_files_are_skipped`).
const SKIP_DIRS: &[&str] = &[
    "node_modules",
    "bower_components",
    "dist",
    "target",
    "build",
    "_build",
    "obj",
    "__pycache__",
    "venv",
    "site-packages",
    "miniconda3",
    "anaconda3",
    "miniforge3",
    "mambaforge",
    "vendor",
    "Pods",
    "DerivedData",
    "elm-stuff",
    "coverage",
    "htmlcov",
];
const SKIP_DIR_PREFIXES: &[&str] = &["cmake-build-"];
/// `Kind::max_bytes` for media, which `formats.media.max_minutes` limits by duration.
const HELD_BY_DURATION: u64 = u64::MAX;

use vinosearch_shared::limits::MAX_IMAGE_BYTES;
use vinosearch_shared::xdg;
/// Documents are parsed whole in memory; their text is held to MAX_TEXT_BYTES.
pub(crate) const MAX_DOCUMENT_BYTES: u64 = 32 << 20;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Text = 0,
    Image = 1,
    /// PDF, Office or spreadsheet text, or OCR of an image; searched apart from text.
    Document = 2,
    /// Source code: on only when asked for, searched only by `code:` queries.
    Code = 3,
    Session = 4,
    /// Audio and video: sound in 10 s windows numbered by first second, then
    /// frames from `extract::media::FRAME_LINES` up. Embedded last, from `index_rest`.
    Media = 5,
}

impl Kind {
    pub const ALL: [Kind; 6] = [
        Kind::Text,
        Kind::Document,
        Kind::Image,
        Kind::Code,
        Kind::Session,
        Kind::Media,
    ];

    fn from_db(v: i64) -> Self {
        match v {
            1 => Kind::Image,
            2 => Kind::Document,
            3 => Kind::Code,
            4 => Kind::Session,
            5 => Kind::Media,
            _ => Kind::Text,
        }
    }

    fn max_bytes(self, path: &Path) -> u64 {
        match self {
            Kind::Text if is_prose(path) => MAX_TEXT_BYTES,
            Kind::Text | Kind::Code => MAX_FILE_BYTES,
            Kind::Image => MAX_IMAGE_BYTES,
            Kind::Document | Kind::Session => MAX_DOCUMENT_BYTES,
            Kind::Media => HELD_BY_DURATION,
        }
    }

    /// What made this kind's vectors: model revisions and anything else that
    /// changes them or what a hit points at. Vectors with another tag score
    /// wrongly without erroring, so they are dropped.
    pub fn model_tag(self) -> String {
        match self {
            Kind::Text | Kind::Document | Kind::Code => crate::ml::model::REVISION.to_owned(),
            // The text model's vectors, but a hit's stamp needs paragraph chunks.
            Kind::Session => format!("{}+paragraphs", crate::ml::model::REVISION),
            Kind::Image => format!(
                "{}+{}/{}+ocr:{}/{}",
                crate::ml::model::REVISION,
                crate::ml::model::VISION_REVISION,
                crate::ml::vision::SOFT_TOKENS,
                crate::ml::model::OCR_REVISION,
                crate::ml::ocr::READING,
            ),
            Kind::Media => format!(
                "{}+{}/{}+audio:{}+{}",
                crate::ml::model::REVISION,
                crate::ml::model::VISION_REVISION,
                crate::ml::vision::SOFT_TOKENS,
                crate::ml::model::AUDIO_REVISION,
                crate::ml::model::AUDIO_TEXT_REVISION,
            ),
        }
    }

    fn meta_key(self) -> &'static str {
        match self {
            Kind::Text => "model.text",
            Kind::Document => "model.document",
            Kind::Image => "model.image",
            Kind::Code => "model.code",
            Kind::Session => "model.session",
            Kind::Media => "model.media",
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct FileTypes {
    images: Vec<String>,
    documents: bool,
    code: bool,
    sessions: bool,
    sessions_dirs: Vec<PathBuf>,
    media: bool,
    max_media_seconds: Option<f64>,
    /// Whether files whose contents aren't indexed are found by name.
    names: bool,
    ignores: SharedIgnores,
}

/// Ignore files read, shared by clones; not part of equality.
#[derive(Debug, Clone, Default)]
struct SharedIgnores(std::sync::Arc<crate::index::code::Ignores>);

impl PartialEq for SharedIgnores {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

impl FileTypes {
    pub fn new(formats: &Formats) -> Result<Self> {
        Ok(Self {
            images: formats.image_extensions()?,
            documents: formats.documents_enabled(),
            code: formats.code_enabled(),
            sessions: formats.sessions_enabled(),
            sessions_dirs: sessions_dirs(),
            media: formats.media_enabled() && crate::extract::media::ffmpeg(),
            max_media_seconds: formats.media_max_seconds()?,
            names: formats.names_enabled(),
            ignores: SharedIgnores::default(),
        })
    }

    #[cfg(test)]
    pub fn with_media(mut self, on: bool, max_seconds: Option<f64>) -> Self {
        self.media = on;
        self.max_media_seconds = max_seconds;
        self
    }

    #[cfg(test)]
    pub fn with_sessions(mut self, on: bool, dir: Option<PathBuf>) -> Self {
        self.sessions = on;
        self.sessions_dirs = dir.into_iter().collect();
        self
    }

    /// vinoWhisper's session folders, and whether sessions are on; each is its
    /// own root since the walk of a home folder skips hidden directories.
    pub fn sessions_dirs(&self) -> (&[PathBuf], bool) {
        (&self.sessions_dirs, self.sessions)
    }

    /// A notebook is a document, so a plain search finds it, but is left out by
    /// the same names and ignore files as code (pinned by
    /// `tests::a_notebook_is_a_document_even_with_code_on`,
    /// `tests::a_notebook_named_for_secrets_is_not_taken`,
    /// `tests::a_git_ignored_notebook_is_not_taken`).
    pub fn kind(&self, path: &Path) -> Option<Kind> {
        let session = crate::extract::is_session(path);
        if !session && self.in_sessions_dir(path) {
            return None;
        }
        if session {
            return self.sessions.then_some(Kind::Session);
        }
        if text_file(path) {
            return Some(Kind::Text);
        }
        if crate::index::code::is_code(path) {
            return (self.code && !self.ignores.0.left_out(path)).then_some(Kind::Code);
        }
        if self.documents && crate::extract::is_document(path) {
            let left_out = crate::extract::is_notebook(path) && self.ignores.0.left_out(path);
            return (!left_out).then_some(Kind::Document);
        }
        let ext = path.extension()?.to_str()?.to_ascii_lowercase();
        if self.media && crate::config::MEDIA_EXTENSIONS.contains(&ext.as_str()) {
            return Some(Kind::Media);
        }
        self.images.contains(&ext).then_some(Kind::Image)
    }

    /// Whether `path` is found by its name while its contents aren't indexed.
    /// Hidden files aren't, as hidden folders aren't walked (pinned by
    /// `index::names::tests::a_hidden_file_is_not_kept`).
    pub fn keeps_name(&self, path: &Path) -> bool {
        let hidden = path
            .file_name()
            .is_none_or(|n| n.to_string_lossy().starts_with('.'));
        self.names && !hidden && !self.in_sessions_dir(path)
    }

    /// Inside vinoWhisper's folders only sessions are taken: anything else
    /// there is a live transcript or a half-written bundle (pinned by
    /// `tests::a_live_transcript_or_half_written_bundle_in_vinowhispers_folder_is_not_taken`,
    /// `tests::a_live_transcript_in_the_flatpaks_folder_is_not_taken_either`).
    fn in_sessions_dir(&self, path: &Path) -> bool {
        self.sessions_dirs.iter().any(|d| path.starts_with(d))
    }
}

pub const VINOWHISPER_FLATPAK: &str = "io.github.karanshukla.vinowhisper";

/// vinoWhisper's session folders, canonical: native data and its Flatpak's.
/// In our Flatpak XDG_DATA_HOME is ours, so a native one's is the real home's.
fn sessions_dirs() -> Vec<PathBuf> {
    let native = match vinosearch_shared::sandbox::flatpak_id() {
        Some(_) => vinosearch_shared::sandbox::host_data_home(),
        None => xdg::data_home().ok(),
    };
    sessions_dirs_in(native, xdg::home().ok())
}

fn sessions_dirs_in(native_data: Option<PathBuf>, home: Option<PathBuf>) -> Vec<PathBuf> {
    let flatpak_data = home.map(|h| h.join(".var/app").join(VINOWHISPER_FLATPAK).join("data"));
    let mut dirs: Vec<PathBuf> = Vec::new();
    for data in [native_data, flatpak_data].into_iter().flatten() {
        let dir = data.join("vinowhisper/transcripts");
        let dir = fs::canonicalize(&dir).unwrap_or(dir);
        if !dirs.contains(&dir) {
            dirs.push(dir);
        }
    }
    dirs
}

pub fn default_db() -> Result<PathBuf> {
    Ok(xdg::data_home()?.join("vinosearch/index.sqlite"))
}

pub(crate) fn wanted(path: &Path, types: &FileTypes) -> bool {
    types.kind(path).is_some()
}

fn is_prose(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| PROSE.contains(&e.to_ascii_lowercase().as_str()))
}

fn text_file(path: &Path) -> bool {
    !crate::index::code::is_code_by_name(path)
        && path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| TEXT_EXTENSIONS.contains(&e.to_ascii_lowercase().as_str()))
}

pub(crate) fn skipped_dir(name: &str) -> bool {
    name.starts_with('.')
        || SKIP_DIRS.contains(&name)
        || SKIP_DIR_PREFIXES.iter().any(|p| name.starts_with(p))
}

/// Minimum characters for a trailing fragment before rebalancing or merging it
/// back into the previous chunk, avoiding tiny ungrounded tail vectors
/// (pinned by `tests::long_lines_never_leave_tiny_orphan_tail_chunk`,
/// `tests::short_line_after_split_long_line_keeps_newline_separator`).
const MIN_TAIL_CHARS: usize = 80;
const MIN_MERGE_CHARS: usize = 40;

/// Line-aligned chunks as big as `tokens::fits` allows: up to CHUNK_CHARS, and
/// no more tokens than the model reads, so no text is left out of the
/// embedding. A longer line is split between words, else on char boundaries.
pub fn chunk(text: &str) -> Vec<(usize, String)> {
    let mut out: Vec<(usize, String)> = Vec::new();
    let mut cur = String::new();
    let mut size = Size::default();
    let mut start = 1;
    let newline = Size::of("\n");
    for (i, line) in text.lines().enumerate() {
        if !cur.is_empty() && !(size + Size::of(line) + newline).fits() {
            flush_chunk(&mut out, start, std::mem::take(&mut cur));
            size = Size::default();
        }
        if cur.is_empty() {
            start = i + 1;
        }
        let mut rest = line;
        let mut split_here = false;
        while !tokens::fits(rest) {
            let cut = long_line_cut(rest);
            out.push((i + 1, rest[..cut].to_string()));
            rest = &rest[cut..];
            split_here = true;
        }
        if split_here && rest.trim().chars().count() < MIN_TAIL_CHARS && !rest.trim().is_empty() {
            let (last_line, last_text) = out.pop().expect("split pushed at least one chunk");
            let combined = format!("{last_text}{rest}");
            let mid = balanced_cut(&combined);
            out.push((last_line, combined[..mid].to_string()));
            cur.push_str(&combined[mid..]);
            cur.push('\n');
            size = Size::of(&cur);
            start = last_line;
            continue;
        }
        cur.push_str(rest);
        cur.push('\n');
        size = size + Size::of(rest) + newline;
    }
    if !cur.trim().is_empty() {
        flush_chunk(&mut out, start, cur);
    }
    out.retain(|(_, c)| !c.trim().is_empty());
    out
}

/// Push `chunk`, or merge a short fragment back into the previous chunk when
/// the combined text still fits both the character and token budgets.
fn flush_chunk(out: &mut Vec<(usize, String)>, start: usize, chunk: String) {
    if chunk.trim().is_empty() {
        return;
    }
    if chunk.trim().chars().count() < MIN_MERGE_CHARS
        && let Some((prev_line, prev)) = out.last_mut()
    {
        let sep = if *prev_line != start && !prev.ends_with('\n') {
            "\n"
        } else {
            ""
        };
        let merged = format!("{prev}{sep}{chunk}");
        if Size::of(merged.trim_end()).fits() {
            *prev = merged;
            return;
        }
    }
    out.push((start, chunk));
}

/// Split `s` roughly in half on a word boundary so neither half is a tiny tail.
fn balanced_cut(s: &str) -> usize {
    let mid = cut(s, s.len() / 2).len();
    let left_space = s[..mid].rfind(' ');
    let right_space = s[mid..].find(' ').map(|i| mid + i);
    let chosen = match (left_space, right_space) {
        (Some(l), Some(r)) if r - mid < mid - l => r + 1,
        (Some(l), _) => l + 1,
        (None, Some(r)) => r + 1,
        (None, None) => mid,
    };
    if chosen > 0 && Size::of(&s[..chosen]).fits() && Size::of(&s[chosen..]).fits() {
        chosen
    } else {
        long_line_cut(s)
    }
}

/// Where to end a chunk of a line that doesn't fit one: after a space in the back
/// half if there is one (a PDF page's text layer is often a few very long
/// lines), else at the last char boundary that fits (pinned by
/// `tests::long_lines_split_between_words`,
/// `tests::long_lines_split_on_char_boundaries`).
fn long_line_cut(line: &str) -> usize {
    let mut start = cut(line, CHUNK_CHARS);
    while !tokens::fits(start) {
        start = cut(start, start.len() * 9 / 10);
    }
    match start.rfind(' ').filter(|&i| i >= start.len() / 2) {
        Some(space) => space + 1,
        None => start.len(),
    }
}

fn to_blob(v: &[f32]) -> Vec<u8> {
    v.iter().flat_map(|x| x.to_le_bytes()).collect()
}

fn from_blob(b: &[u8]) -> Option<Vec<f32>> {
    (b.len() == DIM * 4).then(|| {
        b.as_chunks::<4>()
            .0
            .iter()
            .map(|c| f32::from_le_bytes(*c))
            .collect()
    })
}

#[derive(Default)]
pub struct Stats {
    pub files_seen: usize,
    pub files_embedded: usize,
    pub chunks: usize,
    pub removed: usize,
    pub duplicates: usize,
    pub no_decoder: usize,
}

/// Whether a directory between `root` and `path` is hidden or build output.
/// `path`'s own name is for `wanted` or its own walk to judge (pinned by
/// `tests::skipped_under_judges_parent_directories_only`).
pub fn skipped_under(root: &Path, path: &Path) -> bool {
    path.strip_prefix(root)
        .ok()
        .and_then(Path::parent)
        .is_some_and(|dirs| {
            dirs.components()
                .any(|c| skipped_dir(&c.as_os_str().to_string_lossy()))
        })
}

/// A directory, and not a symlink to one. Following a link would index its
/// target under the link's path, where exclusions (canonical paths) miss it.
pub fn is_real_dir(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|m| m.is_dir())
}

/// Follows no links, `root` included (pinned by `tests::walk_does_not_follow_symlinks`,
/// `tests::a_link_given_as_the_root_is_not_followed`).
pub fn walk<'a>(root: &Path, ex: &'a Excludes) -> impl Iterator<Item = walkdir::DirEntry> + 'a {
    WalkDir::new(root)
        .follow_links(false)
        .follow_root_links(false)
        .into_iter()
        .filter_entry(move |e| {
            !ex.contains(e.path())
                && (e.depth() == 0
                    || !(e.file_type().is_dir() && skipped_dir(&e.file_name().to_string_lossy())))
        })
        .filter_map(|e| e.map_err(|e| eprintln!("skip: {e}")).ok())
}

/// The bounds of every path under `dir`, `from` included and `to` not: `0` is the
/// character after `/`. A range rather than `LIKE`, which ignores case and can't use
/// the index on `path` (pinned by
/// `tests::removing_a_directory_leaves_one_that_differs_only_in_case`,
/// `tests::removing_a_directory_leaves_its_siblings`).
struct Under {
    from: String,
    to: String,
}

impl Under {
    fn new(dir: &Path) -> Self {
        let dir = dir.to_string_lossy();
        Under {
            from: format!("{dir}/"),
            to: format!("{dir}0"),
        }
    }
}

pub fn remove(conn: &Connection, path: &Path) -> Result<usize> {
    let under = Under::new(path);
    let n = conn.execute(
        "DELETE FROM files WHERE path = ?1 OR (path >= ?2 AND path < ?3)",
        params![path.to_string_lossy(), under.from, under.to],
    )?;
    names::remove(conn, path)?;
    Ok(n)
}

pub enum Outcome {
    Embedded(usize),
    Unchanged,
    Duplicate,
    /// An image that doesn't decode: kept with no chunks so it isn't retried.
    Unreadable {
        no_decoder: bool,
    },
    Skipped,
}

/// A long file gets its first PARTS_AT_ONCE parts now, the rest from
/// `index_rest`. `between` runs after each chunk so a waiting query isn't held;
/// an error from it stops the file unwritten.
pub fn index_file<E: Embed>(
    conn: &mut Connection,
    emb: &mut E,
    path: &Path,
    types: &FileTypes,
    between: &mut dyn FnMut(&Connection, &mut E) -> Result<()>,
) -> Result<Outcome> {
    let (seen, known) = match look(conn, path, types)? {
        Look::Settled(outcome) => return Ok(outcome),
        Look::Open(seen, known) => (seen, known),
    };
    let kind = seen.kind;
    let key = seen.key;
    let probed = if kind == Kind::Media {
        match probe_media(conn, path, &seen, known.as_ref(), types.max_media_seconds)? {
            ControlFlow::Break(outcome) => return Ok(outcome),
            ControlFlow::Continue(probed) => probed,
        }
    } else {
        None
    };
    let Some(content) = read_and_hash(conn, emb, path, kind, between)? else {
        remove(conn, path)?;
        return Ok(Outcome::Skipped);
    };
    let holder = holder_of(conn, &content.hash, key)?;
    if let Some(known) = known
        && let Some(outcome) = settle_known(conn, &seen, &known, &content.hash, holder.is_some())?
    {
        return Ok(outcome);
    }
    if holder.is_some() {
        seen.record(conn, &content.hash)?;
        if let Some(p) = &probed {
            media::note(conn, key, p)?;
        }
        if kind == Kind::Image {
            photos::note(conn, key, &content.bytes)?;
        }
        return Ok(Outcome::Duplicate);
    }
    if kind == Kind::Media {
        return media::start(conn, (key, seen.mtime, seen.size, &content.hash), probed);
    }
    // Before anything is written: a document's old row goes before it is parsed.
    let old = OldVectors::of(conn, key)?;
    let built = match kind {
        Kind::Media => unreachable!("started above"),
        Kind::Text | Kind::Code => text_chunks(conn, emb, &seen, &content, &old, between)?,
        Kind::Document | Kind::Session => {
            document_chunks(conn, emb, &seen, &content, &old, between)?
        }
        Kind::Image => image_chunks(conn, emb, &seen, &content, &old, between)?,
    };
    let outcome = match built {
        ControlFlow::Break(outcome) => outcome,
        ControlFlow::Continue(chunked) => write_file(conn, &seen, &content.hash, &chunked)?,
    };
    if kind == Kind::Image {
        photos::note(conn, key, &content.bytes)?;
    }
    Ok(outcome)
}

fn write_file(
    conn: &mut Connection,
    seen: &Seen,
    hash: &[u8],
    chunked: &Chunked,
) -> Result<Outcome> {
    let Chunked {
        first,
        vectors,
        kinds,
        ..
    } = chunked;
    let tx = conn.transaction()?;
    let existing: Option<(i64, Option<Vec<u8>>)> = tx
        .query_row(
            "SELECT id, sha256 FROM files WHERE path = ?1",
            [seen.key],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let file_id = match existing {
        Some((id, Some(ref old_hash))) if old_hash.as_slice() == hash => {
            // Refresh in place so `hand_over` never shifts stale chunks onto a copy.
            tx.execute("DELETE FROM chunks WHERE file_id = ?1", [id])?;
            tx.execute("DELETE FROM partial WHERE file_id = ?1", [id])?;
            tx.execute(
                "UPDATE files SET mtime = ?1, size = ?2, reindex = 0 WHERE id = ?3",
                params![seen.mtime, seen.size, id],
            )?;
            id
        }
        _ => {
            tx.execute("DELETE FROM files WHERE path = ?1", [seen.key])?;
            tx.execute(
                "INSERT INTO files (path, mtime, size, sha256) VALUES (?1, ?2, ?3, ?4)",
                params![seen.key, seen.mtime, seen.size, hash],
            )?;
            tx.last_insert_rowid()
        }
    };
    insert_chunks(&tx, file_id, &first.chunks, vectors, kinds)?;
    leave_rest_for_later(&tx, file_id, first.parts)?;
    if chunked.scan_pages > 0 {
        tx.execute(
            "INSERT INTO partial (file_id, done, total, scan) VALUES (?1, 0, ?2, 1)",
            params![file_id, chunked.scan_pages as i64],
        )?;
    }
    tx.commit()?;
    Ok(Outcome::Embedded(first.chunks.len()))
}

fn leave_rest_for_later(tx: &Connection, file_id: i64, parts: usize) -> Result<()> {
    let total = parts.min(MAX_PARTS);
    if total > PARTS_AT_ONCE {
        tx.execute(
            "INSERT INTO partial (file_id, done, total) VALUES (?1, ?2, ?3)",
            params![file_id, PARTS_AT_ONCE as i64, total as i64],
        )?;
    }
    Ok(())
}

enum Look<'a> {
    /// Settled from its metadata and row alone.
    Settled(Outcome),
    /// To be read.
    Open(Seen<'a>, Option<Known>),
}

/// What `index_file` makes of `path` before reading it.
fn look<'a>(conn: &Connection, path: &'a Path, types: &FileTypes) -> Result<Look<'a>> {
    let kind = types.kind(path);
    let (meta, kind) = match (fs::symlink_metadata(path), kind) {
        (Ok(m), Some(kind)) if m.is_file() && m.len() <= kind.max_bytes(path) => (m, kind),
        _ => {
            remove(conn, path)?;
            return Ok(Look::Settled(Outcome::Skipped));
        }
    };
    let Some(key) = path.to_str() else {
        return Ok(Look::Settled(Outcome::Skipped));
    };
    let seen = Seen {
        path,
        key,
        kind,
        mtime: meta.modified()?.duration_since(UNIX_EPOCH)?.as_secs() as i64,
        size: meta.len() as i64,
    };
    let known = known_row(conn, key)?;
    let unchanged = known.as_ref().is_some_and(|k| k.is_stamped(&seen));
    if unchanged
        && known
            .as_ref()
            .is_some_and(|k| !k.reindex && k.sha256.is_some())
    {
        return Ok(Look::Settled(Outcome::Unchanged));
    }
    Ok(Look::Open(seen, known))
}

/// `index_file`'s outcome when it needs no model: `path` is of a type not
/// indexed, too big, gone or unchanged.
pub fn settled_unread(
    conn: &Connection,
    path: &Path,
    types: &FileTypes,
) -> Result<Option<Outcome>> {
    Ok(match look(conn, path, types)? {
        Look::Settled(outcome) => Some(outcome),
        Look::Open(..) => None,
    })
}

struct Seen<'a> {
    path: &'a Path,
    key: &'a str,
    kind: Kind,
    mtime: i64,
    size: i64,
}

impl Seen<'_> {
    fn record(&self, conn: &Connection, hash: &[u8]) -> Result<()> {
        let tx = conn.unchecked_transaction()?;
        tx.execute("DELETE FROM files WHERE path = ?1", [self.key])?;
        tx.execute(
            "INSERT INTO files (path, mtime, size, sha256) VALUES (?1, ?2, ?3, ?4)",
            params![self.key, self.mtime, self.size, hash],
        )?;
        Ok(tx.commit()?)
    }
}

struct Known {
    id: i64,
    mtime: i64,
    size: i64,
    sha256: Option<Vec<u8>>,
    reindex: bool,
}

impl Known {
    fn is_stamped(&self, seen: &Seen) -> bool {
        (self.mtime, self.size) == (seen.mtime, seen.size)
    }
}

fn known_row(conn: &Connection, key: &str) -> Result<Option<Known>> {
    Ok(conn
        .query_row(
            "SELECT id, mtime, size, sha256, reindex FROM files WHERE path = ?1",
            [key],
            |r| {
                Ok(Known {
                    id: r.get(0)?,
                    mtime: r.get(1)?,
                    size: r.get(2)?,
                    sha256: r.get(3)?,
                    reindex: r.get::<_, i64>(4)? != 0,
                })
            },
        )
        .optional()?)
}

/// What is left to do for a file with a row, once its content is hashed:
/// None when the content is new and has to be indexed.
fn settle_known(
    conn: &Connection,
    seen: &Seen,
    known: &Known,
    hash: &[u8],
    has_holder: bool,
) -> Result<Option<Outcome>> {
    if known.reindex {
        return Ok(None);
    }
    if known.sha256.as_deref() == Some(hash) {
        conn.execute(
            "UPDATE files SET mtime = ?1, size = ?2 WHERE id = ?3",
            params![seen.mtime, seen.size, known.id],
        )?;
        return Ok(Some(Outcome::Unchanged));
    }
    if !known.is_stamped(seen) {
        return Ok(None);
    }
    backfill_hash(conn, known, hash, has_holder).map(Some)
}

/// Hashes a row indexed before hashes; gives its chunks up to an older copy (pinned by
/// `index::pipeline_tests::a_file_indexed_before_hashes_gets_its_hash_and_is_not_embedded_again`,
/// `index::pipeline_tests::a_file_indexed_before_hashes_gives_up_its_chunks_to_an_older_copy`).
fn backfill_hash(
    conn: &Connection,
    known: &Known,
    hash: &[u8],
    has_holder: bool,
) -> Result<Outcome> {
    conn.execute(
        "UPDATE files SET sha256 = ?1 WHERE id = ?2",
        params![hash, known.id],
    )?;
    if has_holder && conn.execute("DELETE FROM chunks WHERE file_id = ?1", [known.id])? > 0 {
        return Ok(Outcome::Duplicate);
    }
    Ok(Outcome::Unchanged)
}

/// Media is probed before hashing so a film over the limit is never read
/// whole: it keeps a hashless row while the file and limit stand.
fn probe_media(
    conn: &mut Connection,
    path: &Path,
    seen: &Seen,
    known: Option<&Known>,
    max_seconds: Option<f64>,
) -> Result<ControlFlow<Outcome, Option<crate::extract::media::Probe>>> {
    if let Some(known) = known
        && known.is_stamped(seen)
        && media::left_out(conn, known.id, max_seconds)?
    {
        return Ok(ControlFlow::Break(Outcome::Unchanged));
    }
    Ok(match media::probe(path, max_seconds) {
        media::Probed::TooLong(seconds) => {
            media::leave_out(conn, (seen.key, seen.mtime, seen.size), seconds)?;
            ControlFlow::Break(Outcome::Unreadable { no_decoder: false })
        }
        media::Probed::Ok(p) => ControlFlow::Continue(Some(p)),
        media::Probed::Unreadable => ControlFlow::Continue(None),
    })
}

struct Content {
    bytes: Vec<u8>,
    hash: Vec<u8>,
}

/// None if the file can't be read now. Media is hashed as it streams, its
/// bytes left empty; an Err is `between` stopping that.
fn read_and_hash<E: Embed>(
    conn: &Connection,
    emb: &mut E,
    path: &Path,
    kind: Kind,
    between: &mut dyn FnMut(&Connection, &mut E) -> Result<()>,
) -> Result<Option<Content>> {
    let read = match kind {
        Kind::Text | Kind::Code => fs::read_to_string(path).map(String::into_bytes),
        Kind::Image | Kind::Document | Kind::Session => fs::read(path),
        Kind::Media => Ok(Vec::new()),
    };
    let Ok(bytes) = read else {
        return Ok(None);
    };
    let hash = match kind {
        Kind::Media => match media::hash(path, &mut || between(conn, emb))? {
            Some(h) => h,
            None => return Ok(None),
        },
        _ => Sha256::digest(&bytes).to_vec(),
    };
    Ok(Some(Content { bytes, hash }))
}

struct Chunked {
    first: Extract,
    vectors: Vec<Vec<f32>>,
    kinds: Vec<Kind>,
    /// A scanned PDF's pages left for `index_rest` to OCR, newest file first.
    scan_pages: usize,
}

impl Chunked {
    #[cfg(test)]
    pub(super) fn for_test(chunks: Vec<(usize, String)>) -> Self {
        let vectors = chunks.iter().map(|_| vec![0.0; DIM]).collect();
        Self::all_of(
            Kind::Image,
            Extract {
                parts: 1,
                chunks,
                scanned: Vec::new(),
            },
            vectors,
        )
    }

    fn all_of(kind: Kind, first: Extract, vectors: Vec<Vec<f32>>) -> Self {
        let kinds = vec![kind; first.chunks.len()];
        Self {
            first,
            vectors,
            kinds,
            scan_pages: 0,
        }
    }
}

type Built = ControlFlow<Outcome, Chunked>;

/// Generated or minified code keeps a row with no chunks, so it isn't read
/// again until it changes (pinned by
/// `index::pipeline_tests::generated_code_is_kept_as_a_row_with_no_chunks_and_not_read_again`).
fn text_chunks<E: Embed>(
    conn: &mut Connection,
    emb: &mut E,
    seen: &Seen,
    content: &Content,
    old: &OldVectors,
    between: &mut dyn FnMut(&Connection, &mut E) -> Result<()>,
) -> Result<Built> {
    let text = std::str::from_utf8(&content.bytes).expect("read as a string");
    if let Some(why) = (seen.kind == Kind::Code)
        .then(|| crate::index::code::unwanted(text))
        .flatten()
    {
        eprintln!("skip {}: {why}", seen.path.display());
        seen.record(conn, &content.hash)?;
        return Ok(ControlFlow::Break(Outcome::Unreadable {
            no_decoder: false,
        }));
    }
    let first = text_parts(seen.path, text, 0, PARTS_AT_ONCE);
    let vectors = embed_chunks(conn, emb, &title_of(seen.path), &first.chunks, old, between)?;
    Ok(ControlFlow::Continue(Chunked::all_of(
        seen.kind, first, vectors,
    )))
}

/// A scanned PDF (no text at all) keeps a row with no chunks and its pages wait for `index_rest`,
/// so it doesn't hold up the files behind it (#275). A document that can't be read, or a session
/// in an unread format, keeps a row with no chunks so it isn't parsed again (pinned by
/// `tests::a_document_that_does_not_parse_has_no_chunks`,
/// `index::pipeline_tests::a_session_that_does_not_parse_keeps_a_row_and_is_not_parsed_again`,
/// `index::pipeline_tests::a_session_of_an_unknown_format_is_kept_unread_and_counted`).
fn document_chunks<E: Embed>(
    conn: &mut Connection,
    emb: &mut E,
    seen: &Seen,
    content: &Content,
    old: &OldVectors,
    between: &mut dyn FnMut(&Connection, &mut E) -> Result<()>,
) -> Result<Built> {
    // Recorded before parsing, so a file that crashes the parser isn't
    // parsed again at every restart; dropped once it parses, so a stop while
    // embedding leaves it to be indexed next time. Lasting, for one that
    // takes the whole machine down.
    schema::lasting(conn, || seen.record(conn, &content.hash))?;
    let mut first =
        document_parts(seen.path, &content.bytes, 0, parser(seen.kind)).unwrap_or_else(|e| {
            eprintln!("skip {}: {e:#}", seen.path.display());
            Extract::default()
        });
    let scan = first.chunks.is_empty() && is_scannable(seen.path) && emb.can_read_text();
    if !first.chunks.is_empty() || scan {
        conn.execute("DELETE FROM files WHERE path = ?1", [seen.key])?;
    }
    if scan {
        return Ok(ControlFlow::Continue(Chunked {
            first: Extract {
                parts: 1,
                ..Extract::default()
            },
            vectors: Vec::new(),
            kinds: Vec::new(),
            scan_pages: scan_pages(seen.path, content),
        }));
    }
    add_scanned(
        conn,
        emb,
        seen.path,
        (&content.bytes, &content.hash),
        &mut first,
        between,
    )?;
    let vectors = embed_chunks(conn, emb, &title_of(seen.path), &first.chunks, old, between)?;
    Ok(ControlFlow::Continue(Chunked::all_of(
        seen.kind, first, vectors,
    )))
}

/// A chunk from the pixels, then OCR'd text as document chunks. One that doesn't decode keeps a row
/// with no chunks (pinned by
/// `index::pipeline_tests::an_image_is_one_chunk_of_its_own_with_no_text`,
/// `index::pipeline_tests::an_image_that_does_not_decode_is_kept_as_a_row_with_no_chunks`).
fn image_chunks<E: Embed>(
    conn: &mut Connection,
    emb: &mut E,
    seen: &Seen,
    content: &Content,
    old: &OldVectors,
    between: &mut dyn FnMut(&Connection, &mut E) -> Result<()>,
) -> Result<Built> {
    // From the bytes hashed, so the file can't change in between.
    let decoded = crate::ml::vision::load(&content.bytes)
        .and_then(|img| Ok((crate::ml::vision::prepare(&img)?, img)));
    let (pixels, img) = match decoded {
        Ok(d) => d,
        Err(e) => {
            eprintln!("skip {}: {e:#}", seen.path.display());
            let updated = conn.execute(
                "UPDATE files SET mtime = ?1, size = ?2, reindex = 0
                 WHERE path = ?3 AND sha256 = ?4 AND reindex != 0",
                params![seen.mtime, seen.size, seen.key, content.hash.as_slice()],
            )?;
            if updated == 0 {
                seen.record(conn, &content.hash)?;
            }
            let no_decoder = e.downcast_ref::<crate::ml::vision::NoDecoder>().is_some();
            if no_decoder {
                purge::skipped_without_decoder(conn)?;
            }
            return Ok(ControlFlow::Break(Outcome::Unreadable { no_decoder }));
        }
    };
    let picture = emb.image(&pixels)?;
    drop(pixels);
    between(conn, emb)?;
    let lines = ocr_cache::read(conn, emb, &content.hash, 0, || Ok(&img))?;
    let lines = if crate::ml::ocr::text_size(&lines) >= crate::ml::ocr::MIN_IMAGE_TEXT {
        lines
    } else {
        Vec::new()
    };
    let text = chunk(&lines.join("\n"));
    drop(img);
    between(conn, emb)?;
    let mut chunks = vec![(0, String::new())];
    let mut vectors = vec![picture];
    vectors.extend(embed_chunks(
        conn,
        emb,
        &title_of(seen.path),
        &text,
        old,
        between,
    )?);
    let mut kinds = vec![Kind::Image];
    kinds.extend(std::iter::repeat_n(Kind::Document, text.len()));
    chunks.extend(text);
    Ok(ControlFlow::Continue(Chunked {
        first: Extract {
            parts: 1,
            chunks,
            scanned: Vec::new(),
        },
        vectors,
        kinds,
        scan_pages: 0,
    }))
}

fn insert_chunks(
    tx: &Connection,
    file_id: i64,
    chunks: &[(usize, String)],
    vectors: &[Vec<f32>],
    kinds: &[Kind],
) -> Result<()> {
    for (((line, text), v), kind) in chunks.iter().zip(vectors).zip(kinds) {
        let embedding = to_blob(v);
        tx.execute(
            "INSERT INTO chunks (file_id, start_line, text, embedding, kind) VALUES (?1, ?2, ?3, ?4, ?5)",
            params![file_id, *line as i64, text, embedding, *kind as i64],
        )?;
        vectors::insert(tx, tx.last_insert_rowid(), *kind, &embedding)?;
    }
    Ok(())
}

/// A file's text as it was last embedded, so an edit embeds only the chunks it
/// changed (pinned by `index::pipeline_tests::an_edit_embeds_only_the_chunks_it_changed`,
/// `index::pipeline_tests::an_edited_document_embeds_only_the_chunks_it_changed`).
/// The rest of a long document, which `index_rest` reads later, is embedded
/// afresh. Every vector in the index is this build's model's
/// (`purge_other_models`), and a path keeps its title.
#[derive(Default)]
struct OldVectors(HashMap<String, Vec<f32>>);

impl OldVectors {
    /// Bounds what is held for a long document to about 2 MB; a first run is
    /// about 90 chunks.
    const MAX_CHUNKS: usize = 500;

    /// Pictures and sound are left out: their vectors aren't of their text.
    fn of(conn: &Connection, key: &str) -> Result<Self> {
        let mut rows = conn.prepare_cached(
            "SELECT c.text, c.embedding FROM chunks c JOIN files f ON f.id = c.file_id
             WHERE f.path = ?1 AND c.kind NOT IN (?2, ?3) ORDER BY c.id LIMIT ?4",
        )?;
        let rows = rows.query_map(
            params![
                key,
                Kind::Image as i64,
                Kind::Media as i64,
                Self::MAX_CHUNKS as i64
            ],
            |r| Ok((r.get(0)?, r.get::<_, Vec<u8>>(1)?)),
        )?;
        let mut old = HashMap::new();
        for row in rows {
            let (text, embedding) = row?;
            if let Some(v) = from_blob(&embedding) {
                old.insert(text, v);
            }
        }
        Ok(Self(old))
    }
}

fn embed_chunks<E: Embed>(
    conn: &Connection,
    emb: &mut E,
    title: &str,
    chunks: &[(usize, String)],
    old: &OldVectors,
    between: &mut dyn FnMut(&Connection, &mut E) -> Result<()>,
) -> Result<Vec<Vec<f32>>> {
    let mut vectors = Vec::with_capacity(chunks.len());
    for (_, c) in chunks {
        match old.0.get(c) {
            Some(v) => vectors.push(v.clone()),
            None => vectors.extend(emb.documents(&[document_text(title, c)])?),
        }
        between(conn, emb)?;
    }
    Ok(vectors)
}

fn is_scannable(path: &Path) -> bool {
    path.extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("pdf"))
        && crate::ml::ocr::poppler()
}

/// How many of a scanned PDF's pages to OCR: up to `ocr::MAX_SCAN_PAGES`, 0 if pdfinfo can't
/// count them.
fn scan_pages(path: &Path, content: &Content) -> usize {
    let pages = match crate::ml::ocr::pdf_pages(
        &content.bytes,
        std::time::Instant::now() + crate::ml::ocr::SCAN_WALL,
    ) {
        Ok(n) => n,
        Err(e) => {
            eprintln!("skip {}: {e:#}", path.display());
            return 0;
        }
    };
    if pages > crate::ml::ocr::MAX_SCAN_PAGES {
        eprintln!(
            "{}: reading the first {} of {pages} scanned pages",
            path.display(),
            crate::ml::ocr::MAX_SCAN_PAGES
        );
    }
    pages.min(crate::ml::ocr::MAX_SCAN_PAGES)
}

/// `pages` of a PDF (from 1) OCR'd into chunks numbered by page, those past
/// `ocr::MAX_SCAN_PAGES` left out. `ocr::SCAN_WALL` bounds poppler's rendering
/// only. The first page that won't render ends the run, and says so: a file
/// that stalls one likely stalls all.
fn read_pages<E: Embed>(
    conn: &Connection,
    emb: &mut E,
    path: &Path,
    (bytes, hash): (&[u8], &[u8]),
    pages: &[usize],
    between: &mut dyn FnMut(&Connection, &mut E) -> Result<()>,
) -> Result<(Vec<(usize, String)>, bool)> {
    let mut render_deadline = std::time::Instant::now() + crate::ml::ocr::SCAN_WALL;
    let mut out = Vec::new();
    for &page in pages
        .iter()
        .filter(|&&p| p <= crate::ml::ocr::MAX_SCAN_PAGES)
    {
        let started = std::time::Instant::now();
        let (mut rendered, mut render_failed) = (None, false);
        let lines = ocr_cache::read(conn, emb, hash, page, || {
            let img = crate::ml::ocr::render_page(bytes, page, render_deadline);
            match &img {
                Ok(_) => rendered = Some(started.elapsed()),
                Err(_) => render_failed = true,
            }
            img
        });
        let lines = match lines {
            Ok(lines) => lines,
            Err(e) if render_failed => {
                eprintln!("{} page {page}: {e:#}; stopping there", path.display());
                return Ok((out, true));
            }
            Err(e) => return Err(e),
        };
        between(conn, emb)?;
        if let Some(r) = rendered {
            render_deadline += started.elapsed() - r;
        }
        let text = chunk(&lines.join("\n"));
        out.extend(text.into_iter().map(|(_, c)| (page, c)));
    }
    Ok((out, false))
}

/// A run's `scanned` pages OCR'd into its chunks, in page order. Nothing to do
/// for a run with none, a file that isn't a PDF, or without the OCR model (pinned by
/// `tests::scanned_pages_in_a_typed_pdf_are_ocrd_in_page_order`,
/// `tests::scanned_pages_wait_for_the_ocr_model`).
fn add_scanned<E: Embed>(
    conn: &Connection,
    emb: &mut E,
    path: &Path,
    file: (&[u8], &[u8]),
    run: &mut Extract,
    between: &mut dyn FnMut(&Connection, &mut E) -> Result<()>,
) -> Result<()> {
    if run.scanned.is_empty() || !is_scannable(path) || !emb.can_read_text() {
        return Ok(());
    }
    let (read, _) = read_pages(conn, emb, path, file, &run.scanned, between)?;
    run.chunks.extend(read);
    run.chunks.sort_by_key(|(page, _)| *page);
    Ok(())
}

fn title_of(path: &Path) -> String {
    path.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
}

fn text_parts(path: &Path, text: &str, from: usize, count: usize) -> Extract {
    let chunks = if crate::extract::is_html(path) {
        chunk(&crate::extract::html(text))
    } else if crate::index::code::is_code(path) {
        crate::index::code::chunk(text)
    } else {
        chunk(text)
    };
    crate::extract::select(chunks, false, from, count)
}

/// A session is plain text in a zip with 1 MiB parts, so it is read here;
/// documents are parsed in a child with limits.
fn parser(kind: Kind) -> Parser {
    match kind {
        Kind::Session => crate::extract::parts,
        _ => crate::extract::parts_in_child,
    }
}

/// Parts `from..from + PARTS_AT_ONCE` of `path` through `parse`. Err if it
/// doesn't parse, the child was stopped, or the run's text is over
/// MAX_FILE_BYTES (pinned by
/// `tests::a_run_of_parts_over_max_file_bytes_of_text_is_refused`).
fn document_parts(path: &Path, bytes: &[u8], from: usize, parse: Parser) -> Result<Extract> {
    let run = parse(path, bytes, from, PARTS_AT_ONCE)?;
    let size: usize = run.chunks.iter().map(|(_, c)| c.len()).sum();
    if size as u64 > MAX_FILE_BYTES {
        bail!("{size} bytes of text in {PARTS_AT_ONCE} parts");
    }
    Ok(run)
}

#[derive(Debug, PartialEq)]
enum Next {
    Parts {
        id: i64,
        path: String,
        from: usize,
        total: usize,
        scan: bool,
    },
    Again(String),
}

/// What `index_rest` takes next: the rest of long documents, then scanned PDFs' pages, newest
/// file first, then media (only if `media`); a file the model failed on after those it hasn't.
fn next_rest(conn: &Connection, media: bool) -> Result<Option<Next>> {
    let row = conn
        .query_row(
            "SELECT f.id, f.path, f.mtime, f.size, p.done, p.total, p.scan
             FROM partial p JOIN files f ON f.id = p.file_id
             WHERE p.media = 0 OR ?1
             ORDER BY p.media, p.scan, p.tries,
                      CASE WHEN p.scan THEN -f.mtime ELSE 0 END, p.file_id LIMIT 1",
            [media],
            |r| {
                Ok(Waiting {
                    id: r.get(0)?,
                    path: r.get(1)?,
                    stamp: (r.get(2)?, r.get(3)?),
                    done: r.get(4)?,
                    total: r.get(5)?,
                    scan: r.get(6)?,
                })
            },
        )
        .optional()?;
    let Some(row) = row else {
        return Ok(None);
    };
    let now = fs::symlink_metadata(&row.path)
        .ok()
        .filter(|m| m.is_file())
        .as_ref()
        .and_then(stamp_of);
    if now != Some(row.stamp) {
        return Ok(Some(Next::Again(row.path)));
    }
    Ok(Some(Next::Parts {
        id: row.id,
        path: row.path,
        from: row.done as usize,
        total: row.total as usize,
        scan: row.scan,
    }))
}

struct Waiting {
    id: i64,
    path: String,
    stamp: (i64, i64),
    done: i64,
    total: i64,
    scan: bool,
}

fn store_rest(
    conn: &mut Connection,
    id: i64,
    kind: Kind,
    done: usize,
    total: usize,
    chunks: &[(usize, String)],
    vectors: &[Vec<f32>],
) -> Result<()> {
    let tx = conn.transaction()?;
    insert_chunks(&tx, id, chunks, vectors, &vec![kind; chunks.len()])?;
    if done >= total {
        tx.execute("DELETE FROM partial WHERE file_id = ?1", [id])?;
    } else {
        tx.execute(
            "UPDATE partial SET done = ?1, tries = 0 WHERE file_id = ?2",
            params![done as i64, id],
        )?;
    }
    Ok(tx.commit()?)
}

#[derive(Debug)]
pub enum Rest {
    /// Stopped short when a run would not parse: `done` stays.
    Parts {
        path: String,
        done: usize,
        total: usize,
        chunks: usize,
    },
    Again(String),
}

/// The next run of parts of the document indexed in part longest ago, or
/// None. Parser limits and `between` apply as in `index_file`; `ahead` keeps
/// a document's text from one call to the next. Media waits
/// while its models aren't fetched: every slice would be decoded only to fail.
pub fn index_rest<E: Embed>(
    conn: &mut Connection,
    emb: &mut E,
    types: &FileTypes,
    ahead: &mut ReadAhead,
    between: &mut dyn FnMut(&Connection, &mut E) -> Result<()>,
) -> Result<Option<Rest>> {
    let Some(next) = next_rest(conn, emb.can_embed_media())? else {
        return Ok(None);
    };
    let (id, key, from, total) = match next {
        Next::Again(path) => return index_again(conn, emb, path, types, between).map(Some),
        Next::Parts {
            id,
            path,
            from,
            total,
            scan: true,
        } => return scan_page(conn, emb, types, (id, path), (from, total), between).map(Some),
        Next::Parts {
            id,
            path,
            from,
            total,
            scan: false,
        } => (id, path, from, total),
    };
    let path = Path::new(&key);
    // Media isn't hashed again for each slice: next_rest's stamp check
    // stands for that.
    match types.kind(path) {
        Some(Kind::Media) => {
            return media::rest(conn, emb, id, key, from, total, between).map(Some);
        }
        None => return index_again(conn, emb, key, types, between).map(Some),
        _ => {}
    }
    let hash: Option<Vec<u8>> =
        conn.query_row("SELECT sha256 FROM files WHERE id = ?1", [id], |r| r.get(0))?;
    let (kind, bytes) = match (types.kind(path), fs::read(path)) {
        (Some(kind @ (Kind::Text | Kind::Document | Kind::Code | Kind::Session)), Ok(bytes))
            if hash.as_deref() == Some(&Sha256::digest(&bytes)[..]) =>
        {
            (kind, bytes)
        }
        _ => return index_again(conn, emb, key, types, between).map(Some),
    };
    let run = match kind {
        Kind::Document | Kind::Session => {
            let hash = hash.as_deref().unwrap_or_default();
            ahead.run(path, (&bytes, hash), from, parser(kind))
        }
        _ => match std::str::from_utf8(&bytes) {
            Ok(text) => Ok(text_parts(path, text, from, PARTS_AT_ONCE)),
            Err(_) => return index_again(conn, emb, key, types, between).map(Some),
        },
    };
    let mut done = (from + PARTS_AT_ONCE).min(total);
    let mut chunks = match run {
        Ok(mut run) => {
            let hash = hash.as_deref().unwrap_or_default();
            add_scanned(conn, emb, path, (&bytes, hash), &mut run, between)?;
            run.chunks
        }
        Err(e) => {
            eprintln!(
                "{}: stopped at part {from} of {total}: {e:#}",
                path.display()
            );
            conn.execute("DELETE FROM partial WHERE file_id = ?1", [id])?;
            return Ok(Some(Rest::Parts {
                path: key,
                done: from,
                total,
                chunks: 0,
            }));
        }
    };
    let have: i64 = conn.query_row(
        "SELECT coalesce(sum(length(CAST(text AS BLOB))), 0) FROM chunks WHERE file_id = ?1",
        [id],
        |r| r.get(0),
    )?;
    if text_budget(&mut chunks, have as u64) {
        eprintln!(
            "{}: over {MAX_TEXT_BYTES} bytes of text, the rest is left out",
            path.display()
        );
        done = total;
    }
    let vectors = embed_chunks(
        conn,
        emb,
        &title_of(path),
        &chunks,
        &OldVectors::default(),
        between,
    )?;
    store_rest(conn, id, kind, done, total, &chunks, &vectors)?;
    if done >= total {
        ahead.clear();
    }
    Ok(Some(Rest::Parts {
        path: key,
        done,
        total,
        chunks: chunks.len(),
    }))
}

/// The next page of a scanned PDF OCR'd and stored. The file is indexed again if it changed or
/// OCR went away; a page that won't render ends the scan where it is.
fn scan_page<E: Embed>(
    conn: &mut Connection,
    emb: &mut E,
    types: &FileTypes,
    (id, key): (i64, String),
    (from, total): (usize, usize),
    between: &mut dyn FnMut(&Connection, &mut E) -> Result<()>,
) -> Result<Rest> {
    let path = Path::new(&key);
    let hash: Option<Vec<u8>> =
        conn.query_row("SELECT sha256 FROM files WHERE id = ?1", [id], |r| r.get(0))?;
    let bytes = match (types.kind(path), fs::read(path)) {
        (Some(Kind::Document), Ok(bytes))
            if emb.can_read_text() && hash.as_deref() == Some(&Sha256::digest(&bytes)[..]) =>
        {
            bytes
        }
        _ => return index_again(conn, emb, key, types, between),
    };
    let page = from + 1;
    let hash = hash.as_deref().unwrap_or_default();
    let (mut chunks, stopped) = read_pages(conn, emb, path, (&bytes, hash), &[page], between)?;
    let mut done = if stopped { total } else { page };
    let have: i64 = conn.query_row(
        "SELECT coalesce(sum(length(CAST(text AS BLOB))), 0) FROM chunks WHERE file_id = ?1",
        [id],
        |r| r.get(0),
    )?;
    if text_budget(&mut chunks, have as u64) {
        done = total;
    }
    let vectors = embed_chunks(
        conn,
        emb,
        &title_of(path),
        &chunks,
        &OldVectors::default(),
        between,
    )?;
    store_rest(conn, id, Kind::Document, done, total, &chunks, &vectors)?;
    Ok(Rest::Parts {
        path: key,
        done,
        total,
        chunks: chunks.len(),
    })
}

fn index_again<E: Embed>(
    conn: &mut Connection,
    emb: &mut E,
    path: String,
    types: &FileTypes,
    between: &mut dyn FnMut(&Connection, &mut E) -> Result<()>,
) -> Result<Rest> {
    conn.execute("UPDATE files SET mtime = -1 WHERE path = ?1", [&path])?;
    index_file(conn, emb, Path::new(&path), types, between)?;
    Ok(Rest::Again(path))
}

fn text_budget(chunks: &mut Vec<(usize, String)>, have: u64) -> bool {
    let mut total = have;
    let fits = chunks
        .iter()
        .take_while(|(_, c)| {
            total += c.len() as u64;
            total <= MAX_TEXT_BYTES
        })
        .count();
    let cut = fits < chunks.len();
    chunks.truncate(fits);
    cut
}

/// Whether any document, or media if `media`, is indexed in part.
/// `index_rest` takes media last, whatever this says.
pub fn has_partial(conn: &Connection, media: bool) -> Result<bool> {
    Ok(conn
        .query_row(
            "SELECT 1 FROM partial WHERE media = 0 OR ?1 LIMIT 1",
            [media],
            |_| Ok(()),
        )
        .optional()?
        .is_some())
}

pub fn media_partial(conn: &Connection) -> Result<i64> {
    Ok(
        conn.query_row("SELECT count(*) FROM partial WHERE media = 1", [], |r| {
            r.get(0)
        })?,
    )
}

pub fn partial(conn: &Connection, limit: usize) -> Result<Vec<(String, i64, i64)>> {
    let mut stmt = conn.prepare(
        "SELECT f.path, p.done, p.total FROM partial p JOIN files f ON f.id = p.file_id
         ORDER BY p.media, p.scan, p.tries,
         CASE WHEN p.scan THEN -f.mtime ELSE 0 END, p.file_id LIMIT ?1",
    )?;
    let rows = stmt.query_map([limit as i64], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// Another file with this content that holds its chunks or waits in
/// `partial` to: a media file has none until `index_rest`, and a copy found
/// meanwhile is still a copy.
fn holder_of(conn: &Connection, hash: &[u8], except: &str) -> Result<Option<i64>> {
    Ok(conn
        .query_row(
            "SELECT f.id FROM files f WHERE f.sha256 = ?1 AND f.path != ?2
             AND (EXISTS (SELECT 1 FROM chunks c WHERE c.file_id = f.id)
                  OR EXISTS (SELECT 1 FROM partial p WHERE p.file_id = f.id)) LIMIT 1",
            params![hash, except],
            |r| r.get(0),
        )
        .optional()?)
}

pub(crate) fn stamp_of(meta: &fs::Metadata) -> Option<(i64, i64)> {
    let mtime = meta.modified().ok()?.duration_since(UNIX_EPOCH).ok()?;
    Some((mtime.as_secs() as i64, meta.len() as i64))
}

pub fn stamps_under(conn: &Connection, root: &Path) -> Result<HashMap<String, (i64, i64)>> {
    let under = Under::new(root);
    let mut stmt =
        conn.prepare("SELECT path, mtime, size FROM files WHERE path >= ?1 AND path < ?2")?;
    let rows = stmt.query_map([under.from, under.to], |r| {
        Ok((r.get::<_, String>(0)?, (r.get(1)?, r.get(2)?)))
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

fn stamps_for_stale(conn: &Connection, root: &Path) -> Result<HashMap<String, (i64, i64, bool)>> {
    let under = Under::new(root);
    let mut stmt = conn
        .prepare("SELECT path, mtime, size, reindex FROM files WHERE path >= ?1 AND path < ?2")?;
    let rows = stmt.query_map([under.from, under.to], |r| {
        Ok((
            r.get::<_, String>(0)?,
            (r.get(1)?, r.get(2)?, r.get::<_, i64>(3)? != 0),
        ))
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

pub fn indexable(entry: &walkdir::DirEntry, types: &FileTypes) -> Option<(Kind, fs::Metadata)> {
    let kind = types.kind(entry.path())?;
    let meta = entry.metadata().ok()?;
    (meta.len() <= kind.max_bytes(entry.path())).then_some((kind, meta))
}

/// Paths under `root` the index is behind on: new, changed, gone, excluded,
/// no longer wanted, or marked `reindex`. Brings the names of the rest up to
/// date. Needs no model (pinned by
/// `tests::stale_finds_new_changed_and_gone_files`).
#[cfg(test)]
pub fn stale(
    conn: &Connection,
    root: &Path,
    ex: &Excludes,
    types: &FileTypes,
) -> Result<Vec<PathBuf>> {
    Ok(stale_with_mtime(conn, root, ex, types)?
        .into_iter()
        .map(|(p, _)| p)
        .collect())
}

/// Like `stale`, paired with each file's mtime in Unix seconds (or `i64::MAX`
/// for deleted / no-longer-indexable paths so removals drain first without
/// loading a model) (pinned by
/// `index::purge::tests::ocr_only_image_tag_change_marks_holder_without_dropping_chunks`).
pub fn stale_with_mtime(
    conn: &Connection,
    root: &Path,
    ex: &Excludes,
    types: &FileTypes,
) -> Result<Vec<(PathBuf, i64)>> {
    let mut known = stamps_for_stale(conn, root)?;
    let mut names = names::Check::of(conn, root, types)?;
    let mut out = Vec::new();
    for entry in walk(root, ex).filter(|e| e.file_type().is_file()) {
        let path = entry.path();
        let Some(key) = path.to_str() else { continue };
        let was = known.remove(key);
        let Some((_, meta)) = indexable(&entry, types) else {
            if was.is_some() {
                out.push((path.to_path_buf(), i64::MAX));
            }
            if let Some(names) = &mut names {
                names.saw(&entry);
            }
            continue;
        };
        let stamp = stamp_of(&meta);
        if was != stamp.map(|(m, s)| (m, s, false)) {
            out.push((path.to_path_buf(), stamp.map_or(0, |(mtime, _)| mtime)));
        }
    }
    out.extend(known.into_keys().map(|p| (PathBuf::from(p), i64::MAX)));
    if let Some(names) = names {
        names.finish(conn)?;
    }
    Ok(out)
}

/// Hand freed space back once over a quarter of the file is free pages.
/// SQLite otherwise keeps a purged index's size: excluding 80% of a 113k-chunk
/// index left 470 MB until a VACUUM took it to 92 MB.
pub fn compact(conn: &Connection) -> Result<()> {
    let free: i64 = conn.query_row("PRAGMA freelist_count", [], |r| r.get(0))?;
    let pages: i64 = conn.query_row("PRAGMA page_count", [], |r| r.get(0))?;
    if free * 4 > pages {
        conn.execute_batch("VACUUM")?;
    }
    Ok(())
}

pub fn resolve_root(root: &Path, ex: &Excludes) -> Result<PathBuf> {
    let root = fs::canonicalize(root).with_context(|| root.display().to_string())?;
    if ex.contains(&root) {
        bail!(
            "{} is excluded; remove it from `exclude` in the config to index it",
            root.display()
        );
    }
    Ok(root)
}

/// Called after each file `index` looks at, with the connection and model
/// lent back, for progress and mid-index queries. An error stops indexing.
pub type AfterFile<'a, E = Embedder> = dyn FnMut(&Stats, &Connection, &mut E) -> Result<()> + 'a;

pub fn add_root(conn: &Connection, root: &Path) -> Result<()> {
    schema::lasting(conn, || {
        conn.execute(
            "INSERT OR IGNORE INTO roots (path) VALUES (?1)",
            [root.to_string_lossy()],
        )?;
        Ok(())
    })
}

pub fn index<E: Embed>(
    conn: &mut Connection,
    emb: &mut E,
    root: &Path,
    ex: &Excludes,
    types: &FileTypes,
    after: &mut AfterFile<E>,
) -> Result<Stats> {
    let root = resolve_root(root, ex)?;
    let purged = purge(conn, ex)?;
    add_root(conn, &root)?;
    let mut stats = Stats::default();
    let mut seen = HashSet::new();
    let mut names = names::Check::of(conn, &root, types)?;
    for entry in walk(&root, ex).filter(|e| e.file_type().is_file()) {
        if let Some(names) = &mut names
            && indexable(&entry, types).is_none()
        {
            names.saw(&entry);
        }
        if !wanted(entry.path(), types) {
            continue;
        }
        if let Some(p) = entry.path().to_str() {
            seen.insert(p.to_owned());
        }
        let outcome = index_file(conn, emb, entry.path(), types, &mut |c, e| {
            after(&stats, c, e)
        })?;
        if matches!(outcome, Outcome::Skipped)
            && let Some(p) = entry.path().to_str()
        {
            seen.remove(p);
        }
        stats.add(outcome);
        after(&stats, conn, emb)?;
    }
    if let Some(names) = names {
        names.finish(conn)?;
    }
    stats.removed = remove_unseen_under(conn, &root, &seen)? + purged;
    Ok(stats)
}

impl Stats {
    fn add(&mut self, outcome: Outcome) {
        if !matches!(outcome, Outcome::Skipped) {
            self.files_seen += 1;
        }
        match outcome {
            Outcome::Embedded(n) => {
                self.files_embedded += 1;
                self.chunks += n;
            }
            Outcome::Duplicate => self.duplicates += 1,
            Outcome::Unreadable { no_decoder } => self.no_decoder += usize::from(no_decoder),
            Outcome::Unchanged | Outcome::Skipped => {}
        }
    }
}

fn remove_unseen_under(conn: &Connection, root: &Path, seen: &HashSet<String>) -> Result<usize> {
    let under = Under::new(root);
    let gone: Vec<String> = conn
        .prepare("SELECT path FROM files WHERE path >= ?1 AND path < ?2")?
        .query_map([under.from, under.to], |r| r.get(0))?
        .filter_map(Result::ok)
        .filter(|p: &String| !seen.contains(p))
        .collect();
    for p in &gone {
        conn.execute("DELETE FROM files WHERE path = ?1", [p])?;
    }
    if !gone.is_empty() {
        compact(conn)?;
    }
    Ok(gone.len())
}

/// Drop `root` and what was indexed under it, except what another root walks (pinned by
/// `tests::forgetting_an_inner_root_keeps_what_the_outer_one_walks`,
/// `tests::forgetting_the_outer_root_keeps_the_roots_inside_it`,
/// `tests::forgetting_a_root_under_a_hidden_directory_drops_all_of_it`).
pub fn forget(conn: &Connection, root: &Path) -> Result<usize> {
    schema::lasting(conn, || forget_root(conn, root))
}

fn forget_root(conn: &Connection, root: &Path) -> Result<usize> {
    conn.execute(
        "DELETE FROM roots WHERE path = ?1",
        [root.to_string_lossy()],
    )?;
    let others: Vec<PathBuf> = roots(conn)?
        .into_iter()
        .filter(|r| r.starts_with(root) || root.starts_with(r))
        .collect();
    let n = if others.is_empty() {
        remove(conn, root)?
    } else {
        let covered = |p: &Path| {
            others
                .iter()
                .any(|r| p.starts_with(r) && !skipped_under(r, p))
        };
        let under = Under::new(root);
        let inside: Vec<String> = conn
            .prepare("SELECT path FROM files WHERE path >= ?1 AND path < ?2")?
            .query_map([under.from, under.to], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        let tx = conn.unchecked_transaction()?;
        let mut n = 0;
        for p in inside.iter().filter(|p| !covered(Path::new(p))) {
            n += tx.execute("DELETE FROM files WHERE path = ?1", [p])?;
        }
        tx.commit()?;
        names::retain_under(conn, root, covered)?;
        n
    };
    if n > 0 {
        compact(conn)?;
    }
    Ok(n)
}

#[cfg(test)]
mod pipeline_tests;
#[cfg(test)]
pub(crate) mod test_support;

#[cfg(test)]
mod tests {
    use super::test_support::Scratch;
    use super::vectors::{dot, quantize};
    use super::words::{Expression, WORDS_MAX_CHUNKS, expression, ranked};
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    /// The typed pages of a PDF from its text layer, its scanned ones from OCR,
    /// in page order; OCR'd once, then from the cache. Skips without poppler.
    #[test]
    fn scanned_pages_in_a_typed_pdf_are_ocrd_in_page_order() {
        if !crate::ml::ocr::poppler() {
            eprintln!("skipped: no pdftoppm");
            return;
        }
        let dir = Scratch::new("scanned-pages");
        let conn = dir.db();
        let mut emb = crate::ml::embed::FakeEmbed {
            reads: Some("appendix table of figures".to_owned()),
            ..Default::default()
        };
        let pdf = crate::extract::tests::scanned_appendix_pdf();
        let path = Path::new("/r/report.pdf");
        let read = |emb: &mut crate::ml::embed::FakeEmbed| {
            let mut run = crate::extract::parts(path, &pdf, 0, PARTS_AT_ONCE).unwrap();
            add_scanned(&conn, emb, path, (&pdf, b"hash"), &mut run, &mut |_, _| {
                Ok(())
            })
            .unwrap();
            run.chunks
        };
        let chunks = read(&mut emb);
        let pages: Vec<usize> = chunks.iter().map(|(n, _)| *n).collect();
        assert_eq!(pages, [1, 2, 4, 5]);
        assert_eq!(chunks[1].1.trim_end(), "appendix table of figures");
        assert_eq!(emb.ocr_reads, 2);
        assert_eq!(read(&mut emb), chunks);
        assert_eq!(emb.ocr_reads, 2, "read from the cache");
    }

    #[test]
    fn scanned_pages_wait_for_the_ocr_model() {
        let dir = Scratch::new("scanned-no-model");
        let conn = dir.db();
        let mut emb = crate::ml::embed::FakeEmbed::default();
        let pdf = crate::extract::tests::scanned_appendix_pdf();
        let path = Path::new("/r/report.pdf");
        let mut run = crate::extract::parts(path, &pdf, 0, PARTS_AT_ONCE).unwrap();
        add_scanned(
            &conn,
            &mut emb,
            path,
            (&pdf, b"hash"),
            &mut run,
            &mut |_, _| Ok(()),
        )
        .unwrap();
        assert_eq!(run.chunks.len(), 2);
        assert_eq!(emb.ocr_reads, 0);
    }

    #[test]
    fn chunks_are_line_aligned_and_bounded() {
        let text = "a\n".repeat(1000);
        let chunks = chunk(&text);
        assert!(chunks.len() > 1);
        assert!(chunks.iter().all(|(_, c)| c.len() <= CHUNK_CHARS + 1));
        assert_eq!(chunks[0].0, 1);
        assert_eq!(
            chunks.iter().map(|(_, c)| c.lines().count()).sum::<usize>(),
            1000
        );
    }

    #[test]
    fn long_lines_split_on_char_boundaries() {
        let text = "é".repeat(CHUNK_CHARS);
        let chunks = chunk(&text);
        assert!(chunks.len() >= 2);
        assert_eq!(
            chunks
                .iter()
                .map(|(_, c)| c.trim_end().chars().count())
                .sum::<usize>(),
            CHUNK_CHARS
        );
    }

    #[test]
    fn long_lines_split_between_words() {
        let text = "word ".repeat(CHUNK_CHARS);
        let chunks = chunk(&text);
        assert!(chunks.len() >= 5);
        for (_, c) in &chunks {
            assert!(c.len() <= CHUNK_CHARS + 1);
            assert!(c.trim_end().split(' ').all(|w| w == "word"), "{c:?}");
        }
    }

    #[test]
    fn text_dense_in_tokens_makes_shorter_chunks_that_lose_nothing() {
        let rows: Vec<String> = (0..200).map(|i| format!("| {i} | 4.5 | x-{i} |")).collect();
        let one_line = "1,2;".repeat(1000);
        for text in [rows.join("\n") + "\n", one_line] {
            let chunks = chunk(&text);
            assert!(chunks.iter().all(|(_, c)| tokens::fits(c.trim_end())));
            let all: String = chunks.into_iter().map(|(_, c)| c).collect();
            assert_eq!(all.trim_end(), text.trim_end());
        }
    }

    #[test]
    fn blank_text_has_no_chunks() {
        assert!(chunk("\n\n  \n").is_empty());
    }

    #[test]
    fn long_lines_never_leave_tiny_orphan_tail_chunk() {
        let mut line = "правила безопасности при работе на высоте ".repeat(25);
        line.push_str("законами.");
        let chunks = chunk(&line);
        assert!(chunks.len() >= 2, "expected multiple chunks");
        let last = chunks.last().unwrap().1.trim();
        assert!(
            last.chars().count() >= MIN_TAIL_CHARS,
            "trailing chunk too short ({} chars): {last:?}",
            last.chars().count()
        );
        assert!(chunks.iter().all(|(_, c)| Size::of(c.trim_end()).fits()));
    }

    #[test]
    fn short_line_after_split_long_line_keeps_newline_separator() {
        let mut out = vec![(1, "word1".to_string())];
        flush_chunk(&mut out, 2, "word2\n".to_string());
        assert_eq!(out, vec![(1, "word1\nword2\n".to_string())]);
        let mut overs = vec![(1, "a".repeat(CHUNK_CHARS - 20))];
        flush_chunk(
            &mut overs,
            2,
            "short-tail-that-exceeds-budget\n".to_string(),
        );
        assert_eq!(overs.len(), 2, "must not merge past CHUNK_CHARS");
    }

    #[test]
    fn index_is_private_to_the_user() {
        let dir = Scratch::new("private");
        let db = dir.join("sub/index.sqlite");
        open(&db).unwrap();
        assert_eq!(mode(db.parent().unwrap()), 0o700);
        assert_eq!(mode(&db), 0o600);
    }

    #[test]
    fn a_looser_index_is_tightened_on_open() {
        let dir = Scratch::new("loose");
        let db = dir.join("index.sqlite");
        open(&db).unwrap();
        fs::set_permissions(&db, fs::Permissions::from_mode(0o644)).unwrap();
        open(&db).unwrap();
        assert_eq!(mode(&db), 0o600);
    }

    fn mode(path: &Path) -> u32 {
        fs::metadata(path).unwrap().permissions().mode() & 0o777
    }

    #[test]
    fn skipped_under_judges_parent_directories_only() {
        let root = Path::new("/r");
        assert!(skipped_under(root, Path::new("/r/.git/HEAD")));
        assert!(skipped_under(root, Path::new("/r/a/target/x.rs")));
        assert!(!skipped_under(root, Path::new("/r/a/b.rs")));
        assert!(!skipped_under(root, Path::new("/r/target")));
        assert!(!skipped_under(
            Path::new("/home/u/.notes"),
            Path::new("/home/u/.notes/a.md")
        ));
    }

    pub(super) fn file_with(conn: &Connection, path: &str, chunks: &[(Kind, i64)]) {
        conn.execute(
            "INSERT INTO files (path, mtime, size, sha256) VALUES (?1, 0, 0, ?1)",
            [path],
        )
        .unwrap();
        let id = conn.last_insert_rowid();
        for (kind, line) in chunks {
            conn.execute(
                "INSERT INTO chunks (file_id, start_line, text, embedding, kind) VALUES (?1, ?2, '', x'00', ?3)",
                params![id, line, *kind as i64],
            )
            .unwrap();
        }
    }

    #[test]
    fn an_images_text_counts_under_images() {
        let dir = Scratch::new("ocrcount");
        let conn = dir.db();
        file_with(
            &conn,
            "/shot.png",
            &[(Kind::Image, 0), (Kind::Document, 1), (Kind::Document, 9)],
        );
        file_with(
            &conn,
            "/report.pdf",
            &[(Kind::Document, 1), (Kind::Document, 2)],
        );
        file_with(&conn, "/notes.md", &[(Kind::Text, 1)]);
        let counts: Vec<_> = Kind::ALL
            .into_iter()
            .zip(counts_by_kind(&conn).unwrap())
            .collect();
        assert_eq!(
            counts,
            [
                (Kind::Text, (1, 1)),
                (Kind::Document, (1, 2)),
                (Kind::Image, (1, 3)),
                (Kind::Code, (0, 0)),
                (Kind::Session, (0, 0)),
                (Kind::Media, (0, 0)),
            ]
        );
    }

    #[test]
    fn counting_kinds_reads_the_index_and_not_the_chunks() {
        let conn = Scratch::new("kind-plan").db();
        let plan: Vec<String> = conn
            .prepare(&format!("EXPLAIN QUERY PLAN {}", query::COUNT_KINDS))
            .unwrap()
            .query_map([Kind::Image as i64], |r| r.get(3))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        let reads: Vec<_> = plan
            .iter()
            .filter(|step| step.starts_with("SCAN") || step.starts_with("SEARCH"))
            .collect();
        assert!(!reads.is_empty(), "{plan:?}");
        for step in reads {
            assert!(step.contains("COVERING INDEX chunks_file_kind"), "{step}");
        }
    }

    #[test]
    fn an_older_builds_index_on_files_is_replaced_whenever_it_is_there() {
        let dir = Scratch::new("kind-upgrade");
        let indexes = |conn: &Connection| -> Vec<String> {
            conn.prepare(
                "SELECT name FROM sqlite_master WHERE type = 'index' AND name LIKE 'chunks_%'",
            )
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap()
        };
        assert_eq!(indexes(&dir.db()), ["chunks_file_kind"]);
        let older = "CREATE INDEX chunks_file ON chunks(file_id);";
        dir.db().execute_batch(older).unwrap();
        assert_eq!(indexes(&dir.db()), ["chunks_file_kind"], "used by both");
        dir.db()
            .execute_batch(&format!("DROP INDEX chunks_file_kind; {older}"))
            .unwrap();
        assert_eq!(indexes(&dir.db()), ["chunks_file_kind"], "upgraded");
    }

    #[test]
    fn recent_files_are_text_and_documents_newest_first() {
        let dir = Scratch::new("recent");
        let conn = dir.db();
        for (p, mtime) in [
            ("/old.md", 1),
            ("/report.pdf", 5),
            ("/photo.jpg", 9),
            ("/gone.txt", 8),
            ("/notes.md", 7),
            ("/deck.pptx", 3),
        ] {
            conn.execute(
                "INSERT INTO files (path, mtime, size) VALUES (?1, ?2, 0)",
                params![p, mtime],
            )
            .unwrap();
        }
        let exists = |p: &Path| p != Path::new("/gone.txt");
        let recent = recent_files(&conn, 3, exists).unwrap();
        assert_eq!(
            recent,
            [
                ("/notes.md".to_owned(), Kind::Text, 7),
                ("/report.pdf".to_owned(), Kind::Document, 5),
                ("/deck.pptx".to_owned(), Kind::Document, 3),
            ]
        );
        assert_eq!(recent_files(&conn, 10, exists).unwrap().len(), 4);
        assert!(recent_files(&conn, 0, exists).unwrap().is_empty());
    }

    fn left_after_removing_docs(others: &[&str]) -> Vec<String> {
        let dir = Scratch::new("remove-range");
        let conn = dir.db();
        add_file(&conn, "/h/docs/a.md", &[0]);
        for p in others {
            add_file(&conn, p, &[0]);
        }
        assert_eq!(remove(&conn, Path::new("/h/docs")).unwrap(), 1);
        let mut paths: Vec<String> = stamps_under(&conn, Path::new("/h"))
            .unwrap()
            .into_keys()
            .collect();
        paths.sort();
        paths
    }

    #[test]
    fn removing_a_directory_leaves_one_that_differs_only_in_case() {
        assert_eq!(
            left_after_removing_docs(&["/h/Docs/a.md"]),
            ["/h/Docs/a.md"]
        );
    }

    #[test]
    fn removing_a_directory_leaves_its_siblings() {
        let siblings = ["/h/docs-old/a.md", "/h/docs.md", "/h/docs0/a.md"];
        assert_eq!(left_after_removing_docs(&siblings), siblings);
    }

    #[test]
    fn remove_drops_a_file_or_a_whole_directory() {
        let dir = Scratch::new("rm");
        let conn = dir.db();
        for p in ["/a/x.md", "/a/b/y.md", "/a_b/z.md", "/c.md"] {
            conn.execute(
                "INSERT INTO files (path, mtime, size) VALUES (?1, 0, 0)",
                [p],
            )
            .unwrap();
        }
        assert_eq!(remove(&conn, Path::new("/a")).unwrap(), 2);
        assert_eq!(remove(&conn, Path::new("/c.md")).unwrap(), 1);
        let left: Vec<String> = conn
            .prepare("SELECT path FROM files")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        assert_eq!(left, ["/a_b/z.md"]);
        assert!(is_indexed(&conn, "/a_b/z.md").unwrap());
        assert!(!is_indexed(&conn, "/a_b").unwrap());
        assert!(!is_indexed(&conn, "/c.md").unwrap());
    }

    fn a_file_and_its_copy(conn: &Connection) -> (i64, i64, Vec<f32>) {
        let file = |path: &str, hash: &[u8]| {
            conn.execute(
                "INSERT INTO files (path, mtime, size, sha256) VALUES (?1, 0, 0, ?2)",
                params![path, hash],
            )
            .unwrap();
            conn.last_insert_rowid()
        };
        let a = file("/a/x.md", b"same");
        let mut v = vec![0f32; DIM];
        v[0] = 1.0;
        conn.execute(
            "INSERT INTO chunks (file_id, start_line, text, embedding) VALUES (?1, 1, 'hi', ?2)",
            params![a, to_blob(&v)],
        )
        .unwrap();
        let b = file("/b/x.md", b"same");
        file("/c/y.md", b"other");
        (a, b, v)
    }

    fn top_text_hits(conn: &Connection, v: &[f32]) -> Vec<Hit> {
        search(conn, &Vectors::load(conn).unwrap(), v, None, Kind::Text, 5).unwrap()
    }

    #[test]
    fn the_holder_of_a_copys_content_is_the_other_file() {
        let dir = Scratch::new("dup-holder");
        let conn = dir.db();
        let (a, _, _) = a_file_and_its_copy(&conn);
        assert_eq!(holder_of(&conn, b"same", "/b/x.md").unwrap(), Some(a));
        assert_eq!(holder_of(&conn, b"same", "/a/x.md").unwrap(), None);
    }

    #[test]
    fn copies_are_one_hit_naming_the_copy() {
        let dir = Scratch::new("dup-hit");
        let conn = dir.db();
        let (_, _, v) = a_file_and_its_copy(&conn);
        let hits = top_text_hits(&conn, &v);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].path, "/a/x.md");
        assert_eq!(hits[0].copies, ["/b/x.md"]);
    }

    #[test]
    fn when_the_holder_goes_its_copy_takes_the_same_chunks() {
        let dir = Scratch::new("dup-inherit");
        let conn = dir.db();
        let (_, b, v) = a_file_and_its_copy(&conn);
        remove(&conn, Path::new("/a")).unwrap();
        let owner: i64 = conn
            .query_row("SELECT file_id FROM chunks", [], |r| r.get(0))
            .unwrap();
        assert_eq!(owner, b);
        let hits = top_text_hits(&conn, &v);
        assert_eq!(
            (hits[0].path.as_str(), hits[0].copies.len()),
            ("/b/x.md", 0)
        );
    }

    #[test]
    fn when_the_last_copy_goes_so_do_the_chunks() {
        let dir = Scratch::new("dup-last");
        let conn = dir.db();
        a_file_and_its_copy(&conn);
        remove(&conn, Path::new("/a")).unwrap();
        remove(&conn, Path::new("/b/x.md")).unwrap();
        assert_eq!(counts(&conn).unwrap(), (1, 0));
    }

    fn old_index(dir: &Path) -> PathBuf {
        let db = dir.join("i.sqlite");
        Connection::open(&db)
            .unwrap()
            .execute_batch(
                "CREATE TABLE files (id INTEGER PRIMARY KEY, path TEXT NOT NULL UNIQUE,
                 mtime INTEGER NOT NULL, size INTEGER NOT NULL);
                 INSERT INTO files (path, mtime, size) VALUES ('/old.md', 1, 2);
                 CREATE TABLE chunks (id INTEGER PRIMARY KEY, file_id INTEGER NOT NULL,
                 start_line INTEGER NOT NULL, text TEXT NOT NULL, embedding BLOB NOT NULL);
                 INSERT INTO chunks (file_id, start_line, text, embedding) VALUES (1, 1, 'x', x'');",
            )
            .unwrap();
        db
    }

    #[test]
    fn an_old_index_gains_the_hash_and_kind_columns() {
        let dir = Scratch::new("mig");
        let conn = open(&old_index(&dir)).unwrap();
        let hash: Option<Vec<u8>> = conn
            .query_row("SELECT sha256 FROM files WHERE path = '/old.md'", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(hash, None);
        let kind: i64 = conn
            .query_row("SELECT kind FROM chunks", [], |r| r.get(0))
            .unwrap();
        assert_eq!(kind, Kind::Text as i64);
    }

    #[test]
    fn an_old_index_gains_its_chunks_in_the_word_index_by_text_and_file_name() {
        let dir = Scratch::new("mig-words");
        let conn = open(&old_index(&dir)).unwrap();
        assert_eq!(matching(&conn, "x"), [1]);
        assert_eq!(matching(&conn, "old"), [1]);
    }

    #[test]
    fn only_a_lasting_write_waits_for_the_disk() {
        let dir = Scratch::new("lasting");
        let conn = dir.db();
        let level = || -> i64 {
            conn.query_row("PRAGMA synchronous", [], |r| r.get(0))
                .unwrap()
        };
        const NORMAL: i64 = 1;
        const FULL: i64 = 2;
        assert_eq!(level(), NORMAL);
        assert_eq!(schema::lasting(&conn, || Ok(level())).unwrap(), FULL);
        assert_eq!(level(), NORMAL);
        assert!(schema::lasting(&conn, || -> Result<()> { bail!("no") }).is_err());
        assert_eq!(level(), NORMAL, "after a write that fails");
    }

    #[test]
    fn opening_a_migrated_index_again_changes_nothing() {
        let dir = Scratch::new("mig-again");
        let db = old_index(&dir);
        open(&db).unwrap();
        open(&db).unwrap();
        assert_eq!(matching(&open(&db).unwrap(), "x"), [1]);
    }

    fn nested_roots(dir: &Scratch) -> Connection {
        let conn = dir.db();
        for r in ["/dev", "/dev/proj", "/dev/.hidden/p2"] {
            conn.execute("INSERT INTO roots (path) VALUES (?1)", [r])
                .unwrap();
        }
        for p in ["/dev/a.md", "/dev/proj/b.md", "/dev/.hidden/p2/c.md"] {
            conn.execute(
                "INSERT INTO files (path, mtime, size) VALUES (?1, 0, 0)",
                [p],
            )
            .unwrap();
        }
        conn
    }

    fn file_paths(conn: &Connection) -> Vec<String> {
        conn.prepare("SELECT path FROM files ORDER BY path")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    }

    #[test]
    fn forgetting_an_inner_root_keeps_what_the_outer_one_walks() {
        let dir = Scratch::new("forget-inner");
        let conn = nested_roots(&dir);
        assert_eq!(forget(&conn, Path::new("/dev/proj")).unwrap(), 0);
        assert_eq!(
            file_paths(&conn),
            ["/dev/.hidden/p2/c.md", "/dev/a.md", "/dev/proj/b.md"]
        );
    }

    #[test]
    fn forgetting_the_outer_root_keeps_the_roots_inside_it() {
        let dir = Scratch::new("forget-outer");
        let conn = nested_roots(&dir);
        assert_eq!(forget(&conn, Path::new("/dev")).unwrap(), 1);
        assert_eq!(
            file_paths(&conn),
            ["/dev/.hidden/p2/c.md", "/dev/proj/b.md"]
        );
    }

    #[test]
    fn forgetting_a_root_under_a_hidden_directory_drops_all_of_it() {
        let dir = Scratch::new("forget-hidden");
        let conn = nested_roots(&dir);
        assert_eq!(forget(&conn, Path::new("/dev/.hidden/p2")).unwrap(), 1);
        assert_eq!(file_paths(&conn), ["/dev/a.md", "/dev/proj/b.md"]);
    }

    #[test]
    fn forgetting_a_root_nothing_overlaps_drops_everything_under_it() {
        let dir = Scratch::new("forget-alone");
        let conn = nested_roots(&dir);
        conn.execute_batch("DELETE FROM roots WHERE path != '/dev/proj'")
            .unwrap();
        assert_eq!(forget(&conn, Path::new("/dev/proj")).unwrap(), 1);
    }

    #[test]
    fn largest_folders_name_where_the_bulk_is() {
        let dir = Scratch::new("largest");
        let conn = dir.db();
        conn.execute_batch("INSERT INTO roots VALUES ('/h'), ('/h/dev/app');")
            .unwrap();
        let mut v = vec![0f32; DIM];
        v[0] = 1.0;
        for (path, n) in [
            ("/h/dev/linux/drivers/gpu/a.c", 40),
            ("/h/dev/linux/drivers/gpu/b.c", 50),
            ("/h/dev/linux/README", 5),
            ("/h/notes/x.md", 20),
            ("/h/notes/y.md", 10),
            // A root inside a root: its folders count, the root itself doesn't.
            ("/h/dev/app/src/main.rs", 30),
            ("/h/top.md", 99),
        ] {
            conn.execute(
                "INSERT INTO files (path, mtime, size) VALUES (?1, 0, 0)",
                [path],
            )
            .unwrap();
            let file = conn.last_insert_rowid();
            for _ in 0..n {
                conn.execute(
                    "INSERT INTO chunks (file_id, start_line, text, embedding) VALUES (?1, 1, '', ?2)",
                    params![file, to_blob(&v)],
                )
                .unwrap();
            }
        }
        let got = largest_folders(&conn, 10).unwrap();
        let got: Vec<(&str, u64)> = got.iter().map(|(p, n)| (p.to_str().unwrap(), *n)).collect();
        assert_eq!(
            got,
            [
                ("/h/dev/linux/drivers/gpu", 90),
                ("/h/dev/app/src", 30),
                ("/h/notes", 30)
            ]
        );
        assert_eq!(largest_folders(&conn, 1).unwrap().len(), 1);
    }

    fn documents_on_and_code(on: bool) -> FileTypes {
        let mut formats = Formats::default();
        formats.documents.enabled = Some(true);
        formats.code.enabled = Some(on);
        FileTypes::new(&formats).unwrap()
    }

    #[test]
    fn a_notebook_is_a_document_even_with_code_on() {
        let path = Path::new("/r/churn.ipynb");
        for code in [false, true] {
            let types = documents_on_and_code(code);
            assert_eq!(types.kind(path), Some(Kind::Document));
        }
        assert_eq!(FileTypes::default().kind(path), None);
    }

    #[test]
    fn a_notebook_named_for_secrets_is_not_taken() {
        let types = documents_on_and_code(false);
        assert_eq!(types.kind(Path::new("/r/credentials.ipynb")), None);
        let pdf = Path::new("/r/credentials.pdf");
        assert_eq!(types.kind(pdf), Some(Kind::Document));
    }

    #[test]
    fn a_git_ignored_notebook_is_not_taken() {
        let repo = Scratch::new("notebook-ignored");
        fs::create_dir_all(repo.join(".git")).unwrap();
        fs::write(repo.join(".gitignore"), "scratch.ipynb\n").unwrap();
        let types = documents_on_and_code(false);
        assert_eq!(types.kind(&repo.join("scratch.ipynb")), None);
        let kept = types.kind(&repo.join("report.ipynb"));
        assert_eq!(kept, Some(Kind::Document));
    }

    #[test]
    fn config_files_are_not_indexed() {
        for f in ["a.toml", "b.yaml", "c.json", "d.ini", "e.conf", ".env"] {
            assert!(!text_file(Path::new(f)), "{f}");
        }
        assert!(text_file(Path::new("notes.md")));
    }

    fn a_tree_with_a_link_out(name: &str) -> Scratch {
        let dir = Scratch::new(name);
        fs::create_dir_all(dir.join("root/real")).unwrap();
        fs::create_dir_all(dir.join("secret")).unwrap();
        fs::write(dir.join("root/real/a.md"), "a").unwrap();
        fs::write(dir.join("secret/tax.md"), "s").unwrap();
        std::os::unix::fs::symlink(dir.join("secret"), dir.join("root/link")).unwrap();
        dir
    }

    fn walked_files(root: &Path) -> Vec<PathBuf> {
        walk(root, &Excludes::default())
            .filter(|e| e.file_type().is_file())
            .map(|e| e.into_path())
            .collect()
    }

    #[test]
    fn walk_does_not_follow_symlinks() {
        let dir = a_tree_with_a_link_out("links");
        assert_eq!(
            walked_files(&dir.join("root")),
            [dir.join("root/real/a.md")]
        );
        assert!(!is_real_dir(&dir.join("root/link")));
        assert!(is_real_dir(&dir.join("root/real")));
    }

    #[test]
    fn a_link_given_as_the_root_is_not_followed() {
        let dir = a_tree_with_a_link_out("link-root");
        assert!(walked_files(&dir.join("root/link")).is_empty());
    }

    #[test]
    fn blob_roundtrip() {
        let v: Vec<f32> = (0..DIM).map(|i| i as f32 / 7.0).collect();
        assert_eq!(from_blob(&to_blob(&v)).unwrap(), v);
        assert!(from_blob(&[0u8; 12]).is_none());
    }

    #[test]
    fn generated_trees_and_files_are_skipped() {
        for d in [
            "coverage",
            "obj",
            "vendor",
            "cmake-build-release",
            ".git",
            "node_modules",
            "miniconda3",
        ] {
            assert!(skipped_dir(d), "{d}");
        }
        for d in ["src", "bin", "out", "docs", "covered"] {
            assert!(!skipped_dir(d), "{d}");
        }
        let code = FileTypes {
            code: true,
            ..FileTypes::default()
        };
        assert_eq!(code.kind(Path::new("/p/app.min.js")), None);
        assert_eq!(code.kind(Path::new("/p/vendor.bundle.js")), None);
        assert_eq!(code.kind(Path::new("/p/app.js")), Some(Kind::Code));
        assert_eq!(code.kind(Path::new("/p/README.md")), Some(Kind::Text));
    }

    #[test]
    fn code_is_off_unless_turned_on() {
        assert_eq!(FileTypes::default().kind(Path::new("/p/app.js")), None);
    }

    const TRANSCRIPTS: &str = "/h/.local/share/vinowhisper/transcripts";
    const SESSION: &str = "2026-10-27-140512.vwsession";

    #[test]
    fn sessions_are_taken_anywhere_while_on() {
        let dir = PathBuf::from(TRANSCRIPTS);
        let on = FileTypes::default().with_sessions(true, Some(dir.clone()));
        let off = FileTypes::default().with_sessions(false, Some(dir.clone()));
        let s = SESSION;
        assert_eq!(on.kind(&dir.join(s)), Some(Kind::Session));
        assert_eq!(
            on.kind(&Path::new("/h/Documents").join(s)),
            Some(Kind::Session)
        );
        assert_eq!(off.kind(&dir.join(s)), None);
        assert_eq!(off.kind(&Path::new("/h/Documents").join(s)), None);
        assert_eq!(on.sessions_dirs(), (&[dir][..], true));
    }

    #[test]
    fn a_live_transcript_or_half_written_bundle_in_vinowhispers_folder_is_not_taken() {
        let dir = PathBuf::from(TRANSCRIPTS);
        let on = FileTypes::default().with_sessions(true, Some(dir.clone()));
        assert_eq!(on.kind(&dir.join("2026-10-28-090000.txt")), None);
        assert_eq!(on.kind(&dir.join(format!(".{SESSION}.k3j.tmp"))), None);
    }

    #[test]
    fn sessions_are_looked_for_in_a_native_install_and_in_the_flatpak() {
        let dirs = sessions_dirs_in(Some("/h/.local/share".into()), Some("/h".into()));
        assert_eq!(
            dirs,
            [
                PathBuf::from("/h/.local/share/vinowhisper/transcripts"),
                PathBuf::from(
                    "/h/.var/app/io.github.karanshukla.vinowhisper/data/vinowhisper/transcripts"
                ),
            ]
        );
        assert!(sessions_dirs_in(None, None).is_empty());
    }

    #[test]
    fn a_live_transcript_in_the_flatpaks_folder_is_not_taken_either() {
        let dirs = sessions_dirs_in(Some("/h/.local/share".into()), Some("/h".into()));
        let types = FileTypes {
            sessions: true,
            sessions_dirs: dirs.clone(),
            ..FileTypes::default()
        };
        assert_eq!(types.kind(&dirs[1].join("2026-11-14-090000.txt")), None);
        assert_eq!(
            types.kind(&dirs[1].join("2026-11-14-090000.vwsession")),
            Some(Kind::Session)
        );
    }

    #[test]
    fn compact_returns_freed_pages() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("CREATE TABLE t (b BLOB); PRAGMA page_size = 4096;")
            .unwrap();
        for _ in 0..200 {
            conn.execute("INSERT INTO t VALUES (zeroblob(4000))", [])
                .unwrap();
        }
        conn.execute("DELETE FROM t", []).unwrap();
        let free = |c: &Connection| -> i64 {
            c.query_row("PRAGMA freelist_count", [], |r| r.get(0))
                .unwrap()
        };
        assert!(free(&conn) > 100);
        compact(&conn).unwrap();
        assert_eq!(free(&conn), 0);
    }

    #[test]
    fn stale_finds_new_changed_and_gone_files() {
        let dir = Scratch::new("stale");
        let conn = open(&dir.join("db/index.sqlite")).unwrap();
        let root = dir.join("root");
        fs::create_dir_all(&root).unwrap();
        for f in ["same.md", "edited.md", "new.md", "skip.toml"] {
            fs::write(root.join(f), f).unwrap();
        }
        let record = |name: &str, stamp: (i64, i64)| {
            conn.execute(
                "INSERT INTO files (path, mtime, size) VALUES (?1, ?2, ?3)",
                params![root.join(name).to_str().unwrap(), stamp.0, stamp.1],
            )
            .unwrap();
        };
        let real = |name: &str| stamp_of(&fs::metadata(root.join(name)).unwrap()).unwrap();
        record("same.md", real("same.md"));
        record("edited.md", (0, 0));
        record("deleted.md", (0, 0));
        record("skip.toml", real("skip.toml"));
        let mut got: Vec<String> = stale(&conn, &root, &Excludes::default(), &FileTypes::default())
            .unwrap()
            .iter()
            .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        got.sort();
        assert_eq!(got, ["deleted.md", "edited.md", "new.md", "skip.toml"]);
    }

    #[test]
    fn int8_scores_track_f32() {
        let a: [f32; DIM] = std::array::from_fn(|i| ((i * 7) % 13) as f32 / 13.0 - 0.5);
        let b: [f32; DIM] = std::array::from_fn(|i| ((i * 5) % 11) as f32 / 11.0 - 0.5);
        let exact: f32 = a.iter().zip(&b).map(|(x, y)| x * y).sum();
        let ((qa, sa), (qb, sb)) = (quantize(&a), quantize(&b));
        let approx = dot(&qa, &qb) as f32 * sa * sb;
        assert!(
            (approx - exact).abs() < 0.01 * exact.abs().max(1.0),
            "{approx} vs {exact}"
        );
        assert_eq!(quantize(&[0.0; DIM]), ([0; DIM], 0.0));
    }

    #[test]
    fn search_returns_the_best_k_in_order() {
        let dir = Scratch::new("search");
        let conn = dir.db();
        conn.execute(
            "INSERT INTO files (id, path, mtime, size) VALUES (1, '/f', 0, 0)",
            [],
        )
        .unwrap();
        // Chunk i points along axis 0 with weight i/10, so higher i scores higher.
        for i in 0..10 {
            let mut v = vec![0f32; DIM];
            v[0] = i as f32 / 10.0;
            conn.execute(
                "INSERT INTO chunks (id, file_id, start_line, text, embedding) VALUES (?1, 1, ?1, '', ?2)",
                params![i + 1, to_blob(&v)],
            )
            .unwrap();
        }
        let vectors = Vectors::load(&conn).unwrap();
        let mut q = vec![0f32; DIM];
        q[0] = 1.0;
        let lines: Vec<i64> = search(&conn, &vectors, &q, None, Kind::Text, 3)
            .unwrap()
            .iter()
            .map(|h| h.line)
            .collect();
        assert_eq!(lines, [10, 9, 8]);
    }

    fn images_on() -> FileTypes {
        let mut f = Formats::default();
        f.images.enabled = Some(true);
        FileTypes::new(&f).unwrap()
    }

    #[test]
    fn images_are_wanted_only_while_on() {
        let off = FileTypes::default();
        assert_eq!(off.kind(Path::new("/p/a.JPG")), None);
        assert_eq!(off.kind(Path::new("/p/a.md")), Some(Kind::Text));
        let on = images_on();
        assert_eq!(on.kind(Path::new("/p/a.JPG")), Some(Kind::Image));
        assert_eq!(on.kind(Path::new("/p/a.webp")), Some(Kind::Image));
        assert_eq!(on.kind(Path::new("/p/a.md")), Some(Kind::Text));
        assert_eq!(on.kind(Path::new("/p/a.xcf")), None);
    }

    #[test]
    fn documents_are_wanted_only_while_on() {
        let doc = Path::new("/p/statement.PDF");
        assert_eq!(FileTypes::default().kind(doc), None);
        let mut f = Formats::default();
        f.documents.enabled = Some(true);
        let on = FileTypes::new(&f).unwrap();
        assert_eq!(on.kind(doc), Some(Kind::Document));
        assert_eq!(on.kind(Path::new("/p/a.csv")), Some(Kind::Document));
        assert_eq!(on.kind(Path::new("/p/a.md")), Some(Kind::Text));
        assert_eq!(on.kind(Path::new("/p/a.mobi")), None);
    }

    #[test]
    fn documents_are_searched_apart_from_text() {
        let dir = Scratch::new("docs");
        let conn = dir.db();
        add_file(&conn, "/notes.md", &[0]);
        add_file(&conn, "/a.pdf", &[0]);
        conn.execute("UPDATE chunks SET kind = 2 WHERE file_id = (SELECT id FROM files WHERE path = '/a.pdf')", []).unwrap();
        let v = Vectors::load(&conn).unwrap();
        let mut q = vec![0f32; DIM];
        q[0] = 1.0;
        let paths = |kind| -> Vec<String> {
            search(&conn, &v, &q, None, kind, 5)
                .unwrap()
                .into_iter()
                .map(|h| h.path)
                .collect()
        };
        assert_eq!(paths(Kind::Text), ["/notes.md"]);
        assert_eq!(paths(Kind::Document), ["/a.pdf"]);
        assert!(paths(Kind::Image).is_empty());
    }

    #[test]
    fn a_document_that_does_not_parse_has_no_chunks() {
        let parse = crate::extract::parts;
        assert!(document_parts(Path::new("/p/a.pdf"), b"not a pdf", 0, parse).is_err());
    }

    #[test]
    fn a_run_of_parts_over_max_file_bytes_of_text_is_refused() {
        let one_slide_over = format!(
            "<draw:page><text:p>{}</text:p></draw:page>",
            "word ".repeat(250_000)
        );
        let parse = crate::extract::parts;
        assert!(
            document_parts(Path::new("/p/a.fodp"), one_slide_over.as_bytes(), 0, parse).is_err()
        );
    }

    fn add_partial(conn: &Connection, path: &Path, done: i64, total: i64) -> i64 {
        let (mtime, size) = stamp_of(&fs::metadata(path).unwrap()).unwrap();
        conn.execute(
            "INSERT INTO files (path, mtime, size, sha256) VALUES (?1, ?2, ?3, x'01')",
            params![path.to_str().unwrap(), mtime, size],
        )
        .unwrap();
        let id = conn.last_insert_rowid();
        conn.execute(
            "INSERT INTO chunks (file_id, start_line, text, embedding) VALUES (?1, 1, 'first', ?2)",
            params![id, axis(0)],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO partial (file_id, done, total) VALUES (?1, ?2, ?3)",
            params![id, done, total],
        )
        .unwrap();
        id
    }

    #[test]
    fn media_partial_counts_audio_and_video_only() {
        let dir = Scratch::new("media-wait");
        let conn = dir.db();
        let book = dir.join("book.txt");
        let clip = dir.join("clip.mp4");
        fs::write(&book, "a long book").unwrap();
        fs::write(&clip, "frames").unwrap();
        add_partial(&conn, &book, 30, 70);
        assert_eq!(media_partial(&conn).unwrap(), 0);
        let id = add_partial(&conn, &clip, 0, 22);
        conn.execute("UPDATE partial SET media = 1 WHERE file_id = ?1", [id])
            .unwrap();
        assert_eq!(media_partial(&conn).unwrap(), 1);
    }

    #[test]
    fn the_rest_of_a_long_document_resumes_where_it_stopped() {
        let dir = Scratch::new("rest");
        let db = dir.join("i.sqlite");
        let mut conn = open(&db).unwrap();
        let book = dir.join("book.txt");
        fs::write(&book, "a long book").unwrap();
        let key = book.to_str().unwrap().to_owned();
        let id = add_partial(&conn, &book, 30, 70);
        assert!(has_partial(&conn, true).unwrap());
        assert_eq!(partial(&conn, 10).unwrap(), [(key.clone(), 30, 70)]);
        let parts = |from| Next::Parts {
            id,
            path: key.clone(),
            from,
            total: 70,
            scan: false,
        };
        assert_eq!(next_rest(&conn, true).unwrap(), Some(parts(30)));
        let run = [(31, "second".to_owned())];
        store_rest(&mut conn, id, Kind::Text, 60, 70, &run, &[vec![0.0; DIM]]).unwrap();
        drop(conn);
        let mut conn = open(&db).unwrap();
        assert_eq!(next_rest(&conn, true).unwrap(), Some(parts(60)));
        let run = [(61, "third".to_owned())];
        store_rest(&mut conn, id, Kind::Text, 70, 70, &run, &[vec![0.0; DIM]]).unwrap();
        assert_eq!(next_rest(&conn, true).unwrap(), None);
        assert!(!has_partial(&conn, true).unwrap());
        assert_eq!(counts(&conn).unwrap(), (1, 3));
        assert_eq!(counts_by_kind(&conn).unwrap()[0], (1, 3));
    }

    #[test]
    fn a_long_document_that_changed_or_went_is_indexed_again() {
        let dir = Scratch::new("again");
        let conn = dir.db();
        let book = dir.join("book.txt");
        fs::write(&book, "a long book").unwrap();
        let key = book.to_str().unwrap().to_owned();
        let id = add_partial(&conn, &book, 30, 70);
        fs::write(&book, "a longer book").unwrap();
        assert_eq!(
            next_rest(&conn, true).unwrap(),
            Some(Next::Again(key.clone()))
        );
        fs::remove_file(&book).unwrap();
        assert_eq!(next_rest(&conn, true).unwrap(), Some(Next::Again(key)));
        conn.execute("DELETE FROM files WHERE id = ?1", [id])
            .unwrap();
        assert!(!has_partial(&conn, true).unwrap());
    }

    #[test]
    fn a_copy_takes_over_a_long_document_indexed_in_part() {
        let dir = Scratch::new("hand");
        let conn = dir.db();
        let book = dir.join("book.pdf");
        fs::write(&book, "%PDF").unwrap();
        let id = add_partial(&conn, &book, 30, 640);
        conn.execute(
            "INSERT INTO files (path, mtime, size, sha256) VALUES ('/copy.pdf', 0, 0, x'01')",
            [],
        )
        .unwrap();
        let copy = conn.last_insert_rowid();
        conn.execute("DELETE FROM files WHERE id = ?1", [id])
            .unwrap();
        assert_eq!(
            partial(&conn, 10).unwrap(),
            [("/copy.pdf".to_owned(), 30, 640)]
        );
        assert_eq!(counts(&conn).unwrap(), (1, 1));
        conn.execute("DELETE FROM files WHERE id = ?1", [copy])
            .unwrap();
        assert!(!has_partial(&conn, true).unwrap());
    }

    #[test]
    fn text_past_the_budget_is_left_out() {
        let mut run = vec![(1, "x".repeat(600)), (2, "y".repeat(600))];
        assert!(!text_budget(&mut run, 0));
        assert_eq!(run.len(), 2);
        assert!(text_budget(&mut run, MAX_TEXT_BYTES - 1000));
        assert_eq!(run.len(), 1);
        assert!(text_budget(&mut run, MAX_TEXT_BYTES));
        assert!(run.is_empty());
    }

    #[test]
    fn text_exactly_at_the_budget_is_kept() {
        let mut run = vec![(1, "x".repeat(600))];
        assert!(!text_budget(&mut run, MAX_TEXT_BYTES - 600));
        assert_eq!(run.len(), 1);
    }

    #[test]
    fn text_one_byte_past_the_budget_is_left_out() {
        let mut run = vec![(1, "x".repeat(600))];
        assert!(text_budget(&mut run, MAX_TEXT_BYTES - 599));
        assert!(run.is_empty());
    }

    fn indexable_html_of(name: &str, len: u64) -> Option<Kind> {
        let dir = Scratch::new(name);
        let file = fs::File::create(dir.join("page.html")).unwrap();
        file.set_len(len).unwrap();
        let entry = WalkDir::new(&dir)
            .into_iter()
            .filter_map(|e| e.ok())
            .find(|e| e.file_type().is_file())
            .unwrap();
        indexable(&entry, &FileTypes::default()).map(|(k, _)| k)
    }

    #[test]
    fn a_file_exactly_at_its_kinds_size_cap_is_indexable() {
        assert_eq!(
            indexable_html_of("cap-at", MAX_FILE_BYTES),
            Some(Kind::Text)
        );
    }

    #[test]
    fn a_file_one_byte_over_its_kinds_size_cap_is_not_indexable() {
        assert_eq!(indexable_html_of("cap-over", MAX_FILE_BYTES + 1), None);
    }

    #[test]
    fn prose_may_be_a_book_but_code_may_not() {
        assert_eq!(
            Kind::Text.max_bytes(Path::new("/b/Moby Dick.TXT")),
            MAX_TEXT_BYTES
        );
        assert_eq!(
            Kind::Text.max_bytes(Path::new("/b/notes.md")),
            MAX_TEXT_BYTES
        );
        assert_eq!(Kind::Text.max_bytes(Path::new("/b/gen.rs")), MAX_FILE_BYTES);
        assert_eq!(
            Kind::Text.max_bytes(Path::new("/b/page.html")),
            MAX_FILE_BYTES
        );
    }

    #[test]
    fn kinds_are_searched_apart_and_purged_when_turned_off() {
        let dir = Scratch::new("kinds");
        let conn = dir.db();
        add_file(&conn, "/notes.md", &[0, 1]);
        add_file(&conn, "/cat.png", &[0]);
        conn.execute("UPDATE chunks SET kind = 1, start_line = 0 WHERE file_id = (SELECT id FROM files WHERE path = '/cat.png')", []).unwrap();
        let mut v = Vectors::load(&conn).unwrap();
        let mut q = vec![0f32; DIM];
        q[0] = 1.0;
        let paths = |v: &Vectors, kind| -> Vec<String> {
            search(&conn, v, &q, None, kind, 5)
                .unwrap()
                .into_iter()
                .map(|h| h.path)
                .collect()
        };
        assert_eq!(paths(&v, Kind::Image), ["/cat.png"]);
        assert_eq!(paths(&v, Kind::Text), ["/notes.md", "/notes.md"]);
        remove(&conn, Path::new("/notes.md")).unwrap();
        add_file(&conn, "/b.md", &[0]);
        v.refresh(&conn).unwrap();
        assert_eq!(paths(&v, Kind::Image), ["/cat.png"]);
        assert_eq!(paths(&v, Kind::Text), ["/b.md"]);

        assert_eq!(purge_types(&conn, &images_on()).unwrap(), 0);
        assert_eq!(purge_types(&conn, &FileTypes::default()).unwrap(), 1);
        v.refresh(&conn).unwrap();
        assert!(paths(&v, Kind::Image).is_empty());
    }

    #[test]
    fn counts_are_split_by_kind() {
        let dir = Scratch::new("bykind");
        let conn = dir.db();
        add_file(&conn, "/notes.md", &[0, 1]);
        add_file(&conn, "/more.md", &[2]);
        add_file(&conn, "/cat.png", &[3]);
        conn.execute("UPDATE chunks SET kind = 1 WHERE file_id = (SELECT id FROM files WHERE path = '/cat.png')", []).unwrap();
        assert_eq!(
            counts_by_kind(&conn).unwrap(),
            [(2, 3), (0, 0), (1, 1), (0, 0), (0, 0), (0, 0)]
        );
        assert_eq!(counts(&conn).unwrap(), (3, 4));
    }

    #[test]
    fn a_document_recorded_without_text_counts_under_no_kind() {
        let dir = Scratch::new("bykind-empty");
        let conn = dir.db();
        conn.execute(
            "INSERT INTO files (path, mtime, size) VALUES ('/scan.pdf', 0, 0)",
            [],
        )
        .unwrap();
        assert_eq!(counts_by_kind(&conn).unwrap(), [(0, 0); 6]);
        assert_eq!(counts(&conn).unwrap(), (1, 0));
    }

    #[test]
    fn an_indexed_image_gives_its_vector_and_so_does_a_copy() {
        let dir = Scratch::new("simv");
        let conn = dir.db();
        conn.execute(
            "INSERT INTO files (path, mtime, size, sha256) VALUES ('/p/a.jpg', 0, 0, x'aa')",
            [],
        )
        .unwrap();
        let a = conn.last_insert_rowid();
        conn.execute(
            "INSERT INTO chunks (file_id, start_line, text, embedding, kind) VALUES (?1, 0, '', ?2, 1)",
            params![a, axis(3)],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO files (path, mtime, size, sha256) VALUES ('/p/copy.jpg', 0, 0, x'aa')",
            [],
        )
        .unwrap();
        add_file(&conn, "/p/notes.md", &[4]);
        let mut want = vec![0f32; DIM];
        want[3] = 1.0;
        assert_eq!(image_vector(&conn, "/p/a.jpg").unwrap(), Some(want.clone()));
        assert_eq!(image_vector(&conn, "/p/copy.jpg").unwrap(), Some(want));
        assert_eq!(image_vector(&conn, "/p/notes.md").unwrap(), None);
        assert_eq!(image_vector(&conn, "/p/missing.jpg").unwrap(), None);
    }

    pub(super) fn axis(axis: usize) -> Vec<u8> {
        let mut v = vec![0f32; DIM];
        v[axis] = 1.0;
        to_blob(&v)
    }

    pub(super) fn add_file(conn: &Connection, path: &str, axes: &[usize]) -> Vec<i64> {
        conn.execute(
            "INSERT INTO files (path, mtime, size) VALUES (?1, 0, 0)",
            [path],
        )
        .unwrap();
        let file = conn.last_insert_rowid();
        axes.iter()
            .map(|a| {
                conn.execute(
                    "INSERT INTO chunks (file_id, start_line, text, embedding) VALUES (?1, 1, '', ?2)",
                    params![file, axis(*a)],
                )
                .unwrap();
                conn.last_insert_rowid()
            })
            .collect()
    }

    fn contents(v: &Vectors) -> Vec<(i64, usize)> {
        let mut out: Vec<_> = v
            .ids
            .iter()
            .zip(v.data.as_chunks::<DIM>().0)
            .map(|(id, d)| (*id, d.iter().position(|x| *x == 127).unwrap()))
            .collect();
        out.sort();
        out
    }

    fn matching(conn: &Connection, query: &str) -> Vec<i64> {
        let terms = expression(query).unwrap().terms;
        let mut ids: Vec<i64> = conn
            .prepare("SELECT rowid FROM chunk_words WHERE chunk_words MATCH ?1")
            .unwrap()
            .query_map([terms.join(" ")], |r| r.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        ids.sort();
        ids
    }

    #[test]
    fn no_query_can_break_the_word_lookup() {
        let dir = Scratch::new("fts");
        let conn = dir.db();
        add_file(&conn, "/notes/a.md", &[0]);
        conn.execute("UPDATE chunks SET text = 'near the end, or not'", [])
            .unwrap();
        for q in [
            "foo AND bar",
            "NEAR(a b)",
            "NEAR",
            "text:near",
            "pre*",
            "\"unbalanced",
            "a\"b",
            "\"\" \"\"",
            "-x",
            "^start",
            "(a OR b",
            "col : val + 1",
            "{name text}: x",
            "C++",
            "don't",
            "café 日本語 🙂",
            "OR",
            "NOT",
        ] {
            if let Some(Expression { terms, .. }) = expression(q) {
                assert!(ranked(&conn, &terms).is_ok(), "{q} -> {terms:?}");
            }
        }
        assert!(matching(&conn, "text:end").is_empty());
        for q in ["", "  ", "***", "\"\"", "- : ()"] {
            assert!(expression(q).is_none(), "{q}");
        }
    }

    #[test]
    fn operators_are_words_like_any_other() {
        let dir = Scratch::new("fts-ops");
        let conn = dir.db();
        add_file(&conn, "/a.md", &[0]);
        conn.execute("UPDATE chunks SET text = 'near the end, or not'", [])
            .unwrap();
        assert_eq!(matching(&conn, "near or not"), [1]);
        assert_eq!(matching(&conn, "end NOT near"), [1]);
    }

    #[test]
    fn identifiers_and_quotes_lean_on_exact_words() {
        for q in [
            "INV-20431",
            "E0502",
            "TODO",
            "foo_bar",
            "v2.1",
            "\"lunch with sam\"",
        ] {
            assert!(expression(q).unwrap().exact, "{q}");
        }
        for q in [
            "invoice",
            "Karan",
            "don't",
            "invoice INV-20431",
            "\"a\" b \"c\"",
            "photos from 2019",
        ] {
            assert!(!expression(q).unwrap().exact, "{q}");
        }
    }

    fn invoices(conn: &Connection) -> i64 {
        let general = add_file(conn, "/inv/general.md", &[0])[0];
        let near = add_file(conn, "/inv/near.md", &[0])[0];
        let numbered = add_file(conn, "/inv/march.md", &[1])[0];
        let set = |id: i64, text: &str, v: &[f32]| {
            let mut e = vec![0f32; DIM];
            e[..v.len()].copy_from_slice(v);
            conn.execute(
                "UPDATE chunks SET text = ?1, embedding = ?2 WHERE id = ?3",
                params![text, to_blob(&e), id],
            )
            .unwrap();
        };
        set(general, "Invoices are due in 30 days.", &[0.8, 0.6]);
        set(near, "The march invoice total.", &[0.78, 0.6257]);
        set(numbered, "Invoice INV-20431, total 120 EUR", &[0.2, 0.98]);
        numbered
    }

    fn along_axis_0(conn: &Connection, words: &str, k: usize) -> Vec<String> {
        let vectors = Vectors::load(conn).unwrap();
        let words = (!words.is_empty()).then(|| Words::find(conn, words).unwrap());
        let mut q = vec![0f32; DIM];
        q[0] = 1.0;
        search(conn, &vectors, &q, words.as_ref(), Kind::Text, k)
            .unwrap()
            .into_iter()
            .map(|h| h.path)
            .collect()
    }

    #[test]
    fn without_words_the_closest_vector_leads() {
        let dir = Scratch::new("hybrid-none");
        let conn = dir.db();
        invoices(&conn);
        assert_eq!(along_axis_0(&conn, "", 1), ["/inv/general.md"]);
    }

    #[test]
    fn an_identifier_leads_whatever_its_cosine() {
        let dir = Scratch::new("hybrid-id");
        let conn = dir.db();
        invoices(&conn);
        assert_eq!(along_axis_0(&conn, "INV-20431", 1), ["/inv/march.md"]);
        assert_eq!(
            along_axis_0(&conn, "INV-20431", 3),
            ["/inv/march.md", "/inv/general.md", "/inv/near.md"]
        );
    }

    #[test]
    fn plain_words_nudge_a_near_tie_but_do_not_lift_a_far_chunk() {
        let dir = Scratch::new("hybrid-plain");
        let conn = dir.db();
        invoices(&conn);
        for words in ["march invoice", "invoice total"] {
            assert_eq!(
                along_axis_0(&conn, words, 2),
                ["/inv/near.md", "/inv/general.md"],
                "{words}"
            );
        }
    }

    #[test]
    fn file_names_count_as_words() {
        let dir = Scratch::new("hybrid-name");
        let conn = dir.db();
        let numbered = invoices(&conn);
        let name = Words::find(&conn, "march.md").unwrap();
        assert!(name.ids.contains(&numbered));
    }

    #[test]
    fn words_in_too_many_chunks_are_not_looked_up() {
        let dir = Scratch::new("common");
        let conn = dir.db();
        add_file(&conn, "/f.md", &[]);
        let tx = conn.unchecked_transaction().unwrap();
        for i in 0..=WORDS_MAX_CHUNKS {
            let text = if i == 7 { "common rare" } else { "common" };
            tx.execute(
                "INSERT INTO chunks (file_id, start_line, text, embedding) VALUES (1, 1, ?1, x'')",
                [text],
            )
            .unwrap();
        }
        tx.commit().unwrap();
        assert!(Words::find(&conn, "common").is_none());
        assert_eq!(Words::find(&conn, "common rare").unwrap().ids.len(), 1);
        assert_eq!(Words::find(&conn, "rare common").unwrap().ids.len(), 1);
        assert!(Words::find(&conn, "absent").unwrap().ids.is_empty());
    }

    fn words_db(name: &str, texts: &[&str]) -> (Scratch, Connection) {
        let dir = Scratch::new(name);
        let conn = dir.db();
        add_file(&conn, "/f.md", &[]);
        for t in texts {
            conn.execute(
                "INSERT INTO chunks (file_id, start_line, text, embedding) VALUES (1, 1, ?1, x'')",
                [t],
            )
            .unwrap();
        }
        (dir, conn)
    }

    #[test]
    fn a_misspelt_word_finds_the_nearest_word() {
        let (_dir, conn) = words_db(
            "typo",
            &[
                "please receive the quarterly budget",
                "we receive invoices monthly",
                "the budget forecast",
                "deceive the guards",
            ],
        );
        let w = Words::find(&conn, "recieve").unwrap();
        assert_eq!(w.ids.len(), 2, "receive, a swap away; deceive is two edits");
        assert_eq!(w.corrected, [("recieve".to_owned(), "receive".to_owned())]);
        let both = Words::find(&conn, "quartely budgte").unwrap();
        assert_eq!(both.ids.len(), 1);
        assert_eq!(both.corrected.len(), 2);
        let found = Words::find(&conn, "receive").unwrap();
        assert!(
            found.corrected.is_empty(),
            "a word that matches is left alone"
        );
        assert!(Words::find(&conn, "zzzzzz").unwrap().ids.is_empty());
    }

    #[test]
    fn cyrillic_yo_and_ye_match_each_other_in_word_index() {
        let (_dir, conn) = words_db("cyrillic-yo", &["3D-тренажёр по высоте", "чёрный ящик"]);
        let a = Words::find(&conn, "тренажер").unwrap();
        let b = Words::find(&conn, "тренажёр").unwrap();
        assert_eq!(a.ids, [1]);
        assert_eq!(b.ids, [1]);
        assert_eq!(Words::find(&conn, "черный").unwrap().ids, [2]);
    }

    #[test]
    fn cyrillic_misspelt_words_find_the_nearest_word() {
        let (_dir, conn) = words_db(
            "cyrillic-typo",
            &[
                "электробезопасность и пожарная безопасность",
                "страховочная привязь",
            ],
        );
        let w = Words::find(&conn, "электробезопастность").unwrap();
        assert_eq!(w.ids, [1]);
        assert_eq!(
            w.corrected,
            [(
                "электробезопастность".to_owned(),
                "электробезопасность".to_owned()
            )]
        );
        let w2 = Words::find(&conn, "страховачная").unwrap();
        assert_eq!(w2.ids, [2]);
    }

    #[test]
    fn short_cyrillic_words_are_not_miscorrected_to_unrelated_neighbours() {
        let (_dir, conn) = words_db("cyrillic-short", &["прошли годы", "покрытие из хрома"]);
        for q in ["горы", "храма", "борща"] {
            let w = Words::find(&conn, q).unwrap();
            assert!(w.corrected.is_empty(), "{q}: {:?}", w.corrected);
            assert!(w.ids.is_empty(), "{q}: {:?}", w.ids);
        }
    }

    #[test]
    fn numbers_identifiers_and_quoted_words_are_not_corrected() {
        let (_dir, conn) = words_db(
            "typo-exact",
            &[
                "invoice INV-20431 paid",
                "the TODO list",
                "please receive it",
            ],
        );
        for q in [
            "INV-2043l",
            "INV-20432",
            "TOD0",
            "TODX",
            "\"recieve\"",
            "please \"recieve\"",
        ] {
            let w = Words::find(&conn, q).unwrap();
            assert!(
                w.ids.is_empty() && w.corrected.is_empty(),
                "{q}: {:?}",
                w.ids
            );
        }
        assert!(
            Words::find(&conn, "rec").unwrap().ids.is_empty(),
            "too short to correct"
        );
    }

    #[test]
    fn a_rare_neighbour_of_a_common_word_is_not_an_alternative() {
        let mut texts = vec!["the market report"; 20];
        texts.push("the marker pen");
        let (_dir, conn) = words_db("typo-rare", &texts);
        let w = Words::find(&conn, "markxt").unwrap();
        assert_eq!(w.corrected, [("markxt".to_owned(), "market".to_owned())]);
    }

    #[test]
    fn the_word_index_follows_chunks() {
        let dir = Scratch::new("words");
        let conn = dir.db();
        conn.execute_batch(
            "INSERT INTO files (path, mtime, size, sha256) VALUES ('/a/first.md', 0, 0, x'01');
             INSERT INTO chunks (file_id, start_line, text, embedding) VALUES (1, 1, 'zebra', x'');
             INSERT INTO files (path, mtime, size, sha256) VALUES ('/b/second.md', 0, 0, x'01');",
        )
        .unwrap();
        assert_eq!(matching(&conn, "zebra"), [1]);
        assert_eq!(matching(&conn, "first"), [1]);
        remove(&conn, Path::new("/a")).unwrap();
        assert_eq!(matching(&conn, "zebra second"), [1]);
        assert!(matching(&conn, "first").is_empty());
        remove(&conn, Path::new("/b")).unwrap();
        assert!(matching(&conn, "zebra").is_empty());
    }

    fn reader_and_writer(dir: &Scratch) -> (Connection, Connection, Vectors) {
        let conn = dir.db();
        let writer = dir.db();
        add_file(&writer, "/base.md", &(0..20).collect::<Vec<_>>());
        add_file(&writer, "/a.md", &[20, 21, 22]);
        let v = Vectors::load(&conn).unwrap();
        assert_eq!(v.len(), 23);
        (conn, writer, v)
    }

    fn assert_caught_up(conn: &Connection, v: &mut Vectors) {
        assert!(v.catch_up(conn).unwrap(), "fell back to a full reload");
        assert_eq!(contents(v), contents(&Vectors::load(conn).unwrap()));
    }

    /// Every row of `chunk_vectors`, as `(id, kind, bytes of q)`.
    fn stored(conn: &Connection) -> Vec<(i64, i64, usize)> {
        conn.prepare("SELECT id, kind, length(q) FROM chunk_vectors ORDER BY id")
            .unwrap()
            .query_map([], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get::<_, i64>(2)? as usize))
            })
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap()
    }

    #[test]
    fn indexing_stores_each_chunks_vector_beside_it() {
        let conn = Scratch::new("vectors-insert").db();
        conn.execute(
            "INSERT INTO files (path, mtime, size) VALUES ('/a.md', 0, 0)",
            [],
        )
        .unwrap();
        let one_hot = |i: usize| (0..DIM).map(|j| f32::from(u8::from(i == j))).collect();
        let chunks = [(1, "one".to_owned()), (2, "two".to_owned())];
        insert_chunks(
            &conn,
            1,
            &chunks,
            &[one_hot(3), one_hot(4)],
            &[Kind::Text, Kind::Code],
        )
        .unwrap();
        assert_eq!(
            stored(&conn),
            [(1, Kind::Text as i64, DIM), (2, Kind::Code as i64, DIM)]
        );
        assert_eq!(contents(&Vectors::load(&conn).unwrap()), [(1, 3), (2, 4)]);
    }

    fn store_all(conn: &Connection) {
        let mut v = Vectors::load(conn).unwrap();
        while v.has_unstored() {
            v.store_some(conn).unwrap();
        }
    }

    /// `add_file` writes chunks alone, as a build from before the table does.
    #[test]
    fn an_index_from_before_the_vector_table_loads_and_is_filled_once() {
        let conn = Scratch::new("vectors-fill").db();
        let ids = add_file(&conn, "/a.md", &[5, 6]);
        conn.execute(
            "INSERT INTO chunks (file_id, start_line, text, embedding) VALUES (1, 1, '', x'00')",
            [],
        )
        .unwrap();
        let first = Vectors::load(&conn).unwrap();
        assert_eq!(contents(&first), [(ids[0], 5), (ids[1], 6)]);
        store_all(&conn);
        let lengths: Vec<usize> = stored(&conn).iter().map(|r| r.2).collect();
        assert_eq!(lengths, [DIM, DIM, 0]);
        let second = Vectors::load(&conn).unwrap();
        assert!(!second.has_unstored(), "the malformed one too");
        assert_eq!(contents(&second), contents(&first));
        assert_eq!(second.scales, first.scales);
    }

    #[test]
    fn an_index_larger_than_a_batch_is_stored_in_several() {
        let conn = Scratch::new("vectors-batches").db();
        add_file(&conn, "/a.md", &[1; 501]);
        let mut v = Vectors::load(&conn).unwrap();
        v.store_some(&conn).unwrap();
        assert_eq!(stored(&conn).len(), 500);
        assert!(v.has_unstored());
        v.store_some(&conn).unwrap();
        assert_eq!(stored(&conn).len(), 501);
        assert!(!v.has_unstored());
    }

    #[test]
    fn stored_vectors_follow_their_chunks() {
        let conn = Scratch::new("vectors-follow").db();
        let a = add_file(&conn, "/a.md", &[1])[0];
        let b = add_file(&conn, "/b.md", &[2])[0];
        store_all(&conn);
        conn.execute(
            "UPDATE chunks SET kind = ?1 WHERE id = ?2",
            [Kind::Code as i64, a],
        )
        .unwrap();
        remove(&conn, Path::new("/b.md")).unwrap();
        assert_eq!(stored(&conn), [(a, Kind::Code as i64, DIM)]);
        assert_eq!(add_file(&conn, "/c.md", &[7]), [b], "the id is reused");
        assert_eq!(contents(&Vectors::load(&conn).unwrap()), [(a, 1), (b, 7)]);
        let mut e = vec![0f32; DIM];
        e[9] = 1.0;
        conn.execute(
            "UPDATE chunks SET embedding = ?1 WHERE id = ?2",
            params![to_blob(&e), a],
        )
        .unwrap();
        assert_eq!(contents(&Vectors::load(&conn).unwrap()), [(a, 9), (b, 7)]);
    }

    #[test]
    fn a_chunk_replaced_since_the_load_is_stored_as_it_is_now() {
        let conn = Scratch::new("vectors-stale").db();
        add_file(&conn, "/a.md", &[1, 3]);
        let mut v = Vectors::load(&conn).unwrap();
        remove(&conn, Path::new("/a.md")).unwrap();
        assert_eq!(add_file(&conn, "/b.md", &[2]), [1], "the id is reused");
        v.store_some(&conn).unwrap();
        assert_eq!(stored(&conn).len(), 1);
        let now = Vectors::load(&conn).unwrap();
        assert!(!now.has_unstored());
        assert_eq!(contents(&now), [(1, 2)]);
    }

    #[test]
    fn storing_gives_up_while_another_connection_writes() {
        let dir = Scratch::new("vectors-busy");
        let (conn, writer) = (dir.db(), dir.db());
        add_file(&conn, "/a.md", &[1]);
        writer.execute_batch("BEGIN IMMEDIATE").unwrap();
        let mut v = Vectors::load(&conn).unwrap();
        assert_eq!(contents(&v), [(1, 1)]);
        assert!(v.store_some(&conn).is_err());
        assert!(!v.has_unstored());
        writer.execute_batch("COMMIT").unwrap();
        store_all(&conn);
        assert_eq!(stored(&conn).len(), 1);
    }

    #[test]
    fn refresh_applies_new_chunks_and_a_replaced_file() {
        let dir = Scratch::new("refresh-new");
        let (conn, writer, mut v) = reader_and_writer(&dir);
        add_file(&writer, "/c.md", &[23]);
        remove(&writer, Path::new("/a.md")).unwrap();
        add_file(&writer, "/a.md", &[24, 25]);
        assert_caught_up(&conn, &mut v);
        assert_eq!(v.len(), 23);
        assert_caught_up(&conn, &mut v);
    }

    /// SQLite hands out max(id) + 1, so a new chunk can get a deleted one's id.
    #[test]
    fn refresh_applies_a_reused_id_with_its_new_vector() {
        let dir = Scratch::new("refresh-reuse");
        let (conn, writer, mut v) = reader_and_writer(&dir);
        let max: i64 = writer
            .query_row("SELECT max(id) FROM chunks", [], |r| r.get(0))
            .unwrap();
        remove(&writer, Path::new("/a.md")).unwrap();
        assert_eq!(add_file(&writer, "/d.md", &[26, 27, 28]).last(), Some(&max));
        assert_caught_up(&conn, &mut v);
    }

    #[test]
    fn refresh_reloads_in_full_once_the_log_is_pruned_past_it() {
        let dir = Scratch::new("refresh-pruned");
        let (conn, writer, mut v) = reader_and_writer(&dir);
        add_file(&writer, "/e.md", &[28]);
        writer.execute("DELETE FROM chunk_log", []).unwrap();
        assert!(!v.catch_up(&conn).unwrap());
        v.refresh(&conn).unwrap();
        assert_eq!(contents(&v), contents(&Vectors::load(&conn).unwrap()));
    }

    #[test]
    fn refresh_reloads_in_full_when_most_of_the_index_changed() {
        let dir = Scratch::new("refresh-most");
        let (conn, writer, mut v) = reader_and_writer(&dir);
        remove(&writer, Path::new("/base.md")).unwrap();
        assert!(!v.catch_up(&conn).unwrap());
    }
}
