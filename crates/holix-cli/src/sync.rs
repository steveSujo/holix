use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, UNIX_EPOCH};

use holix_rs::persist::{content_hash_64, save_snapshot};

use crate::mcp::{
    collect_files, ingest_single_file_into_snapshot, normalize_asset_uri, workspace_root_from_db,
    ServeCache,
};

/// Returns file modification time in milliseconds since `UNIX_EPOCH` (`0` on error).
pub fn file_mtime_ms(path: &Path) -> u64 {
    std::fs::metadata(path)
        .ok()
        .and_then(|m| m.modified().ok())
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .and_then(|d| u64::try_from(d.as_millis()).ok())
        .unwrap_or(0)
}

/// Lazily stats tracked assets and walks `roots` on the local workspace, re-indexing only changed/new/deleted files.
pub fn sync_dirty_assets(
    cache: &mut ServeCache,
    db_path: &Path,
    cooldown: Duration,
) -> Result<bool, String> {
    if !cooldown.is_zero() {
        if let Some(last) = cache.last_sync {
            if last.elapsed() < cooldown {
                return Ok(false);
            }
        }
    }
    cache.last_sync = Some(Instant::now());

    let tracked: Vec<(u64, String, u64, u64, u64, bool)> = cache
        .snap
        .assets
        .iter()
        .map(|(&aid, (a, hash))| {
            (
                aid,
                a.uri.clone(),
                a.mtime_ms,
                a.payload_len,
                *hash,
                a.immutable,
            )
        })
        .collect();

    let ws_root = workspace_root_from_db(db_path);
    let mut dirty = false;
    let mut tracked_uris: HashSet<String> = HashSet::with_capacity(tracked.len() * 2);

    for (aid, uri, old_mtime, old_len, old_hash, immutable) in tracked {
        if immutable {
            tracked_uris.insert(uri);
            continue;
        }
        let p_buf = if Path::new(&uri).is_relative() {
            ws_root.join(&uri)
        } else {
            PathBuf::from(&uri)
        };
        let p = p_buf.as_path();
        let abs_uri = normalize_asset_uri(p, None);
        let meta = match std::fs::metadata(p) {
            Ok(m) => m,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                cache.snap.drop_asset(aid);
                dirty = true;
                continue;
            }
            Err(_) => {
                tracked_uris.insert(uri);
                tracked_uris.insert(abs_uri);
                continue;
            }
        };

        let cur_len = meta.len();
        let cur_mtime = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .and_then(|d| u64::try_from(d.as_millis()).ok())
            .unwrap_or(0);

        if cur_mtime == old_mtime && cur_len == old_len {
            tracked_uris.insert(uri);
            tracked_uris.insert(abs_uri);
            continue;
        }

        let bytes = match std::fs::read(p) {
            Ok(b) => b,
            Err(_) => {
                tracked_uris.insert(uri);
                tracked_uris.insert(abs_uri);
                continue;
            }
        };
        if bytes.is_empty() {
            cache.snap.drop_asset(aid);
            dirty = true;
            continue;
        }

        let cur_hash = content_hash_64(&bytes);
        if cur_hash == old_hash {
            if let Some((rec, _)) = cache.snap.assets.get_mut(&aid) {
                rec.mtime_ms = cur_mtime;
            }
            dirty = true;
            tracked_uris.insert(uri);
            tracked_uris.insert(abs_uri);
        } else {
            cache.snap.drop_asset(aid);
            ingest_single_file_into_snapshot(
                &mut cache.snap,
                p,
                uri.clone(),
                Some(aid),
                &bytes,
                cur_mtime,
            )?;
            dirty = true;
            tracked_uris.insert(uri);
            tracked_uris.insert(abs_uri);
        }
    }

    let roots: Vec<String> = cache.snap.roots.iter().cloned().collect();
    for root in roots {
        let root_path = Path::new(&root);
        if !root_path.is_dir() {
            continue;
        }
        let mut files: Vec<PathBuf> = Vec::new();
        if collect_files(root_path, &mut files).is_err() {
            continue;
        }
        files.sort();
        for file_path in files {
            let uri = normalize_asset_uri(&file_path, Some(&ws_root));
            let abs_uri = normalize_asset_uri(&file_path, None);
            if tracked_uris.contains(&uri) || tracked_uris.contains(&abs_uri) {
                continue;
            }
            let Ok(bytes) = std::fs::read(&file_path) else {
                continue;
            };
            if bytes.is_empty() {
                continue;
            }
            let mtime_ms = file_mtime_ms(&file_path);
            ingest_single_file_into_snapshot(
                &mut cache.snap,
                &file_path,
                uri.clone(),
                None,
                &bytes,
                mtime_ms,
            )?;
            tracked_uris.insert(uri);
            tracked_uris.insert(abs_uri);
            dirty = true;
        }
    }

    if dirty {
        save_snapshot(db_path, &cache.snap).map_err(|e| format!("{e:?}"))?;
        cache.refresh_after_save(db_path)?;
    }

    Ok(dirty)
}

/// Stats a single `asset_id` before hydration, returning `Ok(true)` if the file changed or vanished.
pub fn sync_single_asset(
    cache: &mut ServeCache,
    db_path: &Path,
    asset_id: u64,
) -> Result<bool, String> {
    let Some((uri, old_mtime, old_len, old_hash, immutable)) = cache
        .snap
        .assets
        .get(&asset_id)
        .map(|(a, h)| (a.uri.clone(), a.mtime_ms, a.payload_len, *h, a.immutable))
    else {
        return Ok(false);
    };
    if immutable {
        return Ok(false);
    }

    let ws_root = workspace_root_from_db(db_path);
    let p_buf = if Path::new(&uri).is_relative() {
        ws_root.join(&uri)
    } else {
        PathBuf::from(&uri)
    };
    let p = p_buf.as_path();
    let meta = match std::fs::metadata(p) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            cache.snap.drop_asset(asset_id);
            save_snapshot(db_path, &cache.snap).map_err(|e| format!("{e:?}"))?;
            cache.refresh_after_save(db_path)?;
            return Ok(true);
        }
        Err(e) => return Err(e.to_string()),
    };

    let cur_len = meta.len();
    let cur_mtime = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .and_then(|d| u64::try_from(d.as_millis()).ok())
        .unwrap_or(0);

    if cur_mtime == old_mtime && cur_len == old_len {
        return Ok(false);
    }

    let bytes = std::fs::read(p).map_err(|e| e.to_string())?;
    if bytes.is_empty() {
        cache.snap.drop_asset(asset_id);
        save_snapshot(db_path, &cache.snap).map_err(|e| format!("{e:?}"))?;
        cache.refresh_after_save(db_path)?;
        return Ok(true);
    }

    let cur_hash = content_hash_64(&bytes);
    if cur_hash == old_hash {
        if let Some((rec, _)) = cache.snap.assets.get_mut(&asset_id) {
            rec.mtime_ms = cur_mtime;
        }
        save_snapshot(db_path, &cache.snap).map_err(|e| format!("{e:?}"))?;
        cache.refresh_after_save(db_path)?;
        return Ok(false);
    }

    cache.snap.drop_asset(asset_id);
    ingest_single_file_into_snapshot(&mut cache.snap, p, uri, Some(asset_id), &bytes, cur_mtime)?;
    save_snapshot(db_path, &cache.snap).map_err(|e| format!("{e:?}"))?;
    cache.refresh_after_save(db_path)?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use serde_json::json;

    use super::sync_dirty_assets;
    use crate::mcp::{handle_tool_call, ingest_path_into_snapshot, ServeCache};
    use holix_rs::persist::save_snapshot;

    #[test]
    fn discover_auto_syncs_edited_and_deleted_files() {
        let base = std::env::temp_dir().join("holix_m8_sync_discover_test");
        let _ = std::fs::remove_dir_all(&base);
        let src_dir = base.join("src");
        std::fs::create_dir_all(&src_dir).unwrap();
        let file_a = src_dir.join("a.rs");
        let file_b = src_dir.join("b.rs");
        std::fs::write(&file_a, "pub fn alpha_old() -> u32 { 1 }\n").unwrap();
        std::fs::write(&file_b, "pub fn beta_keep() -> u32 { 2 }\n").unwrap();

        let db_path = base.join(".holix").join("index.db");
        let mut cache = ServeCache::default();
        let (ingested, _) = ingest_path_into_snapshot(&mut cache.snap, &src_dir).unwrap();
        assert_eq!(ingested, 2);
        save_snapshot(&db_path, &cache.snap).unwrap();
        cache.refresh_after_save(&db_path).unwrap();

        // Edit file_a and delete file_b on disk without calling holix_ingest.
        std::fs::write(&file_a, "pub fn alpha_new() -> u32 { 99 }\n").unwrap();
        std::fs::remove_file(&file_b).unwrap();

        let changed = sync_dirty_assets(&mut cache, &db_path, Duration::ZERO).unwrap();
        assert!(changed);

        let res = handle_tool_call(
            &db_path,
            &mut cache,
            "holix_discover",
            &json!({ "query": "alpha_new", "max_token_budget": 256 }),
        )
        .unwrap();
        let projs = res["projections"].as_array().unwrap();
        assert!(!projs.is_empty());
        assert!(projs.iter().any(|p| p["label"].as_str().unwrap_or("").contains("alpha_new")));

        let deleted = handle_tool_call(
            &db_path,
            &mut cache,
            "holix_discover",
            &json!({ "query": "beta_keep", "max_token_budget": 256 }),
        )
        .unwrap();
        assert_eq!(deleted["projections"].as_array().unwrap().len(), 0);

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn hydrate_returns_stale_projection_reindexed_on_disk_edit() {
        let base = std::env::temp_dir().join("holix_m8_sync_hydrate_test");
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        let file_a = base.join("lib.rs");
        std::fs::write(&file_a, "pub fn old_sig() {}\n").unwrap();

        let db_path = base.join(".holix").join("index.db");
        let mut cache = ServeCache::default();
        ingest_path_into_snapshot(&mut cache.snap, &file_a).unwrap();
        save_snapshot(&db_path, &cache.snap).unwrap();
        cache.refresh_after_save(&db_path).unwrap();

        let disc = handle_tool_call(
            &db_path,
            &mut cache,
            "holix_discover",
            &json!({ "query": "old_sig", "max_token_budget": 256 }),
        )
        .unwrap();
        let proj_id = disc["projections"][0]["proj_id"].as_u64().unwrap();

        // Modify file on disk (same or different length) without re-ingesting.
        std::fs::write(&file_a, "pub fn new_sig() {}\n").unwrap();

        let err = handle_tool_call(
            &db_path,
            &mut cache,
            "holix_hydrate",
            &json!({ "proj_id": proj_id }),
        )
        .unwrap_err();
        assert!(err.contains("StaleProjectionReindexed"), "got: {err}");

        // Re-discover now sees new_sig.
        let disc2 = handle_tool_call(
            &db_path,
            &mut cache,
            "holix_discover",
            &json!({ "query": "new_sig", "max_token_budget": 256 }),
        )
        .unwrap();
        assert!(!disc2["projections"].as_array().unwrap().is_empty());

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn ingest_relative_and_sync_dirty_assets_produces_no_duplicate_assets() {
        let base = std::env::temp_dir().join("holix_m8_sync_no_dup_test");
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(base.join("src")).unwrap();
        let file_a = base.join("src").join("lib.rs");
        std::fs::write(&file_a, "pub fn unique_asset() -> u32 { 7 }\n").unwrap();

        let db_path = base.join(".holix").join("index.db");
        let mut cache = ServeCache::default();
        let (ingested, _) =
            crate::mcp::ingest_path_into_snapshot_in_root(&mut cache.snap, &base, Some(&base))
                .unwrap();
        assert_eq!(ingested, 1);
        assert_eq!(cache.snap.assets.len(), 1);
        let uri = cache.snap.assets.values().next().unwrap().0.uri.clone();
        assert_eq!(uri, "src/lib.rs");
        save_snapshot(&db_path, &cache.snap).unwrap();
        cache.refresh_after_save(&db_path).unwrap();

        let changed = sync_dirty_assets(&mut cache, &db_path, Duration::ZERO).unwrap();
        assert!(!changed);
        assert_eq!(cache.snap.assets.len(), 1);

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn sync_skips_immutable_assets_without_filesystem_path() {
        use std::collections::BTreeMap;
        use holix_rs::ingest_bytes;

        let base = std::env::temp_dir().join("holix_m10_sync_immutable_test");
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        let db_path = base.join(".holix").join("index.db");

        let mut cache = ServeCache::default();
        ingest_bytes(
            &mut cache.snap,
            "s3-virtual/cust-1/contract.md".to_string(),
            Some("s3://bucket/sha256-abc".to_string()),
            "md",
            b"# Contract\nTerms apply.",
            true,
            BTreeMap::new(),
        )
        .unwrap();
        save_snapshot(&db_path, &cache.snap).unwrap();
        cache.refresh_after_save(&db_path).unwrap();

        let changed = sync_dirty_assets(&mut cache, &db_path, Duration::ZERO).unwrap();
        assert!(!changed);
        assert_eq!(cache.snap.assets.len(), 1);
        assert_eq!(
            cache.snap.assets.values().next().unwrap().0.locator.as_deref(),
            Some("s3://bucket/sha256-abc")
        );

        let _ = std::fs::remove_dir_all(&base);
    }
}
