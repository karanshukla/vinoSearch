//! Every chunk's embedding in memory, quantized, and kept in step with
//! the database through its change log.

use super::Kind;
use crate::ml::embed::DIM;
use anyhow::Result;
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use std::collections::{HashMap, HashSet};
use std::time::Duration;

/// Every chunk's embedding, held as int8 with a per-vector scale: a quarter
/// of the memory, and a quarter of the bytes each query reads, which is what
/// bounds brute-force search. On a 113k-chunk index the top result scored at
/// most 0.001 below f32's (mean 0.00001), and 97% of the top 40 matched
/// (2026-10-18).
pub struct Vectors {
    pub(super) ids: Vec<i64>,
    pub(super) data: Vec<i8>,
    pub(super) scales: Vec<f32>,
    pub(super) kinds: Vec<Kind>,
    /// Where each id is in `ids`, for removing it.
    pub(super) pos: HashMap<i64, usize>,
    /// Database state when loaded, to notice the index changing.
    stamp: (i64, u64),
    /// The last `chunk_log` entry these vectors include.
    seq: i64,
    /// Chunks that had no row in `chunk_vectors` when these were loaded.
    unstored: Vec<i64>,
}

/// Chunks `store_some` writes at once, as a query can be waiting behind it:
/// about 60 ms in the VM, seconds when SQLite checkpoints on its slow disk
/// (2026-12-23).
const STORE_BATCH: usize = 500;

/// Changes when anything is written: `data_version` for other connections'
/// commits, `total_changes` for this one's. Both are O(1); counting chunks
/// scanned the whole table on every query.
fn stamp(conn: &Connection) -> Result<(i64, u64)> {
    let version = conn.query_row("PRAGMA data_version", [], |r| r.get(0))?;
    Ok((version, conn.total_changes()))
}

/// The newest `chunk_log` seq ever assigned (0 for none), from
/// sqlite_sequence so it survives the log being pruned empty.
fn log_end(conn: &Connection) -> Result<i64> {
    Ok(conn
        .query_row(
            "SELECT seq FROM sqlite_sequence WHERE name = 'chunk_log'",
            [],
            |r| r.get(0),
        )
        .optional()?
        .unwrap_or(0))
}

impl Vectors {
    fn empty() -> Self {
        Self {
            ids: Vec::new(),
            data: Vec::new(),
            scales: Vec::new(),
            kinds: Vec::new(),
            pos: HashMap::new(),
            stamp: (0, 0),
            seq: 0,
            unstored: Vec::new(),
        }
    }

    /// Append one chunk's embedding, if the blob is a DIM-long f32 vector.
    fn push(&mut self, id: i64, blob: &[u8], kind: Kind) {
        if let Some((q, scale)) = quantize_blob(blob) {
            self.push_quantized(id, &q, scale, kind);
        }
    }

    fn push_quantized(&mut self, id: i64, q: &[i8; DIM], scale: f32, kind: Kind) {
        self.pos.insert(id, self.ids.len());
        self.ids.push(id);
        self.data.extend_from_slice(q);
        self.scales.push(scale);
        self.kinds.push(kind);
    }

    /// Drop `id` by moving the last vector into its slot.
    fn remove(&mut self, id: i64) {
        let Some(p) = self.pos.remove(&id) else {
            return;
        };
        let last = self.ids.len() - 1;
        if p != last {
            self.data.copy_within(last * DIM..(last + 1) * DIM, p * DIM);
            self.ids[p] = self.ids[last];
            self.scales[p] = self.scales[last];
            self.kinds[p] = self.kinds[last];
            self.pos.insert(self.ids[p], p);
        }
        self.ids.truncate(last);
        self.data.truncate(last * DIM);
        self.scales.truncate(last);
        self.kinds.truncate(last);
    }

    /// Every chunk's vector, read in one transaction so the log position
    /// matches the rows read. They come from `chunk_vectors`, a quarter of
    /// the bytes of `chunks`' own embeddings and none of its text. A chunk
    /// with no row there, from before the table or written by an older
    /// build, is read from `chunks` and left for `store_some` (pinned by
    /// `index::tests::an_index_from_before_the_vector_table_loads_and_is_filled_once`).
    pub fn load(conn: &Connection) -> Result<Self> {
        let tx = conn.unchecked_transaction()?;
        let n: i64 = tx.query_row("SELECT count(*) FROM chunks", [], |r| r.get(0))?;
        let n = n as usize;
        let mut out = Self {
            ids: Vec::with_capacity(n),
            data: Vec::with_capacity(n * DIM),
            scales: Vec::with_capacity(n),
            kinds: Vec::with_capacity(n),
            pos: HashMap::with_capacity(n),
            stamp: stamp(&tx)?,
            seq: log_end(&tx)?,
            unstored: Vec::new(),
        };
        let mut stored = 0;
        let mut stmt = tx.prepare("SELECT id, kind, scale, q FROM chunk_vectors")?;
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            stored += 1;
            if let Some(q) = from_bytes(row.get_ref(3)?.as_blob()?) {
                out.push_quantized(row.get(0)?, &q, row.get(2)?, Kind::from_db(row.get(1)?));
            }
        }
        if stored < n {
            let mut stmt = tx.prepare(
                "SELECT id, embedding, kind FROM chunks
                 WHERE id IN (SELECT id FROM chunks EXCEPT SELECT id FROM chunk_vectors)",
            )?;
            let mut rows = stmt.query([])?;
            while let Some(row) = rows.next()? {
                let id = row.get(0)?;
                out.unstored.push(id);
                if let rusqlite::types::ValueRef::Blob(blob) = row.get_ref(1)? {
                    out.push(id, blob, Kind::from_db(row.get(2)?));
                }
            }
        }
        Ok(out)
    }

    pub fn has_unstored(&self) -> bool {
        !self.unstored.is_empty()
    }

    /// Gives the next `STORE_BATCH` chunks without a row in `chunk_vectors`
    /// one, for the next load, from what `chunks` has by now: an id can be
    /// another chunk's since these were loaded (pinned by
    /// `index::tests::a_chunk_replaced_since_the_load_is_stored_as_it_is_now`).
    /// Doesn't wait for another connection's write; on an error the rest are
    /// left for the next load to find.
    pub fn store_some(&mut self, conn: &Connection) -> Result<()> {
        let rest = self
            .unstored
            .split_off(self.unstored.len().min(STORE_BATCH));
        let batch = std::mem::take(&mut self.unstored);
        conn.busy_timeout(Duration::ZERO)?;
        let tx = Transaction::new_unchecked(conn, TransactionBehavior::Immediate);
        conn.busy_timeout(super::schema::BUSY_WAIT)?;
        let tx = tx?;
        for (id, embedding, kind) in current_rows(&tx, &batch)? {
            insert(&tx, id, kind, &embedding)?;
        }
        tx.commit()?;
        self.unstored = rest;
        Ok(())
    }

    /// Catch up with the index if it changed since loading: only the chunks
    /// inserted or deleted since, from `chunk_log`. A full reload when the
    /// log no longer reaches back far enough, or when most of the index
    /// changed; the old copy is dropped first, so a reload never holds two.
    pub fn refresh(&mut self, conn: &Connection) -> Result<()> {
        if stamp(conn)? == self.stamp {
            return Ok(());
        }
        if !self.catch_up(conn)? {
            *self = Self::empty();
            *self = Self::load(conn)?;
        }
        Ok(())
    }

    /// Ok(false) when a full reload is needed instead: the log was pruned
    /// past these vectors, or the database is from before the log, or rebuilt
    /// (pinned by `index::tests::refresh_reloads_in_full_once_the_log_is_pruned_past_it`),
    /// or most of the index changed (pinned by
    /// `index::tests::refresh_reloads_in_full_when_most_of_the_index_changed`).
    pub(super) fn catch_up(&mut self, conn: &Connection) -> Result<bool> {
        let tx = conn.unchecked_transaction()?;
        let end = log_end(&tx)?;
        if end == self.seq {
            self.stamp = stamp(&tx)?;
            return Ok(true);
        }
        let first: Option<i64> = tx.query_row(
            "SELECT min(seq) FROM chunk_log WHERE seq > ?1",
            [self.seq],
            |r| r.get(0),
        )?;
        let pruned_past_us = end < self.seq || first != Some(self.seq + 1);
        if pruned_past_us {
            return Ok(false);
        }
        let touched: HashSet<i64> = {
            let mut stmt = tx.prepare("SELECT chunk_id FROM chunk_log WHERE seq > ?1")?;
            stmt.query_map([self.seq], |r| r.get(0))?
                .collect::<rusqlite::Result<_>>()?
        };
        if touched.len() > self.ids.len() / 2 {
            return Ok(false);
        }
        for id in &touched {
            self.remove(*id);
        }
        let added = current_rows(&tx, &touched)?;
        self.reserve_exact(added.len());
        for (id, blob, kind) in &added {
            self.push(*id, blob, *kind);
        }
        self.seq = end;
        self.stamp = stamp(&tx)?;
        Ok(true)
    }

    /// Room for `n` more, exactly, so a few new chunks don't double a 100 MB
    /// buffer.
    fn reserve_exact(&mut self, n: usize) {
        self.ids.reserve_exact(n);
        self.scales.reserve_exact(n);
        self.kinds.reserve_exact(n);
        self.data.reserve_exact(n * DIM);
    }

    pub fn len(&self) -> usize {
        self.ids.len()
    }
}

/// The rows of the chunks `touched` that are there now, whatever happened to
/// them in between (pinned by
/// `index::tests::refresh_applies_a_reused_id_with_its_new_vector`).
fn current_rows<'a>(
    tx: &Connection,
    touched: impl IntoIterator<Item = &'a i64>,
) -> Result<Vec<(i64, Vec<u8>, Kind)>> {
    let mut stmt = tx.prepare("SELECT embedding, kind FROM chunks WHERE id = ?1")?;
    let mut rows_now = Vec::new();
    for id in touched {
        let mut rows = stmt.query([id])?;
        if let Some(row) = rows.next()? {
            rows_now.push((*id, row.get::<_, Vec<u8>>(0)?, Kind::from_db(row.get(1)?)));
        }
    }
    Ok(rows_now)
}

/// Chunk `id`'s row in `chunk_vectors`, from its embedding as `chunks` has
/// it. One that isn't DIM long gets an empty `q`, so loading doesn't look for
/// it in `chunks` every time.
pub(super) fn insert(tx: &Connection, id: i64, kind: Kind, embedding: &[u8]) -> Result<()> {
    let (q, scale) = match quantize_blob(embedding) {
        Some((q, scale)) => (q.map(i8::cast_unsigned).to_vec(), scale),
        None => (Vec::new(), 0.0),
    };
    tx.prepare_cached(
        "INSERT OR REPLACE INTO chunk_vectors (id, kind, scale, q) VALUES (?1, ?2, ?3, ?4)",
    )?
    .execute(params![id, kind as i64, scale, q])?;
    Ok(())
}

fn from_bytes(q: &[u8]) -> Option<[i8; DIM]> {
    let q: &[u8; DIM] = q.try_into().ok()?;
    Some(q.map(u8::cast_signed))
}

/// None unless the blob is a DIM-long f32 vector.
fn quantize_blob(blob: &[u8]) -> Option<([i8; DIM], f32)> {
    if blob.len() != DIM * 4 {
        return None;
    }
    let mut v = [0f32; DIM];
    for (x, c) in v.iter_mut().zip(blob.as_chunks::<4>().0) {
        *x = f32::from_le_bytes(*c);
    }
    Some(quantize(&v))
}

/// Symmetric int8: `v ≈ q * scale`, with the largest component at ±127.
pub(super) fn quantize(v: &[f32; DIM]) -> ([i8; DIM], f32) {
    let max = v.iter().fold(0f32, |m, x| m.max(x.abs()));
    if max == 0.0 {
        return ([0; DIM], 0.0);
    }
    let scale = max / 127.0;
    (std::array::from_fn(|i| (v[i] / scale).round() as i8), scale)
}

/// Lanes summed independently, so the compiler can use SIMD.
const LANES: usize = 16;

pub(super) fn dot(a: &[i8; DIM], b: &[i8; DIM]) -> i32 {
    let mut acc = [0i32; LANES];
    for (x, y) in a
        .as_chunks::<LANES>()
        .0
        .iter()
        .zip(b.as_chunks::<LANES>().0)
    {
        for i in 0..LANES {
            acc[i] += i32::from(x[i]) * i32::from(y[i]);
        }
    }
    acc.iter().sum()
}
