use std::path::{Path, PathBuf};

use rusqlite::Connection;

use crate::probe::EntryKind;
use crate::thumbnail::ThumbKey;

/// One cached file entry.
#[derive(Debug, Clone, PartialEq)]
pub struct CachedFile {
    pub path: String,
    pub size: u64,
    /// Modification time in milliseconds since the Unix epoch.
    pub mtime: i64,
    pub content_hash: Option<String>,
    pub duration: f64,
    pub kind: EntryKind,
    pub flags: u32,
    /// Chromaprint-style audio fingerprint (one 32-bit word per second).
    pub audio_fingerprint: Option<Vec<u32>>,
    /// Visual fingerprint algorithm id (see `fingerprint` constants).
    pub fp_algorithm: u32,
    /// Visual fingerprint pipeline version.
    pub fp_version: u32,
    /// Number of sampled positions the cached frames were keyed by.
    pub thumbnail_count: u32,
    /// Width of the first real video stream, when known.
    pub width: Option<u32>,
    /// Height of the first real video stream, when known.
    pub height: Option<u32>,
    /// Container bitrate in bits per second.
    pub bitrate: Option<u64>,
    /// Codec name of the first real video stream (e.g. "h264").
    pub codec: Option<String>,
    /// Frames per second of the first real video stream.
    pub fps: Option<f64>,
    /// Capture time from EXIF or the container, in milliseconds since the
    /// Unix epoch.
    pub captured_millis: Option<i64>,
    /// Stable file identity on disk (device:inode, or volume:file index), for
    /// reusing the cache across renames.
    pub identity: Option<String>,
    /// True when the file was last checked on disk and was gone (tombstone).
    pub missing: bool,
}

impl CachedFile {
    /// True when the cached fingerprint can be reused for these settings.
    pub fn is_compatible(
        &self,
        algorithm: u32,
        version: u32,
        thumbnail_count: usize,
    ) -> bool {
        self.fp_algorithm == algorithm
            && self.fp_version == version
            && self.thumbnail_count == thumbnail_count as u32
    }
}

/// Cached PDQ identity of one file, kept apart from the gray `files` row so
/// the two fingerprint pipelines never clobber each other.
#[derive(Debug, Clone, PartialEq)]
pub struct PdqFileState {
    pub path: String,
    pub size: u64,
    /// Modification time in milliseconds since the Unix epoch.
    pub mtime: i64,
    pub content_hash: Option<String>,
    pub duration: f64,
    pub algorithm: u32,
    pub version: u32,
    pub thumbnail_count: u32,
}

/// Cached music metadata and audio fingerprint of one file, keyed by path.
#[derive(Debug, Clone, PartialEq)]
pub struct MusicFileState {
    pub path: String,
    pub size: u64,
    /// Modification time in milliseconds since the Unix epoch.
    pub mtime: i64,
    pub content_hash: Option<String>,
    pub duration: f64,
    /// Raw lowercase ffprobe tags.
    pub tags: std::collections::BTreeMap<String, String>,
    /// Chromaprint-style audio fingerprint, when content comparison ran.
    pub audio_fingerprint: Option<Vec<u32>>,
}

/// One cached sampled frame.
#[derive(Debug, Clone, PartialEq)]
pub struct CachedSample {
    /// Sample position (fraction of duration), the cache key alongside the path.
    pub position: f64,
    /// 32x32 gray frame (1024 bytes).
    pub gray: Vec<u8>,
    pub phash: u64,
}

/// One cached decoded thumbnail frame.
#[derive(Debug, Clone, PartialEq)]
pub struct CachedThumbnail {
    pub width: u32,
    pub height: u32,
    /// RGBA pixels, `width * height * 4` bytes.
    pub rgba: Vec<u8>,
}

/// What to do with a file that is already (or not yet) in the cache.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CacheDecision {
    /// Size and mtime are unchanged: reuse the analysis as-is.
    Reuse,
    /// Only the timestamps changed and the content hash still matches: keep the
    /// analysis, refresh the stored timestamps.
    KeepAnalysis,
    /// New file, or the content changed: probe and sample again.
    Resample,
}

/// Outcome of [`Cache::mark_missing`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct MissingReport {
    /// Rows tombstoned because their path is gone.
    pub marked: usize,
    /// Rows whose path exists and whose tombstone was cleared.
    pub restored: usize,
    /// Rows left untouched because the path could not be checked.
    pub unreachable: usize,
}

/// Cache validation order: size first (cheap), then mtime, then content hash.
pub fn decide(
    cached: Option<&CachedFile>,
    size: u64,
    mtime: i64,
    current_hash: impl FnOnce() -> Option<String>,
) -> CacheDecision {
    decide_identity(
        cached.map(|entry| (entry.size, entry.mtime, entry.content_hash.as_deref())),
        size,
        mtime,
        current_hash,
    )
}

/// [`decide`] over raw identity fields, for cache rows with their own type
/// (PDQ, music) that still follow the same size/mtime/hash validation order.
pub(crate) fn decide_identity(
    cached: Option<(u64, i64, Option<&str>)>,
    size: u64,
    mtime: i64,
    current_hash: impl FnOnce() -> Option<String>,
) -> CacheDecision {
    let Some((cached_size, cached_mtime, cached_hash)) = cached else {
        return CacheDecision::Resample;
    };
    if cached_size != size {
        return CacheDecision::Resample;
    }
    if cached_mtime == mtime {
        return CacheDecision::Reuse;
    }
    match cached_hash {
        Some(stored) if current_hash().as_deref() == Some(stored) => CacheDecision::KeepAnalysis,
        _ => CacheDecision::Resample,
    }
}

const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS meta(
    key TEXT PRIMARY KEY,
    value INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS files(
    path TEXT PRIMARY KEY,
    size INTEGER NOT NULL,
    mtime INTEGER NOT NULL,
    content_hash TEXT,
    duration REAL NOT NULL DEFAULT 0,
    kind INTEGER NOT NULL DEFAULT 0,
    flags INTEGER NOT NULL DEFAULT 0,
    audio_fp BLOB,
    fp_algorithm INTEGER NOT NULL DEFAULT 0,
    fp_version INTEGER NOT NULL DEFAULT 0,
    thumbnail_count INTEGER NOT NULL DEFAULT 0,
    width INTEGER,
    height INTEGER,
    bitrate INTEGER,
    codec TEXT,
    fps REAL,
    captured_millis INTEGER,
    identity TEXT,
    missing INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX IF NOT EXISTS files_by_size ON files(size);
CREATE INDEX IF NOT EXISTS files_by_hash ON files(content_hash);
CREATE TABLE IF NOT EXISTS samples(
    path TEXT NOT NULL,
    position REAL NOT NULL,
    gray BLOB NOT NULL,
    phash INTEGER NOT NULL,
    PRIMARY KEY(path, position)
);
CREATE TABLE IF NOT EXISTS ignored_pairs(
    path_a TEXT NOT NULL,
    path_b TEXT NOT NULL,
    PRIMARY KEY(path_a, path_b)
);
CREATE TABLE IF NOT EXISTS ignored_groups(
    paths TEXT PRIMARY KEY
);
CREATE TABLE IF NOT EXISTS pdq_samples(
    path TEXT NOT NULL,
    position REAL NOT NULL,
    rotation INTEGER NOT NULL DEFAULT 0,
    hash BLOB NOT NULL,
    PRIMARY KEY(path, position, rotation)
);
CREATE TABLE IF NOT EXISTS pdq_files(
    path TEXT PRIMARY KEY,
    size INTEGER NOT NULL,
    mtime INTEGER NOT NULL,
    content_hash TEXT,
    duration REAL NOT NULL DEFAULT 0,
    algorithm INTEGER NOT NULL DEFAULT 0,
    version INTEGER NOT NULL DEFAULT 0,
    thumbnail_count INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE IF NOT EXISTS music_files(
    path TEXT PRIMARY KEY,
    size INTEGER NOT NULL,
    mtime INTEGER NOT NULL,
    content_hash TEXT,
    duration REAL NOT NULL DEFAULT 0,
    tags TEXT,
    audio_fp BLOB
);
CREATE TABLE IF NOT EXISTS thumbnails(
    path TEXT NOT NULL,
    mtime INTEGER NOT NULL,
    size INTEGER NOT NULL,
    at_seconds REAL NOT NULL,
    width INTEGER NOT NULL,
    height INTEGER NOT NULL,
    rgba BLOB NOT NULL,
    PRIMARY KEY(path, mtime, size, at_seconds)
);
CREATE TABLE IF NOT EXISTS ai_embeddings(
    path TEXT NOT NULL,
    model_id TEXT NOT NULL,
    size INTEGER NOT NULL,
    mtime INTEGER NOT NULL,
    position REAL NOT NULL,
    embedding BLOB NOT NULL,
    PRIMARY KEY(path, model_id, position)
);
"#;

const FILE_COLUMNS: &str = "path, size, mtime, content_hash, duration, kind, flags, audio_fp, fp_algorithm, fp_version, thumbnail_count, width, height, bitrate, codec, fps, captured_millis, identity, missing";

fn encode_words(words: &[u32]) -> Vec<u8> {
    words.iter().flat_map(|word| word.to_le_bytes()).collect()
}

fn decode_words(bytes: &[u8]) -> Vec<u32> {
    bytes
        .chunks_exact(4)
        .map(|chunk| u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]))
        .collect()
}

fn encode_pdq_hash(hash: &[u64; 4]) -> Vec<u8> {
    hash.iter().flat_map(|word| word.to_le_bytes()).collect()
}

fn decode_pdq_hash(bytes: &[u8]) -> [u64; 4] {
    let mut hash = [0u64; 4];
    for (i, chunk) in bytes.chunks_exact(8).take(4).enumerate() {
        hash[i] = u64::from_le_bytes(chunk.try_into().expect("8-byte chunk"));
    }
    hash
}

fn encode_embedding(embedding: &[i8]) -> Vec<u8> {
    embedding.iter().map(|&value| value as u8).collect()
}

fn decode_embedding(bytes: &[u8]) -> Vec<i8> {
    bytes.iter().map(|&value| value as i8).collect()
}

/// Thumbnail keys carry milliseconds, the schema stores seconds.
fn thumb_seconds(key: &ThumbKey) -> f64 {
    key.at_seconds_millis as f64 / 1000.0
}

fn row_to_file(row: &rusqlite::Row<'_>) -> rusqlite::Result<CachedFile> {
    Ok(CachedFile {
        path: row.get(0)?,
        size: row.get::<_, i64>(1)? as u64,
        mtime: row.get(2)?,
        content_hash: row.get(3)?,
        duration: row.get(4)?,
        kind: EntryKind::from_i64(row.get(5)?),
        flags: row.get::<_, i64>(6)? as u32,
        audio_fingerprint: row
            .get::<_, Option<Vec<u8>>>(7)?
            .map(|bytes| decode_words(&bytes)),
        fp_algorithm: row.get::<_, i64>(8)? as u32,
        fp_version: row.get::<_, i64>(9)? as u32,
        thumbnail_count: row.get::<_, i64>(10)? as u32,
        width: row.get::<_, Option<i64>>(11)?.map(|value| value as u32),
        height: row.get::<_, Option<i64>>(12)?.map(|value| value as u32),
        bitrate: row.get::<_, Option<i64>>(13)?.map(|value| value as u64),
        codec: row.get(14)?,
        fps: row.get(15)?,
        captured_millis: row.get(16)?,
        identity: row.get(17)?,
        missing: row.get::<_, i64>(18)? != 0,
    })
}

fn row_to_pdq_file(row: &rusqlite::Row<'_>) -> rusqlite::Result<PdqFileState> {
    Ok(PdqFileState {
        path: row.get(0)?,
        size: row.get::<_, i64>(1)? as u64,
        mtime: row.get(2)?,
        content_hash: row.get(3)?,
        duration: row.get(4)?,
        algorithm: row.get::<_, i64>(5)? as u32,
        version: row.get::<_, i64>(6)? as u32,
        thumbnail_count: row.get::<_, i64>(7)? as u32,
    })
}

/// Tags are stored as one JSON object so unknown keys survive untouched.
fn encode_tags(tags: &std::collections::BTreeMap<String, String>) -> String {
    serde_json::to_string(tags).unwrap_or_else(|_| "{}".to_string())
}

fn decode_tags(text: Option<String>) -> std::collections::BTreeMap<String, String> {
    text.and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default()
}

fn row_to_music_file(row: &rusqlite::Row<'_>) -> rusqlite::Result<MusicFileState> {
    Ok(MusicFileState {
        path: row.get(0)?,
        size: row.get::<_, i64>(1)? as u64,
        mtime: row.get(2)?,
        content_hash: row.get(3)?,
        duration: row.get(4)?,
        tags: decode_tags(row.get(5)?),
        audio_fingerprint: row
            .get::<_, Option<Vec<u8>>>(6)?
            .map(|bytes| decode_words(&bytes)),
    })
}

fn has_column(conn: &Connection, table: &str, column: &str) -> rusqlite::Result<bool> {
    let mut stmt = conn.prepare(&format!("PRAGMA table_info({table})"))?;
    let mut rows = stmt.query([])?;
    while let Some(row) = rows.next()? {
        let name: String = row.get(1)?;
        if name == column {
            return Ok(true);
        }
    }
    Ok(false)
}

/// SQLite-backed fingerprint cache (files + samples).
pub struct Cache {
    conn: Connection,
    path: PathBuf,
}

impl Cache {
    pub fn open(path: &Path) -> rusqlite::Result<Self> {
        let conn = Connection::open(path)?;
        // Several scan workers write through their own connections: wait for
        // the write lock instead of failing with SQLITE_BUSY.
        conn.execute_batch("PRAGMA busy_timeout=5000;")?;
        let _: String = conn.query_row("PRAGMA journal_mode=WAL", [], |row| row.get(0))?;
        conn.execute_batch(SCHEMA)?;
        // Migrations for databases created by older versions.
        for (column, declaration) in [
            ("audio_fp", "BLOB"),
            ("fp_algorithm", "INTEGER NOT NULL DEFAULT 0"),
            ("fp_version", "INTEGER NOT NULL DEFAULT 0"),
            ("thumbnail_count", "INTEGER NOT NULL DEFAULT 0"),
            ("width", "INTEGER"),
            ("height", "INTEGER"),
            ("bitrate", "INTEGER"),
            ("codec", "TEXT"),
            ("fps", "REAL"),
            ("captured_millis", "INTEGER"),
            ("identity", "TEXT"),
            ("missing", "INTEGER NOT NULL DEFAULT 0"),
        ] {
            if !has_column(&conn, "files", column)? {
                conn.execute(
                    &format!("ALTER TABLE files ADD COLUMN {column} {declaration}"),
                    [],
                )?;
            }
        }
        // Indexed only after the migration: an old `files` table lacks the
        // column while the schema batch runs.
        conn.execute_batch("CREATE INDEX IF NOT EXISTS files_by_identity ON files(identity)")?;
        // `pdq_samples` gained a rotation column: rebuild the table once,
        // keeping every old hash at rotation 0.
        if !has_column(&conn, "pdq_samples", "rotation")? {
            conn.execute_batch(
                "BEGIN;
                 DROP TABLE IF EXISTS pdq_samples_new;
                 CREATE TABLE pdq_samples_new(
                     path TEXT NOT NULL,
                     position REAL NOT NULL,
                     rotation INTEGER NOT NULL DEFAULT 0,
                     hash BLOB NOT NULL,
                     PRIMARY KEY(path, position, rotation)
                 );
                 INSERT INTO pdq_samples_new(path, position, rotation, hash)
                     SELECT path, position, 0, hash FROM pdq_samples;
                 DROP TABLE pdq_samples;
                 ALTER TABLE pdq_samples_new RENAME TO pdq_samples;
                 COMMIT;",
            )?;
        }
        Ok(Self {
            conn,
            path: path.to_path_buf(),
        })
    }

    /// Database file this cache is connected to, for opening worker connections.
    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn get_file(&self, path: &str) -> rusqlite::Result<Option<CachedFile>> {
        self.conn
            .query_row(
                &format!("SELECT {FILE_COLUMNS} FROM files WHERE path = ?1"),
                [path],
                row_to_file,
            )
            .map(Some)
            .or_else(|err| match err {
                rusqlite::Error::QueryReturnedNoRows => Ok(None),
                other => Err(other),
            })
    }

    /// Every cached file ordered by path, at most `limit` rows.
    pub fn list_files(&self, limit: Option<usize>) -> rusqlite::Result<Vec<CachedFile>> {
        let limit = limit.map_or(-1, |limit| limit as i64);
        let mut stmt = self
            .conn
            .prepare(&format!("SELECT {FILE_COLUMNS} FROM files ORDER BY path LIMIT ?1"))?;
        let rows = stmt.query_map([limit], row_to_file)?;
        rows.collect()
    }

    /// Cached files whose path contains `needle`, ordered by path.
    pub fn search_files(&self, needle: &str) -> rusqlite::Result<Vec<CachedFile>> {
        let mut stmt = self.conn.prepare(&format!(
            "SELECT {FILE_COLUMNS} FROM files WHERE instr(path, ?1) > 0 ORDER BY path"
        ))?;
        let rows = stmt.query_map([needle], row_to_file)?;
        rows.collect()
    }

    pub fn upsert_file(&self, entry: &CachedFile) -> rusqlite::Result<()> {
        self.conn.execute(
            "INSERT INTO files(path, size, mtime, content_hash, duration, kind, flags, audio_fp, fp_algorithm, fp_version, thumbnail_count, width, height, bitrate, codec, fps, captured_millis, identity, missing)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, 0)
             ON CONFLICT(path) DO UPDATE SET
               size = excluded.size,
               mtime = excluded.mtime,
               content_hash = excluded.content_hash,
               duration = excluded.duration,
               kind = excluded.kind,
               flags = excluded.flags,
               audio_fp = excluded.audio_fp,
               fp_algorithm = excluded.fp_algorithm,
               fp_version = excluded.fp_version,
               thumbnail_count = excluded.thumbnail_count,
               width = excluded.width,
               height = excluded.height,
               bitrate = excluded.bitrate,
               codec = excluded.codec,
               fps = excluded.fps,
               captured_millis = excluded.captured_millis,
               identity = excluded.identity,
               missing = 0",
            rusqlite::params![
                entry.path,
                entry.size as i64,
                entry.mtime,
                entry.content_hash,
                entry.duration,
                entry.kind.as_i64(),
                entry.flags,
                entry.audio_fingerprint.as_deref().map(encode_words),
                entry.fp_algorithm,
                entry.fp_version,
                entry.thumbnail_count,
                entry.width.map(|value| value as i64),
                entry.height.map(|value| value as i64),
                entry.bitrate.map(|value| value as i64),
                entry.codec,
                entry.fps,
                entry.captured_millis,
                entry.identity,
            ],
        )?;
        Ok(())
    }

    /// First cached entry with this file identity: a row whose path still
    /// exists is preferred (another hard link may share the identity), else
    /// the first by path.
    pub fn get_file_by_identity(&self, identity: &str) -> rusqlite::Result<Option<CachedFile>> {
        let mut stmt = self.conn.prepare(&format!(
            "SELECT {FILE_COLUMNS} FROM files WHERE identity = ?1 ORDER BY path"
        ))?;
        let rows = stmt.query_map([identity], row_to_file)?;
        let mut first = None;
        for row in rows {
            let entry = row?;
            if Path::new(&entry.path).exists() {
                return Ok(Some(entry));
            }
            if first.is_none() {
                first = Some(entry);
            }
        }
        Ok(first)
    }

    /// Stores just the file identity of a path (backfill for cache hits).
    pub fn set_identity(&self, path: &str, identity: &str) -> rusqlite::Result<()> {
        self.conn.execute(
            "UPDATE files SET identity = ?2 WHERE path = ?1",
            rusqlite::params![path, identity],
        )?;
        Ok(())
    }

    /// Sets or clears the tombstone of one path.
    fn set_missing(&self, path: &str, missing: bool) -> rusqlite::Result<()> {
        self.conn.execute(
            "UPDATE files SET missing = ?2 WHERE path = ?1",
            rusqlite::params![path, missing as i64],
        )?;
        Ok(())
    }

    /// Clears the tombstone of one path: the file was seen again on disk.
    pub(crate) fn clear_tombstone(&self, path: &str) -> rusqlite::Result<()> {
        self.set_missing(path, false)
    }

    /// Stores (or clears) just the audio fingerprint of a file.
    pub fn set_audio_fingerprint(&self, path: &str, words: Option<&[u32]>) -> rusqlite::Result<()> {
        self.conn.execute(
            "UPDATE files SET audio_fp = ?2 WHERE path = ?1",
            rusqlite::params![path, words.map(encode_words)],
        )?;
        Ok(())
    }

    /// Refreshes the mtime after a `KeepAnalysis` decision.
    pub fn touch_mtime(&self, path: &str, mtime: i64) -> rusqlite::Result<()> {
        self.conn.execute(
            "UPDATE files SET mtime = ?2 WHERE path = ?1",
            rusqlite::params![path, mtime],
        )?;
        Ok(())
    }

    pub fn delete_file(&self, path: &str) -> rusqlite::Result<()> {
        let tx = self.conn.unchecked_transaction()?;
        tx.execute("DELETE FROM samples WHERE path = ?1", [path])?;
        tx.execute("DELETE FROM pdq_samples WHERE path = ?1", [path])?;
        tx.execute("DELETE FROM pdq_files WHERE path = ?1", [path])?;
        tx.execute("DELETE FROM music_files WHERE path = ?1", [path])?;
        tx.execute("DELETE FROM thumbnails WHERE path = ?1", [path])?;
        tx.execute("DELETE FROM ai_embeddings WHERE path = ?1", [path])?;
        tx.execute("DELETE FROM files WHERE path = ?1", [path])?;
        tx.commit()
    }

    pub fn get_samples(&self, path: &str) -> rusqlite::Result<Vec<CachedSample>> {
        let mut stmt = self.conn.prepare(
            "SELECT position, gray, phash FROM samples WHERE path = ?1 ORDER BY position",
        )?;
        let rows = stmt.query_map([path], |row| {
            Ok(CachedSample {
                position: row.get(0)?,
                gray: row.get(1)?,
                phash: row.get::<_, i64>(2)? as u64,
            })
        })?;
        rows.collect()
    }

    /// Replaces all samples of `path` in one transaction.
    pub fn put_samples(&mut self, path: &str, samples: &[CachedSample]) -> rusqlite::Result<()> {
        let tx = self.conn.transaction()?;
        tx.execute("DELETE FROM samples WHERE path = ?1", [path])?;
        {
            let mut stmt = tx.prepare(
                "INSERT INTO samples(path, position, gray, phash) VALUES (?1, ?2, ?3, ?4)",
            )?;
            for sample in samples {
                stmt.execute(rusqlite::params![
                    path,
                    sample.position,
                    sample.gray,
                    sample.phash as i64
                ])?;
            }
        }
        tx.commit()
    }

    /// Replaces the AI embeddings of `path` for `model_id` in one transaction.
    /// `size`/`mtime` identify the file state the embeddings were computed from.
    pub fn put_ai_embeddings(
        &mut self,
        path: &str,
        model_id: &str,
        size: u64,
        mtime: i64,
        samples: &[(f64, Vec<i8>)],
    ) -> rusqlite::Result<()> {
        let tx = self.conn.transaction()?;
        tx.execute(
            "DELETE FROM ai_embeddings WHERE path = ?1 AND model_id = ?2",
            rusqlite::params![path, model_id],
        )?;
        {
            let mut stmt = tx.prepare(
                "INSERT INTO ai_embeddings(path, model_id, size, mtime, position, embedding) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            )?;
            for (position, embedding) in samples {
                stmt.execute(rusqlite::params![
                    path,
                    model_id,
                    size as i64,
                    mtime,
                    position,
                    encode_embedding(embedding)
                ])?;
            }
        }
        tx.commit()
    }

    /// AI embeddings of `path` for `model_id` at this file state, ordered by
    /// sample position. Rows cached for another size or mtime are not returned.
    pub fn get_ai_embeddings(
        &self,
        path: &str,
        model_id: &str,
        size: u64,
        mtime: i64,
    ) -> rusqlite::Result<Vec<(f64, Vec<i8>)>> {
        let mut stmt = self.conn.prepare(
            "SELECT position, embedding FROM ai_embeddings
             WHERE path = ?1 AND model_id = ?2 AND size = ?3 AND mtime = ?4 ORDER BY position",
        )?;
        let rows = stmt.query_map(
            rusqlite::params![path, model_id, size as i64, mtime],
            |row| {
                let position: f64 = row.get(0)?;
                let bytes: Vec<u8> = row.get(1)?;
                Ok((position, decode_embedding(&bytes)))
            },
        )?;
        rows.collect()
    }

    /// Entries with the same size and content hash (candidates for moved-file relink).
    pub fn find_by_hash(&self, size: u64, content_hash: &str) -> rusqlite::Result<Vec<CachedFile>> {
        let mut stmt = self.conn.prepare(&format!(
            "SELECT {FILE_COLUMNS} FROM files WHERE size = ?1 AND content_hash = ?2"
        ))?;
        let rows = stmt.query_map(rusqlite::params![size as i64, content_hash], row_to_file)?;
        rows.collect()
    }

    /// Re-keys a cached entry (and its samples) from `from` to `to`. The
    /// destination is a live path, so its tombstone is cleared.
    pub fn relink(&mut self, from: &str, to: &str) -> rusqlite::Result<()> {
        let tx = self.conn.transaction()?;
        tx.execute(
            "UPDATE files SET path = ?2, missing = 0 WHERE path = ?1",
            rusqlite::params![from, to],
        )?;
        // Dependent tables may already hold rows for `to` under the same key;
        // move first, keep the destination's rows, then drop the old path.
        for (columns, table) in [
            ("path, position, gray, phash", "samples"),
            ("path, model_id, size, mtime, position, embedding", "ai_embeddings"),
            ("path, position, rotation, hash", "pdq_samples"),
            (
                "path, size, mtime, content_hash, duration, algorithm, version, thumbnail_count",
                "pdq_files",
            ),
            ("path, size, mtime, content_hash, duration, tags, audio_fp", "music_files"),
            ("path, mtime, size, at_seconds, width, height, rgba", "thumbnails"),
        ] {
            let moved = columns.replacen("path", "?2", 1);
            tx.execute(
                &format!(
                    "INSERT OR IGNORE INTO {table}({columns}) SELECT {moved} FROM {table} WHERE path = ?1"
                ),
                rusqlite::params![from, to],
            )?;
            tx.execute(&format!("DELETE FROM {table} WHERE path = ?1"), [from])?;
        }
        tx.commit()
    }

    /// Remembers a pair as "not a duplicate" (order-insensitive).
    pub fn ignore_pair(&self, a: &str, b: &str) -> rusqlite::Result<()> {
        let (a, b) = if a <= b { (a, b) } else { (b, a) };
        self.conn.execute(
            "INSERT OR IGNORE INTO ignored_pairs(path_a, path_b) VALUES (?1, ?2)",
            [a, b],
        )?;
        Ok(())
    }

    pub fn is_pair_ignored(&self, a: &str, b: &str) -> rusqlite::Result<bool> {
        let (a, b) = if a <= b { (a, b) } else { (b, a) };
        let count: i64 = self.conn.query_row(
            "SELECT COUNT(*) FROM ignored_pairs WHERE path_a = ?1 AND path_b = ?2",
            [a, b],
            |row| row.get(0),
        )?;
        Ok(count > 0)
    }

    /// All ignored pairs, each stored in sorted order.
    pub fn ignored_pairs(&self) -> rusqlite::Result<Vec<(String, String)>> {
        let mut stmt = self
            .conn
            .prepare("SELECT path_a, path_b FROM ignored_pairs ORDER BY path_a, path_b")?;
        let rows = stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?;
        rows.collect()
    }

    pub fn clear_ignored_pairs(&self) -> rusqlite::Result<()> {
        self.conn.execute("DELETE FROM ignored_pairs", [])?;
        Ok(())
    }

    /// Remembers a whole group as "not duplicates". Paths are stored sorted,
    /// so any later group that is a subset of this entry is ignored too.
    pub fn ignore_group(&self, paths: &[String]) -> rusqlite::Result<()> {
        let mut paths = paths.to_vec();
        paths.sort();
        let text = serde_json::to_string(&paths).expect("a string list always serializes");
        self.conn.execute(
            "INSERT OR IGNORE INTO ignored_groups(paths) VALUES (?1)",
            [text],
        )?;
        Ok(())
    }

    /// All ignored groups, each stored sorted.
    pub fn ignored_groups(&self) -> rusqlite::Result<Vec<Vec<String>>> {
        let mut stmt = self
            .conn
            .prepare("SELECT paths FROM ignored_groups ORDER BY paths")?;
        let rows = stmt.query_map([], |row| row.get::<_, String>(0))?;
        let mut groups = Vec::new();
        for row in rows {
            let text = row?;
            if let Ok(paths) = serde_json::from_str::<Vec<String>>(&text) {
                groups.push(paths);
            }
        }
        Ok(groups)
    }

    pub fn clear_ignored_groups(&self) -> rusqlite::Result<()> {
        self.conn.execute("DELETE FROM ignored_groups", [])?;
        Ok(())
    }

    /// Deletes ignore entries that mention a file no longer on disk; returns
    /// the number of entries removed.
    pub fn prune_ignored_groups(&self) -> rusqlite::Result<usize> {
        let mut stmt = self.conn.prepare("SELECT paths FROM ignored_groups")?;
        let rows: Vec<String> = stmt
            .query_map([], |row| row.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        drop(stmt);
        let mut removed = 0usize;
        for text in rows {
            let paths: Vec<String> = serde_json::from_str(&text).unwrap_or_default();
            if paths.iter().any(|path| !Path::new(path).exists()) {
                self.conn
                    .execute("DELETE FROM ignored_groups WHERE paths = ?1", [&text])?;
                removed += 1;
            }
        }
        Ok(removed)
    }

    /// Deletes cache entries whose file no longer exists; returns the count.
    pub fn prune_missing(&self) -> rusqlite::Result<usize> {
        let mut stmt = self.conn.prepare("SELECT path FROM files")?;
        let paths: Vec<String> = stmt
            .query_map([], |row| row.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        drop(stmt);

        let tx = self.conn.unchecked_transaction()?;
        let mut removed = 0usize;
        for path in paths {
            if !Path::new(&path).exists() {
                tx.execute("DELETE FROM samples WHERE path = ?1", [&path])?;
                tx.execute("DELETE FROM ai_embeddings WHERE path = ?1", [&path])?;
                tx.execute("DELETE FROM files WHERE path = ?1", [&path])?;
                removed += 1;
            }
        }
        tx.commit()?;
        Ok(removed)
    }

    /// Tombstones rows whose file is gone and clears the tombstone of rows
    /// whose file exists again. A path that cannot be checked (permissions,
    /// network) keeps its flag and counts as unreachable.
    pub fn mark_missing(&self) -> rusqlite::Result<MissingReport> {
        let mut stmt = self.conn.prepare("SELECT path FROM files")?;
        let paths: Vec<String> = stmt
            .query_map([], |row| row.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        drop(stmt);

        let mut report = MissingReport::default();
        for path in paths {
            match std::fs::metadata(&path) {
                Ok(_) => {
                    self.set_missing(&path, false)?;
                    report.restored += 1;
                }
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                    self.set_missing(&path, true)?;
                    report.marked += 1;
                }
                Err(_) => report.unreachable += 1,
            }
        }
        Ok(report)
    }

    /// Clears every tombstone; returns how many rows were restored.
    pub fn clear_missing(&self) -> rusqlite::Result<usize> {
        self.conn
            .execute("UPDATE files SET missing = 0 WHERE missing != 0", [])
    }

    /// Deletes every entry and sample.
    pub fn clear(&self) -> rusqlite::Result<()> {
        let tx = self.conn.unchecked_transaction()?;
        tx.execute("DELETE FROM samples", [])?;
        tx.execute("DELETE FROM pdq_samples", [])?;
        tx.execute("DELETE FROM pdq_files", [])?;
        tx.execute("DELETE FROM music_files", [])?;
        tx.execute("DELETE FROM thumbnails", [])?;
        tx.execute("DELETE FROM ai_embeddings", [])?;
        tx.execute("DELETE FROM files", [])?;
        tx.commit()
    }

    pub fn vacuum(&self) -> rusqlite::Result<()> {
        self.conn.execute("VACUUM", [])?;
        Ok(())
    }

    /// Replaces all PDQ hashes of `path` with rotation-0 hashes.
    pub fn put_pdq_samples(
        &mut self,
        path: &str,
        samples: &[(f64, [u64; 4])],
    ) -> rusqlite::Result<()> {
        let tx = self.conn.transaction()?;
        tx.execute("DELETE FROM pdq_samples WHERE path = ?1", [path])?;
        {
            let mut stmt = tx.prepare(
                "INSERT INTO pdq_samples(path, position, rotation, hash) VALUES (?1, ?2, 0, ?3)",
            )?;
            for (position, hash) in samples {
                stmt.execute(rusqlite::params![path, position, encode_pdq_hash(hash)])?;
            }
        }
        tx.commit()
    }

    /// Rotation-0 hashes of `path`, ordered by position.
    pub fn get_pdq_samples(&self, path: &str) -> rusqlite::Result<Vec<(f64, [u64; 4])>> {
        let mut stmt = self.conn.prepare(
            "SELECT position, hash FROM pdq_samples WHERE path = ?1 AND rotation = 0 ORDER BY position",
        )?;
        let rows = stmt.query_map([path], |row| {
            let position: f64 = row.get(0)?;
            let bytes: Vec<u8> = row.get(1)?;
            Ok((position, decode_pdq_hash(&bytes)))
        })?;
        rows.collect()
    }

    /// Stores one hash for one (position, rotation), replacing that row.
    pub fn put_pdq_sample(
        &self,
        path: &str,
        position: f64,
        rotation: u32,
        hash: [u64; 4],
    ) -> rusqlite::Result<()> {
        self.conn.execute(
            "INSERT INTO pdq_samples(path, position, rotation, hash) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(path, position, rotation) DO UPDATE SET hash = excluded.hash",
            rusqlite::params![path, position, rotation, encode_pdq_hash(&hash)],
        )?;
        Ok(())
    }

    /// Every stored hash as (position, rotation, hash), ordered by position and rotation.
    pub fn get_pdq_samples_rotated(
        &self,
        path: &str,
    ) -> rusqlite::Result<Vec<(f64, u32, [u64; 4])>> {
        let mut stmt = self.conn.prepare(
            "SELECT position, rotation, hash FROM pdq_samples WHERE path = ?1 ORDER BY position, rotation",
        )?;
        let rows = stmt.query_map([path], |row| {
            let position: f64 = row.get(0)?;
            let rotation: u32 = row.get(1)?;
            let bytes: Vec<u8> = row.get(2)?;
            Ok((position, rotation, decode_pdq_hash(&bytes)))
        })?;
        rows.collect()
    }

    /// Cached PDQ identity of `path`, if the PDQ pipeline has seen it.
    pub fn get_pdq_file(&self, path: &str) -> rusqlite::Result<Option<PdqFileState>> {
        self.conn
            .query_row(
                "SELECT path, size, mtime, content_hash, duration, algorithm, version, thumbnail_count
                 FROM pdq_files WHERE path = ?1",
                [path],
                row_to_pdq_file,
            )
            .map(Some)
            .or_else(|err| match err {
                rusqlite::Error::QueryReturnedNoRows => Ok(None),
                other => Err(other),
            })
    }

    /// Stores (or replaces) the PDQ identity of one file.
    pub fn upsert_pdq_file(&self, state: &PdqFileState) -> rusqlite::Result<()> {
        self.conn.execute(
            "INSERT INTO pdq_files(path, size, mtime, content_hash, duration, algorithm, version, thumbnail_count)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
             ON CONFLICT(path) DO UPDATE SET
               size = excluded.size,
               mtime = excluded.mtime,
               content_hash = excluded.content_hash,
               duration = excluded.duration,
               algorithm = excluded.algorithm,
               version = excluded.version,
               thumbnail_count = excluded.thumbnail_count",
            rusqlite::params![
                state.path,
                state.size as i64,
                state.mtime,
                state.content_hash,
                state.duration,
                state.algorithm,
                state.version,
                state.thumbnail_count,
            ],
        )?;
        Ok(())
    }

    /// Cached music state of `path`, if the music mode has seen it.
    pub fn get_music_file(&self, path: &str) -> rusqlite::Result<Option<MusicFileState>> {
        self.conn
            .query_row(
                "SELECT path, size, mtime, content_hash, duration, tags, audio_fp
                 FROM music_files WHERE path = ?1",
                [path],
                row_to_music_file,
            )
            .map(Some)
            .or_else(|err| match err {
                rusqlite::Error::QueryReturnedNoRows => Ok(None),
                other => Err(other),
            })
    }

    /// Stores (or replaces) the music state of one file.
    pub fn upsert_music_file(&self, state: &MusicFileState) -> rusqlite::Result<()> {
        self.conn.execute(
            "INSERT INTO music_files(path, size, mtime, content_hash, duration, tags, audio_fp)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
             ON CONFLICT(path) DO UPDATE SET
               size = excluded.size,
               mtime = excluded.mtime,
               content_hash = excluded.content_hash,
               duration = excluded.duration,
               tags = excluded.tags,
               audio_fp = excluded.audio_fp",
            rusqlite::params![
                state.path,
                state.size as i64,
                state.mtime,
                state.content_hash,
                state.duration,
                encode_tags(&state.tags),
                state.audio_fingerprint.as_deref().map(encode_words),
            ],
        )?;
        Ok(())
    }

    /// Cached thumbnail for exactly this file state and timestamp, if present.
    pub fn get_thumbnail(&self, key: &ThumbKey) -> rusqlite::Result<Option<CachedThumbnail>> {
        self.conn
            .query_row(
                "SELECT width, height, rgba FROM thumbnails
                 WHERE path = ?1 AND mtime = ?2 AND size = ?3 AND at_seconds = ?4",
                rusqlite::params![key.path, key.mtime, key.size as i64, thumb_seconds(key)],
                |row| {
                    Ok(CachedThumbnail {
                        width: row.get::<_, i64>(0)? as u32,
                        height: row.get::<_, i64>(1)? as u32,
                        rgba: row.get(2)?,
                    })
                },
            )
            .map(Some)
            .or_else(|err| match err {
                rusqlite::Error::QueryReturnedNoRows => Ok(None),
                other => Err(other),
            })
    }

    /// Stores a thumbnail under `key`, replacing the row with the same key.
    pub fn put_thumbnail(&self, key: &ThumbKey, thumb: &CachedThumbnail) -> rusqlite::Result<()> {
        self.conn.execute(
            "INSERT INTO thumbnails(path, mtime, size, at_seconds, width, height, rgba)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
             ON CONFLICT(path, mtime, size, at_seconds) DO UPDATE SET
               width = excluded.width,
               height = excluded.height,
               rgba = excluded.rgba",
            rusqlite::params![
                key.path,
                key.mtime,
                key.size as i64,
                thumb_seconds(key),
                thumb.width,
                thumb.height,
                thumb.rgba,
            ],
        )?;
        Ok(())
    }

    /// Deletes thumbnails of vanished files or of files whose mtime/size changed;
    /// returns the number of rows removed. Untracked paths that still exist are kept.
    pub fn prune_thumbnails(&self) -> rusqlite::Result<usize> {
        let mut stmt = self
            .conn
            .prepare("SELECT path, mtime, size FROM thumbnails")?;
        let rows: Vec<(String, i64, i64)> = stmt
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?
            .collect::<rusqlite::Result<_>>()?;
        drop(stmt);

        let tx = self.conn.unchecked_transaction()?;
        let mut removed = 0usize;
        for (path, mtime, size) in rows {
            let stored: Option<(i64, i64)> = tx
                .query_row(
                    "SELECT mtime, size FROM files WHERE path = ?1",
                    [&path],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .map(Some)
                .or_else(|err| match err {
                    rusqlite::Error::QueryReturnedNoRows => Ok(None),
                    other => Err(other),
                })?;
            let stale = !Path::new(&path).exists()
                || stored.is_some_and(|(file_mtime, file_size)| {
                    file_mtime != mtime || file_size != size
                });
            if stale {
                tx.execute(
                    "DELETE FROM thumbnails WHERE path = ?1 AND mtime = ?2 AND size = ?3",
                    rusqlite::params![path, mtime, size],
                )?;
                removed += 1;
            }
        }
        tx.commit()?;
        Ok(removed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_cache() -> (tempfile::TempDir, Cache) {
        let dir = tempfile::tempdir().unwrap();
        let cache = Cache::open(&dir.path().join("cache.db")).unwrap();
        (dir, cache)
    }

    fn file(path: &str, size: u64, mtime: i64, hash: Option<&str>) -> CachedFile {
        CachedFile {
            path: path.to_string(),
            size,
            mtime,
            content_hash: hash.map(str::to_string),
            duration: 10.0,
            kind: EntryKind::Video,
            flags: 0,
            audio_fingerprint: None,
            fp_algorithm: 0,
            fp_version: 0,
            thumbnail_count: 0,
            width: None,
            height: None,
            bitrate: None,
            codec: None,
            fps: None,
            captured_millis: None,
            identity: None,
            missing: false,
        }
    }

    fn sample(position: f64, gray_byte: u8, phash: u64) -> CachedSample {
        CachedSample {
            position,
            gray: vec![gray_byte; 1024],
            phash,
        }
    }

    #[test]
    fn stores_and_loads_audio_fingerprint() {
        let (_dir, cache) = temp_cache();
        let mut entry = file("a.mp4", 10, 1, None);
        entry.audio_fingerprint = Some(vec![0xDEADBEEF, 0, 0x12345678]);
        cache.upsert_file(&entry).unwrap();
        let loaded = cache.get_file("a.mp4").unwrap().unwrap();
        assert_eq!(loaded.audio_fingerprint, Some(vec![0xDEADBEEF, 0, 0x12345678]));

        cache.set_audio_fingerprint("a.mp4", Some(&[7])).unwrap();
        assert_eq!(
            cache.get_file("a.mp4").unwrap().unwrap().audio_fingerprint,
            Some(vec![7])
        );

        cache.set_audio_fingerprint("a.mp4", None).unwrap();
        assert_eq!(cache.get_file("a.mp4").unwrap().unwrap().audio_fingerprint, None);
    }

    #[test]
    fn cache_compatibility_tracks_algorithm_version_and_thumbnails() {
        let entry = CachedFile {
            fp_algorithm: 1,
            fp_version: 2,
            thumbnail_count: 3,
            ..file("a.mp4", 10, 1, None)
        };
        assert!(entry.is_compatible(1, 2, 3));
        assert!(!entry.is_compatible(2, 2, 3), "algorithm change");
        assert!(!entry.is_compatible(1, 3, 3), "version change");
        assert!(!entry.is_compatible(1, 2, 1), "thumbnail count change");
    }

    #[test]
    fn stores_media_attributes() {
        let (_dir, cache) = temp_cache();
        let entry = CachedFile {
            width: Some(1920),
            height: Some(1080),
            bitrate: Some(4_000_000),
            codec: Some("h264".into()),
            fps: Some(29.97),
            captured_millis: Some(1_588_748_889_000),
            ..file("a.mp4", 10, 1, None)
        };
        cache.upsert_file(&entry).unwrap();
        assert_eq!(cache.get_file("a.mp4").unwrap(), Some(entry));
    }

    #[test]
    fn stores_and_loads_file_entries() {
        let (_dir, cache) = temp_cache();
        let entry = file("C:/videos/a.mp4", 1234, 111, Some("abc"));
        cache.upsert_file(&entry).unwrap();
        assert_eq!(cache.get_file("C:/videos/a.mp4").unwrap(), Some(entry));
        assert_eq!(cache.get_file("C:/videos/missing.mp4").unwrap(), None);
    }

    #[test]
    fn upsert_replaces_existing_entry() {
        let (_dir, cache) = temp_cache();
        cache.upsert_file(&file("a.mp4", 10, 1, None)).unwrap();
        cache.upsert_file(&file("a.mp4", 20, 2, Some("h"))).unwrap();
        let loaded = cache.get_file("a.mp4").unwrap().unwrap();
        assert_eq!(loaded.size, 20);
        assert_eq!(loaded.mtime, 2);
        assert_eq!(loaded.content_hash.as_deref(), Some("h"));
    }

    #[test]
    fn stores_samples_per_file() {
        let (_dir, mut cache) = temp_cache();
        cache
            .put_samples("a.mp4", &[sample(0.5, 7, 42), sample(0.25, 3, 9)])
            .unwrap();
        let samples = cache.get_samples("a.mp4").unwrap();
        assert_eq!(samples, vec![sample(0.25, 3, 9), sample(0.5, 7, 42)]);
        assert!(cache.get_samples("b.mp4").unwrap().is_empty());
    }

    #[test]
    fn put_samples_replaces_previous_set() {
        let (_dir, mut cache) = temp_cache();
        cache.put_samples("a.mp4", &[sample(0.5, 7, 42)]).unwrap();
        cache.put_samples("a.mp4", &[sample(0.5, 8, 43)]).unwrap();
        assert_eq!(cache.get_samples("a.mp4").unwrap(), vec![sample(0.5, 8, 43)]);
    }

    #[test]
    fn deleting_a_file_deletes_its_samples() {
        let (_dir, mut cache) = temp_cache();
        cache.upsert_file(&file("a.mp4", 1, 1, None)).unwrap();
        cache.put_samples("a.mp4", &[sample(0.5, 7, 42)]).unwrap();
        cache.delete_file("a.mp4").unwrap();
        assert_eq!(cache.get_file("a.mp4").unwrap(), None);
        assert!(cache.get_samples("a.mp4").unwrap().is_empty());
    }

    #[test]
    fn finds_entries_by_size_and_hash() {
        let (_dir, cache) = temp_cache();
        cache.upsert_file(&file("a.mp4", 10, 1, Some("h1"))).unwrap();
        cache.upsert_file(&file("b.mp4", 10, 1, Some("h1"))).unwrap();
        cache.upsert_file(&file("c.mp4", 10, 1, Some("h2"))).unwrap();
        let found = cache.find_by_hash(10, "h1").unwrap();
        assert_eq!(found.len(), 2);
    }

    #[test]
    fn relink_moves_entry_and_samples() {
        let (_dir, mut cache) = temp_cache();
        cache.upsert_file(&file("old.mp4", 10, 1, Some("h"))).unwrap();
        cache.put_samples("old.mp4", &[sample(0.5, 7, 42)]).unwrap();
        cache.relink("old.mp4", "new.mp4").unwrap();
        assert_eq!(cache.get_file("old.mp4").unwrap(), None);
        assert_eq!(cache.get_file("new.mp4").unwrap().unwrap().size, 10);
        assert_eq!(cache.get_samples("new.mp4").unwrap(), vec![sample(0.5, 7, 42)]);
    }

    #[test]
    fn relink_moves_every_analysis_table() {
        let (_dir, mut cache) = temp_cache();
        let old = "C:/media/old.mp4";
        let new = "C:/media/new.mp4";
        cache.upsert_file(&file(old, 10, 20, Some("h"))).unwrap();
        cache.put_samples(old, &[sample(0.5, 1, 7)]).unwrap();
        cache.put_ai_embeddings(old, "model", 1, 2, &[(0.5, vec![1i8, 2])]).unwrap();
        cache.upsert_pdq_file(&PdqFileState {
            path: old.into(), size: 1, mtime: 2, content_hash: None,
            duration: 3.0, algorithm: 1, version: 1, thumbnail_count: 1,
        }).unwrap();
        cache.put_pdq_samples(old, &[(0.5, [1; 4])]).unwrap();
        cache.upsert_music_file(&music_state(old)).unwrap();
        let key = ThumbKey { path: old.into(), mtime: 2, size: 1, at_seconds_millis: 500 };
        cache.put_thumbnail(&key, &CachedThumbnail { width: 1, height: 1, rgba: vec![0; 4] }).unwrap();

        cache.relink(old, new).unwrap();

        assert!(cache.get_file(old).unwrap().is_none());
        assert_eq!(cache.get_samples(new).unwrap(), vec![sample(0.5, 1, 7)]);
        assert_eq!(cache.get_ai_embeddings(new, "model", 1, 2).unwrap().len(), 1);
        assert!(cache.get_pdq_file(new).unwrap().is_some());
        assert_eq!(cache.get_pdq_samples(new).unwrap().len(), 1);
        assert!(cache.get_music_file(new).unwrap().is_some());
        assert!(cache.get_thumbnail(&ThumbKey { path: new.into(), ..key }).unwrap().is_some());
    }

    #[test]
    fn relink_keeps_destination_rows_on_key_conflict() {
        let (_dir, mut cache) = temp_cache();
        cache.put_samples("old.mp4", &[sample(0.5, 1, 7), sample(0.25, 2, 8)]).unwrap();
        cache.put_samples("new.mp4", &[sample(0.5, 3, 9)]).unwrap();

        cache.relink("old.mp4", "new.mp4").unwrap();

        // The destination's row for the shared position survives; the old
        // path's unique row moves over.
        assert_eq!(
            cache.get_samples("new.mp4").unwrap(),
            vec![sample(0.25, 2, 8), sample(0.5, 3, 9)]
        );
        assert!(cache.get_samples("old.mp4").unwrap().is_empty());
    }

    #[test]
    fn identity_roundtrips_and_is_queryable() {
        let (_dir, cache) = temp_cache();
        let entry = CachedFile { identity: Some("1:42".into()), ..file("a.mp4", 10, 1, None) };
        cache.upsert_file(&entry).unwrap();
        assert_eq!(cache.get_file_by_identity("1:42").unwrap(), Some(entry));
        assert_eq!(cache.get_file_by_identity("9:9").unwrap(), None);
        cache.set_identity("a.mp4", "2:7").unwrap();
        assert_eq!(cache.get_file("a.mp4").unwrap().unwrap().identity.as_deref(), Some("2:7"));
    }

    #[test]
    fn touch_mtime_refreshes_timestamp() {
        let (_dir, cache) = temp_cache();
        cache.upsert_file(&file("a.mp4", 10, 1, Some("h"))).unwrap();
        cache.touch_mtime("a.mp4", 99).unwrap();
        assert_eq!(cache.get_file("a.mp4").unwrap().unwrap().mtime, 99);
    }

    // ---- decide ----

    #[test]
    fn decide_new_file_resamples() {
        assert_eq!(decide(None, 10, 1, || None), CacheDecision::Resample);
    }

    #[test]
    fn decide_same_size_and_mtime_reuses_without_hashing() {
        let cached = file("a.mp4", 10, 5, Some("h"));
        let decision = decide(Some(&cached), 10, 5, || panic!("must not hash"));
        assert_eq!(decision, CacheDecision::Reuse);
    }

    #[test]
    fn decide_changed_mtime_equal_hash_keeps_analysis() {
        let cached = file("a.mp4", 10, 5, Some("h"));
        let decision = decide(Some(&cached), 10, 6, || Some("h".to_string()));
        assert_eq!(decision, CacheDecision::KeepAnalysis);
    }

    #[test]
    fn decide_changed_mtime_different_hash_resamples() {
        let cached = file("a.mp4", 10, 5, Some("h"));
        let decision = decide(Some(&cached), 10, 6, || Some("other".to_string()));
        assert_eq!(decision, CacheDecision::Resample);
    }

    #[test]
    fn decide_changed_size_resamples_without_hashing() {
        let cached = file("a.mp4", 10, 5, Some("h"));
        let decision = decide(Some(&cached), 11, 5, || panic!("must not hash"));
        assert_eq!(decision, CacheDecision::Resample);
    }

    #[test]
    fn decide_unhashable_file_resamples() {
        let cached = file("a.mp4", 10, 5, Some("h"));
        let decision = decide(Some(&cached), 10, 6, || None);
        assert_eq!(decision, CacheDecision::Resample);
    }

    #[test]
    fn ignored_pairs_roundtrip_symmetrically() {
        let (_dir, cache) = temp_cache();
        assert!(!cache.is_pair_ignored("a.mp4", "b.mp4").unwrap());
        cache.ignore_pair("b.mp4", "a.mp4").unwrap();
        assert!(cache.is_pair_ignored("a.mp4", "b.mp4").unwrap());
        assert!(cache.is_pair_ignored("b.mp4", "a.mp4").unwrap());
        assert_eq!(
            cache.ignored_pairs().unwrap(),
            vec![("a.mp4".to_string(), "b.mp4".to_string())]
        );
        cache.clear_ignored_pairs().unwrap();
        assert!(!cache.is_pair_ignored("a.mp4", "b.mp4").unwrap());
        assert!(cache.ignored_pairs().unwrap().is_empty());
    }

    #[test]
    fn ignored_groups_roundtrip_and_prune() {
        let (dir, cache) = temp_cache();
        cache.ignore_group(&["b".to_string(), "a".to_string()]).unwrap();
        assert_eq!(
            cache.ignored_groups().unwrap(),
            vec![vec!["a".to_string(), "b".to_string()]]
        );
        cache.clear_ignored_groups().unwrap();
        assert!(cache.ignored_groups().unwrap().is_empty());

        let present_a = dir.path().join("present-a.mp4");
        let present_b = dir.path().join("present-b.mp4");
        std::fs::write(&present_a, b"x").unwrap();
        std::fs::write(&present_b, b"y").unwrap();
        let kept = vec![
            present_a.to_string_lossy().to_string(),
            present_b.to_string_lossy().to_string(),
        ];
        let gone_key = dir.path().join("gone.mp4").to_string_lossy().to_string();
        cache.ignore_group(&kept).unwrap();
        cache.ignore_group(&[gone_key]).unwrap();
        assert_eq!(cache.prune_ignored_groups().unwrap(), 1);
        assert_eq!(cache.ignored_groups().unwrap(), vec![kept]);
    }

    #[test]
    fn prune_missing_removes_vanished_files_and_samples() {
        let (dir, mut cache) = temp_cache();
        let present = dir.path().join("present.mp4");
        std::fs::write(&present, b"x").unwrap();
        let gone = dir.path().join("gone.mp4");
        let present_key = present.to_string_lossy().to_string();
        let gone_key = gone.to_string_lossy().to_string();

        cache.upsert_file(&file(&present_key, 1, 1, None)).unwrap();
        cache.upsert_file(&file(&gone_key, 1, 1, None)).unwrap();
        cache.put_samples(&gone_key, &[sample(0.5, 1, 1)]).unwrap();

        let removed = cache.prune_missing().unwrap();

        assert_eq!(removed, 1);
        assert!(cache.get_file(&present_key).unwrap().is_some());
        assert_eq!(cache.get_file(&gone_key).unwrap(), None);
        assert!(cache.get_samples(&gone_key).unwrap().is_empty());
    }

    #[test]
    fn tombstone_marks_only_missing_paths_and_upsert_restores() {
        let (dir, cache) = temp_cache();
        let present = dir.path().join("present.mp4");
        let gone = dir.path().join("gone.mp4");
        std::fs::write(&present, b"x").unwrap();
        let present_key = present.to_string_lossy().to_string();
        let gone_key = gone.to_string_lossy().to_string();
        cache.upsert_file(&file(&present_key, 1, 1, None)).unwrap();
        cache.upsert_file(&file(&gone_key, 1, 1, None)).unwrap();

        let report = cache.mark_missing().unwrap();
        assert_eq!(report.marked, 1);
        assert_eq!(report.restored, 1);
        assert!(cache.get_file(&gone_key).unwrap().unwrap().missing);
        assert!(!cache.get_file(&present_key).unwrap().unwrap().missing);

        // A scanned path is present: upsert clears the tombstone.
        cache.upsert_file(&file(&gone_key, 1, 1, None)).unwrap();
        assert!(!cache.get_file(&gone_key).unwrap().unwrap().missing);
    }

    #[test]
    fn clear_missing_restores_every_tombstone() {
        let (_dir, cache) = temp_cache();
        cache.upsert_file(&file("gone.mp4", 1, 1, None)).unwrap();
        cache.mark_missing().unwrap();
        assert_eq!(cache.clear_missing().unwrap(), 1);
        assert!(!cache.get_file("gone.mp4").unwrap().unwrap().missing);
    }

    #[test]
    fn clear_tombstone_restores_one_path() {
        let (_dir, cache) = temp_cache();
        cache.upsert_file(&file("a.mp4", 1, 1, None)).unwrap();
        cache.upsert_file(&file("b.mp4", 1, 1, None)).unwrap();
        cache.mark_missing().unwrap();
        cache.clear_tombstone("a.mp4").unwrap();
        assert!(!cache.get_file("a.mp4").unwrap().unwrap().missing);
        assert!(cache.get_file("b.mp4").unwrap().unwrap().missing);
    }

    #[test]
    fn relink_clears_the_destination_tombstone() {
        let (_dir, mut cache) = temp_cache();
        cache.upsert_file(&file("old.mp4", 1, 1, None)).unwrap();
        cache.mark_missing().unwrap();
        assert!(cache.get_file("old.mp4").unwrap().unwrap().missing);

        cache.relink("old.mp4", "new.mp4").unwrap();
        assert!(!cache.get_file("new.mp4").unwrap().unwrap().missing);
    }

    #[test]
    fn list_and_search_expose_rows() {
        let (_dir, cache) = temp_cache();
        cache.upsert_file(&file("C:/v/clip.mp4", 10, 1, None)).unwrap();
        cache.upsert_file(&file("C:/v/other.mp4", 20, 2, None)).unwrap();
        assert_eq!(cache.list_files(Some(1)).unwrap().len(), 1);
        let found = cache.search_files("clip").unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].path, "C:/v/clip.mp4");
    }

    #[test]
    fn thumbnails_roundtrip_and_respect_the_key() {
        let (_dir, cache) = temp_cache();
        let key = ThumbKey { path: "a.mp4".into(), mtime: 1, size: 10, at_seconds_millis: 5000 };
        assert_eq!(cache.get_thumbnail(&key).unwrap(), None);
        let thumb = CachedThumbnail { width: 320, height: 180, rgba: vec![7; 320 * 180 * 4] };
        cache.put_thumbnail(&key, &thumb).unwrap();
        assert_eq!(cache.get_thumbnail(&key).unwrap(), Some(thumb));
        let other_mtime = ThumbKey { mtime: 2, ..key };
        assert_eq!(cache.get_thumbnail(&other_mtime).unwrap(), None);
    }

    #[test]
    fn prune_thumbnails_drops_rows_of_changed_files() {
        let (dir, cache) = temp_cache();
        let present = dir.path().join("present.mp4");
        std::fs::write(&present, b"x").unwrap();
        let key = ThumbKey { path: present.to_string_lossy().into(), mtime: 1, size: 1, at_seconds_millis: 0 };
        cache.put_thumbnail(&key, &CachedThumbnail { width: 1, height: 1, rgba: vec![0; 4] }).unwrap();
        assert_eq!(cache.prune_thumbnails().unwrap(), 0);
        cache.delete_file(&key.path).unwrap();
        assert_eq!(cache.get_thumbnail(&key).unwrap(), None);
    }

    #[test]
    fn prune_thumbnails_drops_rows_when_stored_metadata_differs() {
        let (dir, cache) = temp_cache();
        let present = dir.path().join("present.mp4");
        std::fs::write(&present, b"x").unwrap();
        let path = present.to_string_lossy().to_string();
        cache.upsert_file(&file(&path, 1, 1, None)).unwrap();
        let key = ThumbKey { path: path.clone(), mtime: 1, size: 1, at_seconds_millis: 500 };
        cache
            .put_thumbnail(&key, &CachedThumbnail { width: 1, height: 1, rgba: vec![0; 4] })
            .unwrap();
        assert_eq!(cache.prune_thumbnails().unwrap(), 0);
        cache.touch_mtime(&path, 2).unwrap();
        assert_eq!(cache.prune_thumbnails().unwrap(), 1);
        assert_eq!(cache.get_thumbnail(&key).unwrap(), None);
    }

    #[test]
    fn clear_removes_thumbnails() {
        let (_dir, cache) = temp_cache();
        let key = ThumbKey { path: "a.mp4".into(), mtime: 1, size: 1, at_seconds_millis: 0 };
        cache
            .put_thumbnail(&key, &CachedThumbnail { width: 1, height: 1, rgba: vec![0; 4] })
            .unwrap();
        cache.clear().unwrap();
        assert_eq!(cache.get_thumbnail(&key).unwrap(), None);
    }

    #[test]
    fn stores_and_loads_pdq_samples() {
        let (_dir, mut cache) = temp_cache();
        cache
            .put_pdq_samples("a.mp4", &[(0.5, [1, 2, 3, u64::MAX]), (0.25, [4, 5, 6, 7])])
            .unwrap();
        assert_eq!(
            cache.get_pdq_samples("a.mp4").unwrap(),
            vec![(0.25, [4, 5, 6, 7]), (0.5, [1, 2, 3, u64::MAX])]
        );
        cache.put_pdq_samples("a.mp4", &[(0.5, [9, 9, 9, 9])]).unwrap();
        assert_eq!(cache.get_pdq_samples("a.mp4").unwrap(), vec![(0.5, [9, 9, 9, 9])]);
        cache.delete_file("a.mp4").unwrap();
        assert!(cache.get_pdq_samples("a.mp4").unwrap().is_empty());
    }

    #[test]
    fn old_files_table_gains_the_captured_millis_column() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("old.db");
        {
            let conn = rusqlite::Connection::open(&path).unwrap();
            conn.execute_batch(
                "CREATE TABLE files(
                     path TEXT PRIMARY KEY,
                     size INTEGER NOT NULL,
                     mtime INTEGER NOT NULL,
                     content_hash TEXT,
                     duration REAL NOT NULL DEFAULT 0,
                     kind INTEGER NOT NULL DEFAULT 0,
                     flags INTEGER NOT NULL DEFAULT 0
                 );
                 INSERT INTO files(path, size, mtime) VALUES('a.mp4', 10, 1);",
            )
            .unwrap();
        }
        let cache = Cache::open(&path).unwrap();
        let mut entry = cache.get_file("a.mp4").unwrap().unwrap();
        assert_eq!(entry.captured_millis, None, "migrated rows start unset");
        entry.captured_millis = Some(1_234);
        cache.upsert_file(&entry).unwrap();
        assert_eq!(
            cache.get_file("a.mp4").unwrap().unwrap().captured_millis,
            Some(1_234)
        );
    }

    #[test]
    fn old_pdq_table_is_migrated_with_rotation_zero() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("old.db");
        {
            let conn = rusqlite::Connection::open(&path).unwrap();
            conn.execute_batch(
                "CREATE TABLE pdq_samples(path TEXT NOT NULL, position REAL NOT NULL, hash BLOB NOT NULL, PRIMARY KEY(path, position));
                 INSERT INTO pdq_samples VALUES('a.mp4', 0.5, x'0102030405060708');",
            ).unwrap();
        }
        let cache = Cache::open(&path).unwrap();
        assert_eq!(cache.get_pdq_samples("a.mp4").unwrap().len(), 1);
        assert_eq!(cache.get_pdq_samples_rotated("a.mp4").unwrap()[0].1, 0);
    }

    #[test]
    fn rotated_pdq_samples_roundtrip() {
        let (_dir, mut cache) = temp_cache();
        cache.put_pdq_sample("a.mp4", 0.5, 0, [1, 2, 3, 4]).unwrap();
        cache.put_pdq_sample("a.mp4", 0.5, 1, [5, 6, 7, 8]).unwrap();
        let rows = cache.get_pdq_samples_rotated("a.mp4").unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows.iter().find(|r| r.1 == 1).unwrap().2, [5, 6, 7, 8]);
    }

    #[test]
    fn pdq_state_roundtrips_and_is_deleted_with_the_file() {
        let (_dir, cache) = temp_cache();
        let state = PdqFileState { path: "a.mp4".into(), size: 10, mtime: 1, content_hash: Some("h".into()),
            duration: 2.0, algorithm: 2, version: 1, thumbnail_count: 3 };
        assert_eq!(cache.get_pdq_file("a.mp4").unwrap(), None);
        cache.upsert_pdq_file(&state).unwrap();
        assert_eq!(cache.get_pdq_file("a.mp4").unwrap(), Some(state));
        cache.delete_file("a.mp4").unwrap();
        assert_eq!(cache.get_pdq_file("a.mp4").unwrap(), None);
    }

    #[test]
    fn ai_embeddings_roundtrip_and_are_deleted_with_the_file() {
        let (_dir, mut cache) = temp_cache();
        cache.put_ai_embeddings("a.mp4", "m1", 10, 100, &[(0.5, vec![1, -2, 3])]).unwrap();
        assert_eq!(
            cache.get_ai_embeddings("a.mp4", "m1", 10, 100).unwrap(),
            vec![(0.5, vec![1, -2, 3])]
        );
        assert!(cache.get_ai_embeddings("a.mp4", "m2", 10, 100).unwrap().is_empty());
        // Same path but changed content state: no stale embeddings.
        assert!(cache.get_ai_embeddings("a.mp4", "m1", 11, 100).unwrap().is_empty());
        assert!(cache.get_ai_embeddings("a.mp4", "m1", 10, 101).unwrap().is_empty());
        cache.delete_file("a.mp4").unwrap();
        assert!(cache.get_ai_embeddings("a.mp4", "m1", 10, 100).unwrap().is_empty());
    }

    #[test]
    fn clear_empties_the_cache() {
        let (_dir, mut cache) = temp_cache();
        cache.upsert_file(&file("a.mp4", 10, 1, None)).unwrap();
        cache.put_samples("a.mp4", &[sample(0.5, 7, 42)]).unwrap();

        cache.clear().unwrap();
        cache.vacuum().unwrap();

        assert_eq!(cache.get_file("a.mp4").unwrap(), None);
        assert!(cache.get_samples("a.mp4").unwrap().is_empty());
    }

    // ---- music ----

    fn music_state(path: &str) -> MusicFileState {
        MusicFileState {
            path: path.to_string(),
            size: 10,
            mtime: 1,
            content_hash: Some("h".into()),
            duration: 3.0,
            tags: [
                ("title".to_string(), "Song".to_string()),
                ("artist".to_string(), "A".to_string()),
            ]
            .into(),
            audio_fingerprint: Some(vec![0xDEADBEEF, 0, 0x12345678]),
        }
    }

    #[test]
    fn music_file_state_roundtrips_and_is_deleted_with_the_file() {
        let (_dir, cache) = temp_cache();
        let state = music_state("a.mp3");
        assert_eq!(cache.get_music_file("a.mp3").unwrap(), None);
        cache.upsert_music_file(&state).unwrap();
        assert_eq!(cache.get_music_file("a.mp3").unwrap(), Some(state));
        cache.delete_file("a.mp3").unwrap();
        assert_eq!(cache.get_music_file("a.mp3").unwrap(), None);
    }

    #[test]
    fn music_file_upsert_replaces_the_previous_row() {
        let (_dir, cache) = temp_cache();
        cache.upsert_music_file(&music_state("a.mp3")).unwrap();
        let mut updated = music_state("a.mp3");
        updated.size = 20;
        updated.tags.insert("album".to_string(), "Album".to_string());
        updated.audio_fingerprint = None;
        cache.upsert_music_file(&updated).unwrap();
        let loaded = cache.get_music_file("a.mp3").unwrap().unwrap();
        assert_eq!(loaded.size, 20);
        assert_eq!(loaded.tags.get("album").map(String::as_str), Some("Album"));
        assert_eq!(loaded.audio_fingerprint, None);
    }

    #[test]
    fn clear_removes_music_files() {
        let (_dir, cache) = temp_cache();
        cache.upsert_music_file(&music_state("a.mp3")).unwrap();
        cache.clear().unwrap();
        assert_eq!(cache.get_music_file("a.mp3").unwrap(), None);
    }
}
