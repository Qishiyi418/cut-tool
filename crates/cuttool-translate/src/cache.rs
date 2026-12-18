//! Persistent SQLite translation hash cache (WAL mode, <1 ms lookups, LRU pruning).

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use cuttool_common::paths;
use cuttool_common::settings::TranslateEngine;
use rusqlite::{params, Connection, OptionalExtension};
use sha2::{Digest, Sha256};

use crate::TranslateError;

/// Default maximum number of cached translation rows retained before oldest entries are pruned.
pub const DEFAULT_MAX_CACHE_ENTRIES: usize = 10_000;

/// Schema version discriminator folded into every cache key.
const CACHE_KEY_VERSION: &[u8] = b"cuttool-translate-cache-v1";

/// Cached translation output returned on a hit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CacheEntry {
    pub translated: String,
    pub lines: Option<Vec<String>>,
    pub provider: String,
}

/// Thread-safe SQLite translation cache backed by a WAL-mode database.
pub struct TranslationCache {
    path: PathBuf,
    conn: Mutex<Connection>,
    max_entries: usize,
}

impl std::fmt::Debug for TranslationCache {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TranslationCache")
            .field("path", &self.path)
            .field("max_entries", &self.max_entries)
            .finish()
    }
}

impl TranslationCache {
    /// Opens (or creates) the default CutTool translation cache at [`paths::cache_db_path()`].
    pub fn open_default() -> Result<Self, TranslateError> {
        Self::open_at(paths::cache_db_path(), DEFAULT_MAX_CACHE_ENTRIES)
    }

    /// Opens (or creates) a translation cache at an explicit path with a custom row cap.
    pub fn open_at(path: impl Into<PathBuf>, max_entries: usize) -> Result<Self, TranslateError> {
        let path = path.into();
        paths::ensure_parent_dir(&path)?;

        let conn = Connection::open(&path)
            .map_err(|err| TranslateError::Cache(format!("failed to open SQLite cache: {err}")))?;

        configure_connection(&conn)?;

        Ok(Self {
            path,
            conn: Mutex::new(conn),
            max_entries: max_entries.max(1),
        })
    }

    /// Opens an in-memory SQLite cache (primarily for tests).
    pub fn open_in_memory(max_entries: usize) -> Result<Self, TranslateError> {
        let conn = Connection::open_in_memory().map_err(|err| {
            TranslateError::Cache(format!("failed to open in-memory SQLite cache: {err}"))
        })?;
        configure_connection(&conn)?;
        Ok(Self {
            path: PathBuf::from(":memory:"),
            conn: Mutex::new(conn),
            max_entries: max_entries.max(1),
        })
    }

    /// Returns the filesystem path of the backing SQLite database.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Looks up a cached translation by SHA-256 `cache_key` in O(1) indexed time (<1 ms).
    pub fn get(&self, cache_key: &str) -> Result<Option<CacheEntry>, TranslateError> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| TranslateError::Cache("cache mutex poisoned".to_string()))?;

        let row: Option<(String, Option<String>, String)> = conn
            .query_row(
                "SELECT translated, lines_json, provider FROM translations WHERE cache_key = ?1",
                params![cache_key],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()
            .map_err(|err| TranslateError::Cache(format!("SQLite cache lookup failed: {err}")))?;

        let Some((translated, lines_json, provider)) = row else {
            return Ok(None);
        };

        let lines = match lines_json {
            Some(json) => {
                let parsed: Vec<String> = serde_json::from_str(&json).map_err(|err| {
                    TranslateError::Cache(format!("corrupt cached lines_json: {err}"))
                })?;
                Some(parsed)
            }
            None => None,
        };

        Ok(Some(CacheEntry {
            translated,
            lines,
            provider,
        }))
    }

    /// Stores (or updates) a translation entry and prunes oldest rows beyond `max_entries`.
    pub fn put(
        &self,
        cache_key: &str,
        translated: &str,
        lines: Option<&[String]>,
        provider: &str,
    ) -> Result<(), TranslateError> {
        let lines_json = match lines {
            Some(items) => Some(serde_json::to_string(items).map_err(|err| {
                TranslateError::Cache(format!("failed to serialize lines_json: {err}"))
            })?),
            None => None,
        };

        let now_ms = current_unix_millis();

        let conn = self
            .conn
            .lock()
            .map_err(|_| TranslateError::Cache("cache mutex poisoned".to_string()))?;

        conn.execute(
            "INSERT INTO translations (cache_key, translated, lines_json, provider, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(cache_key) DO UPDATE SET
                 translated = excluded.translated,
                 lines_json = excluded.lines_json,
                 provider = excluded.provider,
                 updated_at = excluded.updated_at",
            params![cache_key, translated, lines_json, provider, now_ms],
        )
        .map_err(|err| TranslateError::Cache(format!("SQLite cache insert failed: {err}")))?;

        self.prune_locked(&conn)?;
        Ok(())
    }

    /// Returns the total number of cached entries currently stored.
    pub fn count(&self) -> Result<usize, TranslateError> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| TranslateError::Cache("cache mutex poisoned".to_string()))?;
        let count: i64 = conn
            .query_row("SELECT COUNT(*) FROM translations", [], |row| row.get(0))
            .map_err(|err| TranslateError::Cache(format!("SQLite cache count failed: {err}")))?;
        Ok(count.max(0) as usize)
    }

    fn prune_locked(&self, conn: &Connection) -> Result<(), TranslateError> {
        let count: i64 = conn
            .query_row("SELECT COUNT(*) FROM translations", [], |row| row.get(0))
            .map_err(|err| TranslateError::Cache(format!("SQLite prune count failed: {err}")))?;

        let cap = self.max_entries as i64;
        if count <= cap {
            return Ok(());
        }

        let excess = count - cap;
        conn.execute(
            "DELETE FROM translations
             WHERE cache_key IN (
                 SELECT cache_key FROM translations
                 ORDER BY updated_at ASC, rowid ASC
                 LIMIT ?1
             )",
            params![excess],
        )
        .map_err(|err| TranslateError::Cache(format!("SQLite cache prune failed: {err}")))?;

        Ok(())
    }
}

/// Computes a deterministic SHA-256 hex cache key from all translation request dimensions.
pub fn compute_cache_key(
    engine: TranslateEngine,
    provider_id: &str,
    from: &str,
    to: &str,
    text: &str,
    lines_for_inplace: Option<&[String]>,
) -> String {
    let mut hasher = Sha256::new();

    hash_field(&mut hasher, CACHE_KEY_VERSION);
    let engine_tag = match engine {
        TranslateEngine::CloudStream => b"cloud_stream".as_slice(),
        TranslateEngine::LocalGpu => b"local_gpu".as_slice(),
    };
    hash_field(&mut hasher, engine_tag);
    hash_field(&mut hasher, provider_id.trim().as_bytes());
    hash_field(&mut hasher, from.trim().to_ascii_lowercase().as_bytes());
    hash_field(&mut hasher, to.trim().to_ascii_lowercase().as_bytes());

    let normalized_text = normalize_text(text);
    hash_field(&mut hasher, normalized_text.as_bytes());

    match lines_for_inplace {
        None => {
            hasher.update([0u8]);
        }
        Some(lines) => {
            hasher.update([1u8]);
            hasher.update((lines.len() as u64).to_le_bytes());
            for line in lines {
                let norm = normalize_text(line);
                hash_field(&mut hasher, norm.as_bytes());
            }
        }
    }

    hex::encode(hasher.finalize())
}

/// Normalizes CRLF/CR line endings and strips surrounding whitespace for stable cache hits.
pub fn normalize_text(input: &str) -> String {
    if !input.contains('\r') {
        return input.trim().to_string();
    }
    input
        .replace("\r\n", "\n")
        .replace('\r', "\n")
        .trim()
        .to_string()
}

fn hash_field(hasher: &mut Sha256, bytes: &[u8]) {
    hasher.update((bytes.len() as u64).to_le_bytes());
    hasher.update(bytes);
}

fn configure_connection(conn: &Connection) -> Result<(), TranslateError> {
    conn.pragma_update(None, "journal_mode", "WAL")
        .map_err(|err| TranslateError::Cache(format!("failed to enable WAL mode: {err}")))?;
    conn.pragma_update(None, "synchronous", "NORMAL")
        .map_err(|err| TranslateError::Cache(format!("failed to set synchronous pragma: {err}")))?;
    conn.pragma_update(None, "busy_timeout", 3000i64)
        .map_err(|err| TranslateError::Cache(format!("failed to set busy_timeout: {err}")))?;

    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS translations (
             cache_key TEXT PRIMARY KEY,
             translated TEXT NOT NULL,
             lines_json TEXT,
             provider TEXT NOT NULL,
             updated_at INTEGER NOT NULL
         );
         CREATE INDEX IF NOT EXISTS idx_translations_updated_at
             ON translations (updated_at ASC);",
    )
    .map_err(|err| TranslateError::Cache(format!("failed to initialize cache schema: {err}")))?;

    Ok(())
}

fn current_unix_millis() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis().min(i64::MAX as u128) as i64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn unique_temp_db(label: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        std::env::temp_dir().join(format!(
            "cuttool-translate-cache-{}-{}-{}.sqlite3",
            label,
            std::process::id(),
            nanos
        ))
    }

    #[test]
    fn cache_key_normalizes_whitespace_and_distinguishes_inplace_lines() {
        let k1 = compute_cache_key(
            TranslateEngine::CloudStream,
            "qwen-mt",
            "EN",
            "zh-CN",
            "  Hello\r\nworld  ",
            None,
        );
        let k2 = compute_cache_key(
            TranslateEngine::CloudStream,
            "qwen-mt",
            "en",
            "zh-cn",
            "Hello\nworld",
            None,
        );
        assert_eq!(k1, k2);
        assert_eq!(k1.len(), 64);

        let lines = vec!["Hello".to_string(), "world".to_string()];
        let k_inplace = compute_cache_key(
            TranslateEngine::CloudStream,
            "qwen-mt",
            "en",
            "zh-cn",
            "Hello\nworld",
            Some(&lines),
        );
        assert_ne!(k1, k_inplace);

        let k_local = compute_cache_key(
            TranslateEngine::LocalGpu,
            "hy-mt1.5-1.8b-q4",
            "en",
            "zh-cn",
            "Hello\nworld",
            None,
        );
        assert_ne!(k1, k_local);
    }

    #[test]
    fn sqlite_cache_hit_miss_update_and_inplace_roundtrip() {
        let db_path = unique_temp_db("hit-miss");
        let cache = TranslationCache::open_at(&db_path, 100).unwrap();

        let key = compute_cache_key(
            TranslateEngine::CloudStream,
            "deepseek",
            "en",
            "zh-CN",
            "Hello world",
            None,
        );
        assert!(cache.get(&key).unwrap().is_none());

        let lines = vec!["你好".to_string(), "世界".to_string()];
        cache
            .put(&key, "你好\n世界", Some(&lines), "deepseek")
            .unwrap();

        let hit = cache.get(&key).unwrap().expect("expected cache hit");
        assert_eq!(hit.translated, "你好\n世界");
        assert_eq!(hit.lines, Some(lines));
        assert_eq!(hit.provider, "deepseek");
        assert_eq!(cache.count().unwrap(), 1);

        // Overwriting the same key updates in place without growing row count.
        cache.put(&key, "你好，世界", None, "qwen-mt").unwrap();
        let updated = cache.get(&key).unwrap().expect("expected updated hit");
        assert_eq!(updated.translated, "你好，世界");
        assert_eq!(updated.lines, None);
        assert_eq!(updated.provider, "qwen-mt");
        assert_eq!(cache.count().unwrap(), 1);

        drop(cache);
        let _ = fs::remove_file(&db_path);
        let _ = fs::remove_file(format!("{}-wal", db_path.display()));
        let _ = fs::remove_file(format!("{}-shm", db_path.display()));
    }

    #[test]
    fn sqlite_cache_prunes_oldest_rows_beyond_cap() {
        let cache = TranslationCache::open_in_memory(3).unwrap();

        for i in 0..6 {
            let key = format!("key-{i}");
            cache
                .put(&key, &format!("val-{i}"), None, "qwen-mt")
                .unwrap();
        }

        assert_eq!(cache.count().unwrap(), 3);
        // Oldest keys (0, 1, 2) must be evicted; newest keys (3, 4, 5) must remain.
        assert!(cache.get("key-0").unwrap().is_none());
        assert!(cache.get("key-1").unwrap().is_none());
        assert!(cache.get("key-2").unwrap().is_none());
        assert_eq!(cache.get("key-3").unwrap().unwrap().translated, "val-3");
        assert_eq!(cache.get("key-4").unwrap().unwrap().translated, "val-4");
        assert_eq!(cache.get("key-5").unwrap().unwrap().translated, "val-5");
    }
}
