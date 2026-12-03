use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use holix_core_verified::store_compat::{
    router_compat_decision, store_compat_decision, CompatAction, RouterAction,
};

pub const CURRENT_FORMAT_EPOCH: u32 = 1;
pub const CURRENT_SQLITE_SCHEMA_VER: u32 = 3;
pub const CURRENT_SLICER_VER: u32 = 1;
pub const CURRENT_ROUTER_VER: u32 = 2;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StoreError {
    Io(String),
    CorruptManifest(String),
    Sql(String),
    LockTimeout(String),
}

impl std::fmt::Display for StoreError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io(e) => write!(f, "store io error: {e}"),
            Self::CorruptManifest(e) => write!(f, "corrupt store manifest: {e}"),
            Self::Sql(e) => write!(f, "store sqlite error: {e}"),
            Self::LockTimeout(e) => write!(f, "store lock timeout: {e}"),
        }
    }
}

impl std::error::Error for StoreError {}

/// Manifest stored at `<store>/<gen>/manifest.json`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoreManifest {
    pub format_epoch: u32,
    pub sqlite_schema_ver: u32,
    pub slicer_ver: u32,
    pub router_ver: u32,
    pub embedder_id: String,
    pub embedder_dim: usize,
    pub immutable_sealed: bool,
    pub complete: bool,
}

impl StoreManifest {
    pub fn new(embedder_id: &str, embedder_dim: usize, complete: bool) -> Self {
        Self {
            format_epoch: CURRENT_FORMAT_EPOCH,
            sqlite_schema_ver: CURRENT_SQLITE_SCHEMA_VER,
            slicer_ver: CURRENT_SLICER_VER,
            router_ver: CURRENT_ROUTER_VER,
            embedder_id: embedder_id.to_string(),
            embedder_dim,
            immutable_sealed: false,
            complete,
        }
    }

    pub fn to_json(&self) -> String {
        let escaped_id = self.embedder_id.replace('\\', "\\\\").replace('"', "\\\"");
        format!(
            "{{\n  \"format_epoch\": {},\n  \"sqlite_schema_ver\": {},\n  \"slicer_ver\": {},\n  \"router_ver\": {},\n  \"embedder_id\": \"{}\",\n  \"embedder_dim\": {},\n  \"immutable_sealed\": {},\n  \"complete\": {}\n}}\n",
            self.format_epoch,
            self.sqlite_schema_ver,
            self.slicer_ver,
            self.router_ver,
            escaped_id,
            self.embedder_dim,
            self.immutable_sealed,
            self.complete
        )
    }

    pub fn from_json(raw: &str) -> Result<Self, StoreError> {
        let format_epoch = parse_json_u32(raw, "format_epoch")?;
        let sqlite_schema_ver = parse_json_u32(raw, "sqlite_schema_ver")?;
        let slicer_ver = parse_json_u32(raw, "slicer_ver")?;
        let router_ver = parse_json_u32(raw, "router_ver").unwrap_or(1);
        let embedder_id = parse_json_str(raw, "embedder_id")?;
        let embedder_dim = parse_json_u32(raw, "embedder_dim")? as usize;
        let immutable_sealed = parse_json_bool(raw, "immutable_sealed").unwrap_or(false);
        let complete = parse_json_bool(raw, "complete")?;
        Ok(Self {
            format_epoch,
            sqlite_schema_ver,
            slicer_ver,
            router_ver,
            embedder_id,
            embedder_dim,
            immutable_sealed,
            complete,
        })
    }
}

/// Active handle returned by `open_or_init` or `open_ro`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoreHandle {
    pub store_root: PathBuf,
    pub gen_dir: PathBuf,
    pub db_path: PathBuf,
    pub vdb_path: PathBuf,
    pub manifest: StoreManifest,
    pub action: CompatAction,
    pub router_action: RouterAction,
}

/// Summary of garbage-collected staging files and stale generations.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct GcReport {
    pub removed_tmp: usize,
    pub removed_generations: usize,
}

/// Deterministic FNV-1a 64-bit hash for `embedder_id` so Layer 1 stays integer-only.
pub fn embedder_id_hash(id: &str) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in id.as_bytes() {
        h ^= u64::from(*b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h
}

struct LockGuard {
    path: PathBuf,
}

impl LockGuard {
    fn acquire(lock_path: &Path) -> Result<Self, StoreError> {
        if let Some(parent) = lock_path.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent).map_err(|e| StoreError::Io(e.to_string()))?;
            }
        }
        for attempt in 0..50 {
            match OpenOptions::new().write(true).create_new(true).open(lock_path) {
                Ok(mut f) => {
                    let _ = writeln!(f, "{}", std::process::id());
                    return Ok(Self {
                        path: lock_path.to_path_buf(),
                    });
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                    if attempt == 49 {
                        return Err(StoreError::LockTimeout(lock_path.display().to_string()));
                    }
                    std::thread::sleep(Duration::from_millis(20));
                }
                Err(e) => return Err(StoreError::Io(e.to_string())),
            }
        }
        Err(StoreError::LockTimeout(lock_path.display().to_string()))
    }
}

impl Drop for LockGuard {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

fn store_lock_path(store_root: &Path) -> PathBuf {
    PathBuf::from(format!("{}.lock", store_root.display()))
}

fn read_current_gen(store_root: &Path) -> Option<String> {
    let cur = fs::read_to_string(store_root.join("CURRENT")).ok()?;
    let trimmed = cur.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

fn write_current_atomic(store_root: &Path, gen_name: &str) -> Result<(), StoreError> {
    let tmp = store_root.join(format!("CURRENT.tmp-{}", std::process::id()));
    let target = store_root.join("CURRENT");
    fs::write(&tmp, format!("{gen_name}\n")).map_err(|e| StoreError::Io(e.to_string()))?;
    fs::rename(&tmp, &target).map_err(|e| StoreError::Io(e.to_string()))
}

fn next_gen_name(store_root: &Path, epoch: u32, prefix: &str) -> String {
    let mut seq: u32 = 1;
    if let Ok(rd) = fs::read_dir(store_root) {
        for entry in rd.flatten() {
            if let Some(name) = entry.file_name().to_str() {
                if let Some(rest) = name.strip_prefix(&format!("{prefix}e{epoch}-")) {
                    if let Ok(n) = rest.parse::<u32>() {
                        seq = seq.max(n.saturating_add(1));
                    }
                }
            }
        }
    }
    format!("{prefix}e{epoch}-{seq:04}")
}

fn validate_orion_header_if_exists(vdb_path: &Path) -> bool {
    if !vdb_path.exists() {
        return true;
    }
    fs::metadata(vdb_path).map(|m| m.len() > 0).unwrap_or(false)
}

#[cfg(feature = "sqlite")]
fn init_fresh_sqlite_db(db_path: &Path, schema_ver: u32) -> Result<(), StoreError> {
    let snap = crate::persist::IndexSnapshot::default();
    crate::persist::save_snapshot(db_path, &snap).map_err(|e| StoreError::Sql(format!("{e:?}")))?;
    let conn = rusqlite::Connection::open(db_path).map_err(|e| StoreError::Sql(e.to_string()))?;
    conn.execute_batch(&format!("PRAGMA user_version = {schema_ver};"))
        .map_err(|e| StoreError::Sql(e.to_string()))
}

#[cfg(not(feature = "sqlite"))]
fn init_fresh_sqlite_db(db_path: &Path, _schema_ver: u32) -> Result<(), StoreError> {
    let snap = crate::persist::IndexSnapshot::default();
    crate::persist::save_snapshot(db_path, &snap).map_err(|e| StoreError::Sql(format!("{e:?}")))
}

#[cfg(feature = "sqlite")]
fn check_sqlite_integrity(db_path: &Path) -> bool {
    if !db_path.exists() {
        return false;
    }
    let Ok(conn) = rusqlite::Connection::open(db_path) else {
        return false;
    };
    let mut stmt = match conn.prepare("PRAGMA quick_check;") {
        Ok(s) => s,
        Err(_) => return false,
    };
    let res: Result<String, _> = stmt.query_row([], |row| row.get(0));
    matches!(res, Ok(s) if s.eq_ignore_ascii_case("ok"))
}

#[cfg(not(feature = "sqlite"))]
fn check_sqlite_integrity(db_path: &Path) -> bool {
    db_path.exists()
}

#[cfg(feature = "sqlite")]
fn migrate_sqlite_in_place(db_path: &Path, target_schema_ver: u32) -> Result<(), StoreError> {
    let mut conn = rusqlite::Connection::open(db_path).map_err(|e| StoreError::Sql(e.to_string()))?;
    let tx = conn.transaction().map_err(|e| StoreError::Sql(e.to_string()))?;
    let _ = tx.execute("ALTER TABLE projections ADD COLUMN callees TEXT", []);
    tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS depth0_clusters (
             cluster_id INTEGER PRIMARY KEY,
             asset_id INTEGER NOT NULL REFERENCES assets(asset_id) ON DELETE CASCADE,
             start_proj_id INTEGER NOT NULL,
             end_proj_id INTEGER NOT NULL
         );
         CREATE INDEX IF NOT EXISTS idx_depth0_clusters_asset ON depth0_clusters(asset_id);
         CREATE TABLE IF NOT EXISTS corpus_mean (
             id INTEGER PRIMARY KEY CHECK (id = 1),
             dim INTEGER NOT NULL,
             mean_blob BLOB NOT NULL
         );",
    )
    .map_err(|e| StoreError::Sql(e.to_string()))?;
    tx.execute_batch(&format!("PRAGMA user_version = {target_schema_ver};"))
        .map_err(|e| StoreError::Sql(e.to_string()))?;
    tx.commit().map_err(|e| StoreError::Sql(e.to_string()))
}

#[cfg(not(feature = "sqlite"))]
fn migrate_sqlite_in_place(_db_path: &Path, _target_schema_ver: u32) -> Result<(), StoreError> {
    Ok(())
}

fn create_generation(
    store_root: &Path,
    prefix: &str,
    embedder_id: &str,
    embedder_dim: usize,
    update_current: bool,
    action: CompatAction,
) -> Result<StoreHandle, StoreError> {
    let gen_name = next_gen_name(store_root, CURRENT_FORMAT_EPOCH, prefix);
    let tmp_dir = store_root.join(format!("{gen_name}.tmp-{}", std::process::id()));
    let gen_dir = store_root.join(&gen_name);
    fs::create_dir_all(&tmp_dir).map_err(|e| StoreError::Io(e.to_string()))?;

    let db_path = tmp_dir.join("index.db");
    init_fresh_sqlite_db(&db_path, CURRENT_SQLITE_SCHEMA_VER)?;

    let manifest = StoreManifest::new(embedder_id, embedder_dim, true);
    fs::write(tmp_dir.join("manifest.json"), manifest.to_json())
        .map_err(|e| StoreError::Io(e.to_string()))?;

    fs::rename(&tmp_dir, &gen_dir).map_err(|e| StoreError::Io(e.to_string()))?;
    if update_current {
        write_current_atomic(store_root, &gen_name)?;
    }

    Ok(StoreHandle {
        store_root: store_root.to_path_buf(),
        db_path: gen_dir.join("index.db"),
        vdb_path: gen_dir.join("router.vdb"),
        gen_dir,
        manifest,
        action,
        router_action: RouterAction::RebuildRouterOnly,
    })
}

/// Self-healing store open/init path driven by Layer 1 `store_compat_decision` and
/// `router_compat_decision`.
pub fn open_or_init(
    store_root: &Path,
    embedder_id: &str,
    embedder_dim: usize,
) -> Result<StoreHandle, StoreError> {
    fs::create_dir_all(store_root).map_err(|e| StoreError::Io(e.to_string()))?;
    let _lock = LockGuard::acquire(&store_lock_path(store_root))?;

    if let Some(cur_gen) = read_current_gen(store_root) {
        let gen_dir = store_root.join(&cur_gen);
        let manifest_path = gen_dir.join("manifest.json");
        if let Ok(raw) = fs::read_to_string(&manifest_path) {
            if let Ok(mut manifest) = StoreManifest::from_json(&raw) {
                let compat = store_compat_decision(
                    manifest.format_epoch,
                    CURRENT_FORMAT_EPOCH,
                    manifest.sqlite_schema_ver,
                    CURRENT_SQLITE_SCHEMA_VER,
                    manifest.slicer_ver,
                    CURRENT_SLICER_VER,
                    manifest.complete,
                );
                let db_path = gen_dir.join("index.db");
                let vdb_path = gen_dir.join("router.vdb");

                match compat {
                    CompatAction::IsolateDowngrade => {
                        return create_generation(
                            store_root,
                            "downgraded-",
                            embedder_id,
                            embedder_dim,
                            false,
                            CompatAction::IsolateDowngrade,
                        );
                    }
                    CompatAction::Reuse => {
                        if check_sqlite_integrity(&db_path)
                            && validate_orion_header_if_exists(&vdb_path)
                        {
                            let mut r_act = router_compat_decision(
                                embedder_id_hash(&manifest.embedder_id),
                                embedder_id_hash(embedder_id),
                                manifest.embedder_dim as u32,
                                embedder_dim as u32,
                                true,
                            );
                            if manifest.router_ver < CURRENT_ROUTER_VER {
                                r_act = RouterAction::RebuildRouterOnly;
                            }
                            if r_act == RouterAction::RebuildRouterOnly {
                                let _ = fs::remove_file(&vdb_path);
                                let _ = fs::remove_file(format!("{}.delta", vdb_path.display()));
                                manifest.embedder_id = embedder_id.to_string();
                                manifest.embedder_dim = embedder_dim;
                                manifest.router_ver = CURRENT_ROUTER_VER;
                                fs::write(&manifest_path, manifest.to_json())
                                    .map_err(|e| StoreError::Io(e.to_string()))?;
                            }
                            return Ok(StoreHandle {
                                store_root: store_root.to_path_buf(),
                                gen_dir,
                                db_path,
                                vdb_path,
                                manifest,
                                action: CompatAction::Reuse,
                                router_action: r_act,
                            });
                        }
                    }
                    CompatAction::MigrateInPlace => {
                        if check_sqlite_integrity(&db_path)
                            && migrate_sqlite_in_place(&db_path, CURRENT_SQLITE_SCHEMA_VER).is_ok()
                        {
                            manifest.sqlite_schema_ver = CURRENT_SQLITE_SCHEMA_VER;
                            let mut r_act = router_compat_decision(
                                embedder_id_hash(&manifest.embedder_id),
                                embedder_id_hash(embedder_id),
                                manifest.embedder_dim as u32,
                                embedder_dim as u32,
                                validate_orion_header_if_exists(&vdb_path),
                            );
                            if manifest.router_ver < CURRENT_ROUTER_VER {
                                r_act = RouterAction::RebuildRouterOnly;
                            }
                            if r_act == RouterAction::RebuildRouterOnly {
                                let _ = fs::remove_file(&vdb_path);
                                let _ = fs::remove_file(format!("{}.delta", vdb_path.display()));
                                manifest.embedder_id = embedder_id.to_string();
                                manifest.embedder_dim = embedder_dim;
                                manifest.router_ver = CURRENT_ROUTER_VER;
                            }
                            fs::write(&manifest_path, manifest.to_json())
                                .map_err(|e| StoreError::Io(e.to_string()))?;
                            return Ok(StoreHandle {
                                store_root: store_root.to_path_buf(),
                                gen_dir,
                                db_path,
                                vdb_path,
                                manifest,
                                action: CompatAction::MigrateInPlace,
                                router_action: r_act,
                            });
                        }
                    }
                    CompatAction::CleanRebuild => {}
                }
            }
        }
    }

    create_generation(
        store_root,
        "",
        embedder_id,
        embedder_dim,
        true,
        CompatAction::CleanRebuild,
    )
}

/// Checkpoints WAL, switches SQLite to `journal_mode = DELETE`, and marks `immutable_sealed = true`
/// so read-only mounts never attempt `-shm` creation.
#[cfg(feature = "sqlite")]
pub fn seal_store(store_root: &Path) -> Result<StoreManifest, StoreError> {
    let _lock = LockGuard::acquire(&store_lock_path(store_root))?;
    let cur_gen = read_current_gen(store_root)
        .ok_or_else(|| StoreError::CorruptManifest("missing CURRENT pointer".into()))?;
    let gen_dir = store_root.join(cur_gen);
    let db_path = gen_dir.join("index.db");
    let manifest_path = gen_dir.join("manifest.json");

    let raw = fs::read_to_string(&manifest_path).map_err(|e| StoreError::Io(e.to_string()))?;
    let mut manifest = StoreManifest::from_json(&raw)?;

    let conn = rusqlite::Connection::open(&db_path).map_err(|e| StoreError::Sql(e.to_string()))?;
    conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE); PRAGMA journal_mode = DELETE;")
        .map_err(|e| StoreError::Sql(e.to_string()))?;
    drop(conn);

    manifest.immutable_sealed = true;
    fs::write(&manifest_path, manifest.to_json()).map_err(|e| StoreError::Io(e.to_string()))?;
    Ok(manifest)
}

/// Opens the active store generation in read-only mode (`?immutable=1` when sealed) without
/// acquiring a write lock or mutating `mtime_ms`.
#[cfg(feature = "sqlite")]
pub fn open_ro(store_root: &Path) -> Result<(rusqlite::Connection, StoreHandle), StoreError> {
    let cur_gen = read_current_gen(store_root)
        .ok_or_else(|| StoreError::CorruptManifest("missing CURRENT pointer".into()))?;
    let gen_dir = store_root.join(cur_gen);
    let db_path = gen_dir.join("index.db");
    let vdb_path = gen_dir.join("router.vdb");
    let manifest_path = gen_dir.join("manifest.json");

    let raw = fs::read_to_string(&manifest_path).map_err(|e| StoreError::Io(e.to_string()))?;
    let manifest = StoreManifest::from_json(&raw)?;

    let conn = if manifest.immutable_sealed {
        let norm = db_path.to_string_lossy().replace('\\', "/");
        let uri = if norm.starts_with('/') {
            format!("file:{norm}?immutable=1")
        } else {
            format!("file:///{norm}?immutable=1")
        };
        rusqlite::Connection::open_with_flags(
            uri,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_URI,
        )
        .map_err(|e| StoreError::Sql(e.to_string()))?
    } else {
        rusqlite::Connection::open_with_flags(&db_path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
            .map_err(|e| StoreError::Sql(e.to_string()))?
    };
    conn.execute_batch("PRAGMA query_only = ON;")
        .map_err(|e| StoreError::Sql(e.to_string()))?;

    let handle = StoreHandle {
        store_root: store_root.to_path_buf(),
        gen_dir,
        db_path,
        vdb_path,
        manifest,
        action: CompatAction::Reuse,
        router_action: RouterAction::ReuseRouter,
    };
    Ok((conn, handle))
}

/// Prunes abandoned `.tmp-*` entries and unreferenced generation directories older than
/// `older_than_secs`.
pub fn gc_store(store_root: &Path, older_than_secs: u64) -> Result<GcReport, StoreError> {
    let mut report = GcReport::default();
    if !store_root.exists() {
        return Ok(report);
    }
    let _lock = LockGuard::acquire(&store_lock_path(store_root))?;
    let pinned = read_current_gen(store_root);
    let now = SystemTime::now();

    let rd = fs::read_dir(store_root).map_err(|e| StoreError::Io(e.to_string()))?;
    for entry in rd.flatten() {
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        if name_str == "CURRENT" || pinned.as_deref() == Some(name_str) {
            continue;
        }
        let path = entry.path();
        let is_old_enough = if older_than_secs == 0 {
            true
        } else {
            fs::metadata(&path)
                .and_then(|m| m.modified())
                .ok()
                .and_then(|mt| now.duration_since(mt).ok())
                .is_some_and(|d| d.as_secs() >= older_than_secs)
        };
        if !is_old_enough {
            continue;
        }
        if name_str.contains(".tmp-") {
            let res = if path.is_dir() {
                fs::remove_dir_all(&path)
            } else {
                fs::remove_file(&path)
            };
            if res.is_ok() {
                report.removed_tmp += 1;
            }
        } else if path.is_dir()
            && (name_str.starts_with('e') || name_str.starts_with("downgraded-"))
            && fs::remove_dir_all(&path).is_ok()
        {
            report.removed_generations += 1;
        }
    }
    Ok(report)
}

fn parse_json_u32(raw: &str, key: &str) -> Result<u32, StoreError> {
    let needle = format!("\"{key}\":");
    let pos = raw
        .find(&needle)
        .ok_or_else(|| StoreError::CorruptManifest(format!("missing {key}")))?;
    let rest = raw[pos + needle.len()..].trim_start();
    let end = rest
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(rest.len());
    rest[..end]
        .parse::<u32>()
        .map_err(|_| StoreError::CorruptManifest(format!("invalid u32 for {key}")))
}

fn parse_json_bool(raw: &str, key: &str) -> Result<bool, StoreError> {
    let needle = format!("\"{key}\":");
    let pos = raw
        .find(&needle)
        .ok_or_else(|| StoreError::CorruptManifest(format!("missing {key}")))?;
    let rest = raw[pos + needle.len()..].trim_start();
    if rest.starts_with("true") {
        Ok(true)
    } else if rest.starts_with("false") {
        Ok(false)
    } else {
        Err(StoreError::CorruptManifest(format!("invalid bool for {key}")))
    }
}

fn parse_json_str(raw: &str, key: &str) -> Result<String, StoreError> {
    let needle = format!("\"{key}\":");
    let pos = raw
        .find(&needle)
        .ok_or_else(|| StoreError::CorruptManifest(format!("missing {key}")))?;
    let rest = raw[pos + needle.len()..].trim_start();
    if !rest.starts_with('"') {
        return Err(StoreError::CorruptManifest(format!("invalid string for {key}")));
    }
    let mut out = String::new();
    let mut escaped = false;
    for ch in rest[1..].chars() {
        if escaped {
            out.push(ch);
            escaped = false;
        } else if ch == '\\' {
            escaped = true;
        } else if ch == '"' {
            return Ok(out);
        } else {
            out.push(ch);
        }
    }
    Err(StoreError::CorruptManifest(format!("unterminated string for {key}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn store_manager_recovers_corrupt_store_and_pins_ro_readers_across_swap() {
        let base = std::env::temp_dir().join("holix_m17_store_manager_test");
        let _ = fs::remove_dir_all(&base);
        let store_root = base.join("store");

        let h1 = open_or_init(&store_root, "feature_hash:64", 64).unwrap();
        assert_eq!(h1.action, CompatAction::CleanRebuild);
        assert!(h1.db_path.exists());

        #[cfg(feature = "sqlite")]
        {
            let sealed = seal_store(&store_root).unwrap();
            assert!(sealed.immutable_sealed);

            let (ro_conn, ro_handle) = open_ro(&store_root).unwrap();
            let count: i64 = ro_conn
                .query_row("SELECT COUNT(*) FROM assets", [], |r| r.get(0))
                .unwrap();
            assert_eq!(count, 0);

            // Simulate embedder swap -> RebuildRouterOnly (same generation, keeps index.db).
            let h2 = open_or_init(&store_root, "model2vec:code:256", 256).unwrap();
            assert_eq!(h2.action, CompatAction::Reuse);
            assert_eq!(h2.router_action, RouterAction::RebuildRouterOnly);
            assert_eq!(h2.gen_dir, h1.gen_dir);

            // Simulate corrupt manifest -> CleanRebuild into new generation while RO reader stays pinned.
            fs::write(h2.gen_dir.join("manifest.json"), "{corrupt").unwrap();
            let h3 = open_or_init(&store_root, "model2vec:code:256", 256).unwrap();
            assert_eq!(h3.action, CompatAction::CleanRebuild);
            assert_ne!(h3.gen_dir, ro_handle.gen_dir);

            // Pinned RO reader still queries its generation cleanly.
            let count2: i64 = ro_conn
                .query_row("SELECT COUNT(*) FROM assets", [], |r| r.get(0))
                .unwrap();
            assert_eq!(count2, 0);
            drop(ro_conn);

            // Simulate downgrade (newer epoch in manifest) -> IsolateDowngrade preserves newer store.
            let mut newer = StoreManifest::new("model2vec:code:256", 256, true);
            newer.format_epoch = CURRENT_FORMAT_EPOCH + 1;
            fs::write(h3.gen_dir.join("manifest.json"), newer.to_json()).unwrap();
            let h4 = open_or_init(&store_root, "model2vec:code:256", 256).unwrap();
            assert_eq!(h4.action, CompatAction::IsolateDowngrade);
            assert_eq!(read_current_gen(&store_root), Some(h3.gen_dir.file_name().unwrap().to_string_lossy().to_string()));

            let tmp_abandoned = store_root.join("e1-9999.tmp-12345");
            fs::create_dir_all(&tmp_abandoned).unwrap();
            let gc = gc_store(&store_root, 0).unwrap();
            assert!(gc.removed_tmp >= 1);
            assert!(gc.removed_generations >= 1);
            assert!(!tmp_abandoned.exists());
            assert!(store_root.join("CURRENT").exists());
            assert!(h3.gen_dir.exists());
        }

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn store_manifest_triggers_router_only_rebuild_on_embedder_mismatch() {
        let base = std::env::temp_dir().join("holix_tdd_m13_002_router_rebuild");
        let _ = fs::remove_dir_all(&base);
        let store_root = base.join("store");

        let h1 = open_or_init(&store_root, "feature_hash:64", 64).unwrap();
        assert_eq!(h1.manifest.embedder_id, "feature_hash:64");
        assert_eq!(h1.manifest.embedder_dim, 64);

        #[cfg(feature = "sqlite")]
        {
            let mut store = crate::store::IndexStore::new();
            let mut next_pid = 1u32;
            crate::ingest::ingest_markdown_or_code(
                &mut store,
                1,
                "src/lib.rs".to_string(),
                holix_core_verified::coords::Modality::Text,
                1,
                "pub fn keep_me() -> u32 { 7 }\n",
                &mut next_pid,
            )
            .unwrap();
            let mut snap = crate::persist::IndexSnapshot::default();
            if let Some(a) = store.asset(1) {
                snap.assets.insert(a.asset_id, (a.clone(), 12345));
            }
            for p in store.projections() {
                snap.projections.insert(p.id, p.clone());
            }
            snap.blackboard.push(crate::blackboard::BlackboardEntry {
                author: "tester".to_string(),
                concept_node_id: Some(1),
                asset_id: Some(1),
                summary: "pinned blackboard note".to_string(),
                evidence_proj_ids: vec![1],
            });
            crate::persist::save_snapshot(&h1.db_path, &snap).unwrap();

            let conn = rusqlite::Connection::open(&h1.db_path).unwrap();
            conn.execute(
                "INSERT INTO annotations (target_ref, asset_uri, author, body, created_at) VALUES ('src/lib.rs', 'src/lib.rs', 'tester', 'preserve annotation', 100)",
                [],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO semantic_edges (src_kind, src_id, dst_kind, dst_id, relation, weight) VALUES (1, 1, 1, 1, 'depends_on', 0.9)",
                [],
            )
            .unwrap();
        }

        fs::write(&h1.vdb_path, b"OLD_HASH_VDB_SENTINEL").unwrap();
        #[cfg(feature = "sqlite")]
        seal_store(&store_root).unwrap();

        let h2 = open_or_init(&store_root, "model2vec:potion-base-4M", 128).unwrap();
        assert_eq!(h2.router_action, RouterAction::RebuildRouterOnly);
        assert_eq!(h2.manifest.embedder_id, "model2vec:potion-base-4M");
        assert_eq!(h2.manifest.embedder_dim, 128);
        assert!(
            !h2.vdb_path.exists()
                || fs::read(&h2.vdb_path).unwrap_or_default() != b"OLD_HASH_VDB_SENTINEL",
            "old router.vdb must be wiped on embedder mismatch"
        );

        #[cfg(feature = "sqlite")]
        {
            let reloaded = crate::persist::load_snapshot(&h2.db_path).unwrap();
            assert_eq!(reloaded.assets.len(), 1);
            assert_eq!(reloaded.blackboard.len(), 1);
            let conn = rusqlite::Connection::open(&h2.db_path).unwrap();
            let ann_cnt: i64 = conn
                .query_row("SELECT COUNT(*) FROM annotations", [], |r| r.get(0))
                .unwrap();
            let edge_cnt: i64 = conn
                .query_row("SELECT COUNT(*) FROM semantic_edges", [], |r| r.get(0))
                .unwrap();
            assert_eq!(ann_cnt, 1);
            assert_eq!(edge_cnt, 1);
        }

        let _ = fs::remove_dir_all(&base);
    }
}
