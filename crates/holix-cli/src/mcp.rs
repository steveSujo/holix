use std::collections::BTreeMap;
use std::fs::File;
use std::io::{BufRead, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use holix_core_verified::coords::{Coordinate, Modality};
use holix_core_verified::lattice::{EdgeRole, NodeRefCore};
use holix_core_verified::retrieval::{MetadataFilterCore, RetrievalQueryCore};
use holix_rs::blackboard::{retrieve_context_filtered, BlackboardEntry};
use holix_rs::hydrate::{hydrate_span_bounds, HydrateError, DEFAULT_MAX_HYDRATE_BYTES};
use holix_rs::ingest::{ingest_markdown_or_code, ingest_yaml};
use holix_rs::lattice_index::{ConceptLatticeIndex, ConceptNode};
use holix_rs::persist::{
    content_hash_64, load_snapshot, load_snapshot_readonly, save_snapshot, IndexSnapshot,
    StreamingHash64,
};
use holix_rs::store::{FoldedProjection, IndexStore};

use crate::registry::{
    global_registry_path, load_merged_mounts, local_mounts_path, normalize_mount_path,
};
use crate::uri::{
    format_concept_ref, format_projection_ref, normalize_rel_path, parse_uri, resolve_uri,
    ResolvedTarget, HolixUri,
};

fn holix_timing_enabled() -> bool {
    std::env::var("HOLIX_TIMING").as_deref() == Ok("1")
}

fn format_candidate_embed_text(uri: &str, label: &str, callees: Option<&str>) -> String {
    if label.starts_with("outline:") {
        return label.to_string();
    }
    let file_stem = Path::new(uri)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("");
    let (head, doc_text) = match label.split_once(" — ") {
        Some((h, d)) => (h.trim(), Some(d.trim())),
        None => (label.trim(), None),
    };
    let (parent_name, symbol_name) = match head.split_once("::") {
        Some((p, s)) => (Some(p.trim()), s.trim()),
        None => (None, head),
    };
    let calls: Vec<String> = callees
        .unwrap_or("")
        .split_whitespace()
        .map(ToString::to_string)
        .collect();
    let formatted = crate::format_embed_text(file_stem, parent_name, symbol_name, doc_text, &calls);
    if formatted.is_empty() {
        label.to_string()
    } else {
        formatted
    }
}

#[derive(Debug, Deserialize)]
struct JsonRpcRequest {
    #[allow(dead_code)]
    jsonrpc: Option<String>,
    id: Option<Value>,
    method: String,
    #[serde(default)]
    params: Value,
}

#[derive(Debug, Serialize)]
struct JsonRpcResponse {
    jsonrpc: &'static str,
    id: Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    result: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<JsonRpcError>,
}

#[derive(Debug, Serialize)]
struct JsonRpcError {
    code: i32,
    message: String,
}

fn ok_resp(id: Value, result: Value) -> JsonRpcResponse {
    JsonRpcResponse {
        jsonrpc: "2.0",
        id,
        result: Some(result),
        error: None,
    }
}

fn err_resp(id: Value, code: i32, message: impl Into<String>) -> JsonRpcResponse {
    JsonRpcResponse {
        jsonrpc: "2.0",
        id,
        result: None,
        error: Some(JsonRpcError {
            code,
            message: message.into(),
        }),
    }
}

pub(crate) fn collect_files_with_options(
    path: &Path,
    out: &mut Vec<PathBuf>,
    opts: &holix_rs::ingest::IngestOptions,
) -> std::io::Result<()> {
    if holix_rs::ingest::should_exclude_path(path, opts) {
        return Ok(());
    }
    if path.is_file() {
        out.push(path.to_path_buf());
        return Ok(());
    }
    if path.is_dir() {
        for entry in std::fs::read_dir(path)? {
            let entry = entry?;
            let p = entry.path();
            if p.is_dir()
                && p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n == "HolixGenerated" || n.starts_with('.'))
            {
                continue;
            }
            collect_files_with_options(&p, out, opts)?;
        }
    }
    Ok(())
}

pub(crate) fn collect_files(path: &Path, out: &mut Vec<PathBuf>) -> std::io::Result<()> {
    collect_files_with_options(path, out, &holix_rs::ingest::IngestOptions::default())
}

/// Normalizes `file_path` to a workspace-root-relative forward-slash URI when inside `workspace_root`,
/// falling back to a canonicalized forward-slash absolute path otherwise.
pub(crate) fn normalize_asset_uri(file_path: &Path, workspace_root: Option<&Path>) -> String {
    let norm_file = normalize_mount_path(file_path)
        .unwrap_or_else(|_| file_path.to_string_lossy().replace('\\', "/"));
    if let Some(root) = workspace_root {
        if let Ok(norm_root) = normalize_mount_path(root) {
            let prefix = format!("{}/", norm_root.trim_end_matches('/'));
            if let Some(rel) = norm_file.strip_prefix(&prefix) {
                return rel.to_string();
            }
        }
    }
    norm_file
}

/// Ingests one already-read file into `snap`, assigning `forced_asset_id` or a fresh ID.
pub(crate) fn ingest_single_file_into_snapshot(
    snap: &mut IndexSnapshot,
    file_path: &Path,
    uri: String,
    forced_asset_id: Option<u64>,
    bytes: &[u8],
    mtime_ms: u64,
) -> Result<(), String> {
    let mut next_asset_id = snap
        .assets
        .keys()
        .next_back()
        .copied()
        .unwrap_or(0)
        .saturating_add(1);
    let mut next_proj_id = snap
        .projections
        .keys()
        .next_back()
        .copied()
        .unwrap_or(0)
        .saturating_add(1);
    ingest_single_file_with_ids(
        snap,
        file_path,
        uri,
        forced_asset_id,
        &mut next_asset_id,
        &mut next_proj_id,
        bytes,
        mtime_ms,
    )
    .map(|_| ())
}

#[allow(clippy::too_many_arguments)]
fn ingest_single_file_with_ids(
    snap: &mut IndexSnapshot,
    file_path: &Path,
    uri: String,
    forced_asset_id: Option<u64>,
    next_asset_id: &mut u64,
    next_proj_id: &mut u32,
    bytes: &[u8],
    mtime_ms: u64,
) -> Result<u64, String> {
    let hash = content_hash_64(bytes);
    let mut store = holix_rs::store::IndexStore::new();
    let asset_id = match forced_asset_id {
        Some(aid) => aid,
        None => {
            let aid = *next_asset_id;
            *next_asset_id = aid.saturating_add(1);
            aid
        }
    };

    let is_pdf = file_path
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("pdf"));

    let new_ids = if is_pdf {
        match holix_rs::ingest::ingest_pdf_text_pages(
            &mut store,
            asset_id,
            uri.clone(),
            2,
            bytes,
            next_proj_id,
        ) {
            Ok(ids) => ids,
            Err(_) => {
                // Fail closed with an OpaqueTransport marker when a PDF lacks valid page tables.
                store
                    .register_asset(holix_rs::store::AssetRecord {
                        asset_id,
                        modality: Modality::Pdf,
                        payload_len: bytes.len() as u64,
                        uri: uri.clone(),
                        mtime_ms,
                        locator: None,
                        immutable: false,
                        tags: std::collections::BTreeMap::new(),
                    })
                    .map_err(|e| format!("{e:?}"))?;
                let proj_id = *next_proj_id;
                *next_proj_id = proj_id.saturating_add(1);
                store
                    .insert_projection(FoldedProjection {
                        id: proj_id,
                        asset_id,
                        modality: Modality::Pdf,
                        extractor_id: 2,
                        coord: Coordinate::BinarySpan {
                            byte_offset: 0,
                            length: bytes.len() as u64,
                        },
                        layer_tokens: vec![16],
                        kinds: vec![holix_core_verified::tokens::TokenKind::OpaqueTransport],
                        label: format!(
                            "pdf:{} [invalid/opaque] ({} bytes)",
                            file_path.file_name().and_then(|n| n.to_str()).unwrap_or("doc.pdf"),
                            bytes.len()
                        ),
                    })
                    .map_err(|e| format!("{e:?}"))?;
                vec![proj_id]
            }
        }
    } else if let Some(ext) = file_path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase())
        .filter(|e| matches!(e.as_str(), "csv" | "xlsx" | "eml" | "lean"))
    {
        let aid = holix_rs::ingest::ingest_bytes_with_ids(
            snap,
            uri,
            None,
            &ext,
            bytes,
            false,
            std::collections::BTreeMap::new(),
            Some(asset_id),
            next_asset_id,
            next_proj_id,
        )
        .map_err(|e| format!("{e:?}"))?;
        if let Some((asset, _)) = snap.assets.get_mut(&aid) {
            asset.mtime_ms = mtime_ms;
        }
        return Ok(aid);
    } else if file_path
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("yml") || e.eq_ignore_ascii_case("yaml"))
    {
        let text = String::from_utf8_lossy(bytes);
        ingest_yaml(
            &mut store,
            asset_id,
            uri.clone(),
            1,
            &text,
            next_proj_id,
        )
        .map_err(|e| format!("{e:?}"))?
    } else {
        let text = String::from_utf8_lossy(bytes);
        ingest_markdown_or_code(
            &mut store,
            asset_id,
            uri.clone(),
            Modality::Text,
            1,
            &text,
            next_proj_id,
        )
        .map_err(|e| format!("{e:?}"))?
    };

    if let Some(mut asset) = store.asset(asset_id).cloned() {
        asset.mtime_ms = mtime_ms;
        snap.assets.insert(asset_id, (asset, hash));
    }
    for pid in new_ids {
        if let Some(proj) = store.projection(pid) {
            snap.projections.insert(pid, proj.clone());
        }
    }
    Ok(asset_id)
}

/// Ingests a file or directory into `snap`, skipping excluded globs and unchanged files.
pub(crate) fn ingest_path_into_snapshot_with_options(
    snap: &mut IndexSnapshot,
    target: &Path,
    workspace_root: Option<&Path>,
    opts: &holix_rs::ingest::IngestOptions,
) -> Result<(usize, usize), String> {
    if !target.exists() {
        return Err(format!("path does not exist: {}", target.display()));
    }
    if target.is_dir() {
        if let Ok(norm_root) = crate::registry::normalize_mount_path(target) {
            snap.roots.insert(norm_root);
        }
    }
    let mut files = Vec::new();
    collect_files_with_options(target, &mut files, opts).map_err(|e| e.to_string())?;
    files.sort();
    if target.is_dir() {
        let present_uris: std::collections::HashSet<String> = files
            .iter()
            .filter(|f| !holix_rs::ingest::should_exclude_path(f, opts))
            .map(|f| normalize_asset_uri(f, workspace_root))
            .collect();
        let norm_target = crate::registry::normalize_mount_path(target).ok();
        let norm_ws = workspace_root.and_then(|r| crate::registry::normalize_mount_path(r).ok());
        let is_ws_root = norm_target.is_some() && norm_target == norm_ws;
        let target_prefix = if is_ws_root {
            norm_target.map(|r| format!("{}/", r.trim_end_matches('/')))
        } else {
            let u = normalize_asset_uri(target, workspace_root);
            Some(format!("{}/", u.trim_end_matches('/')))
        };
        let stale_aids: Vec<u64> = snap
            .assets
            .iter()
            .filter_map(|(&aid, (asset, _))| {
                let uri = asset.uri.as_str();
                let under_target = if is_ws_root {
                    let is_abs = uri.starts_with('/')
                        || (uri.len() >= 3 && uri.as_bytes()[1] == b':' && uri.as_bytes()[2] == b'/');
                    !is_abs || target_prefix.as_deref().is_some_and(|p| uri.starts_with(p))
                } else {
                    target_prefix.as_deref().is_some_and(|p| uri.starts_with(p))
                };
                if under_target && !present_uris.contains(uri) {
                    Some(aid)
                } else {
                    None
                }
            })
            .collect();
        for aid in stale_aids {
            snap.drop_asset(aid);
        }
    }
    ingest_paths_into_snapshot(snap, &files, workspace_root, opts)
}

/// Selectively ingests an explicit `&[PathBuf]` subset into `snap` without scanning directories.
pub fn ingest_paths_into_snapshot(
    snap: &mut IndexSnapshot,
    paths: &[PathBuf],
    workspace_root: Option<&Path>,
    opts: &holix_rs::ingest::IngestOptions,
) -> Result<(usize, usize), String> {
    let mut ingested = 0usize;
    let mut skipped = 0usize;
    let mut uri_to_id: std::collections::HashMap<String, u64> = snap
        .assets
        .values()
        .map(|(a, _)| (a.uri.clone(), a.asset_id))
        .collect();
    let mut next_asset_id = snap
        .assets
        .keys()
        .next_back()
        .copied()
        .unwrap_or(0)
        .saturating_add(1);
    let mut next_proj_id = snap
        .projections
        .keys()
        .next_back()
        .copied()
        .unwrap_or(0)
        .saturating_add(1);

    for file_path in paths {
        if holix_rs::ingest::should_exclude_path(file_path, opts) {
            continue;
        }
        let uri = normalize_asset_uri(file_path, workspace_root);
        let meta = std::fs::metadata(file_path).map_err(|e| e.to_string())?;
        let file_len = meta.len();
        if file_len == 0 {
            continue;
        }
        let mtime_ms = crate::sync::file_mtime_ms(file_path);
        let existing_id = uri_to_id.get(&uri).copied();

        if let Some(aid) = existing_id {
            if let Some((asset, _)) = snap.assets.get(&aid) {
                if mtime_ms > 0 && asset.mtime_ms == mtime_ms && asset.payload_len == file_len {
                    skipped += 1;
                    continue;
                }
            }
        }

        let bytes = std::fs::read(file_path).map_err(|e| e.to_string())?;
        if bytes.is_empty() {
            continue;
        }
        let hash = content_hash_64(&bytes);
        if let Some(aid) = existing_id {
            if snap.is_unchanged(aid, hash) {
                skipped += 1;
                continue;
            }
            snap.drop_asset(aid);
        }

        let assigned_id = ingest_single_file_with_ids(
            snap,
            file_path,
            uri.clone(),
            existing_id,
            &mut next_asset_id,
            &mut next_proj_id,
            &bytes,
            mtime_ms,
        )?;
        if existing_id.is_none() {
            uri_to_id.insert(uri, assigned_id);
        }
        ingested += 1;
    }

    Ok((ingested, skipped))
}

/// Ingests a file or directory into `snap`, normalizing URIs relative to `workspace_root` when inside it.
pub(crate) fn ingest_path_into_snapshot_in_root(
    snap: &mut IndexSnapshot,
    target: &Path,
    workspace_root: Option<&Path>,
) -> Result<(usize, usize), String> {
    ingest_path_into_snapshot_with_options(
        snap,
        target,
        workspace_root,
        &holix_rs::ingest::IngestOptions::default(),
    )
}

/// Ingests a file or directory into `snap`, skipping unchanged content hashes.
pub fn ingest_path_into_snapshot(snap: &mut IndexSnapshot, target: &Path) -> Result<(usize, usize), String> {
    let cwd = std::env::current_dir().ok();
    ingest_path_into_snapshot_in_root(snap, target, cwd.as_deref())
}

fn load_or_default(db_path: &Path) -> Result<IndexSnapshot, String> {
    if db_path.exists() {
        load_snapshot(db_path).map_err(|e| format!("{e:?}"))
    } else {
        Ok(IndexSnapshot::default())
    }
}

type DbStamp = (Option<SystemTime>, Option<SystemTime>);

#[derive(Default)]
pub(crate) struct ServeCache {
    loaded: bool,
    stamp: Option<DbStamp>,
    pub(crate) last_sync: Option<Instant>,
    pub(crate) snap: IndexSnapshot,
    pub(crate) store: IndexStore,
    pub(crate) lattice: ConceptLatticeIndex,
    pub(crate) router: Option<holix_rs::semantic::OrionRouter>,
    router_stamp: Option<DbStamp>,
    embedder: Option<(String, std::sync::Arc<dyn holix_rs::semantic::Embedder>)>,
    pinned_dim: Option<usize>,
    warned_missing: bool,
}

fn db_stamp(db_path: &Path) -> DbStamp {
    let wal_path = PathBuf::from(format!("{}-wal", db_path.display()));
    let mtime = |p: &Path| std::fs::metadata(p).and_then(|m| m.modified()).ok();
    (mtime(db_path), mtime(&wal_path))
}

impl ServeCache {
    fn ensure_loaded(&mut self, db_path: &Path) -> Result<(), String> {
        let current = db_stamp(db_path);
        if self.loaded && self.stamp.as_ref() == Some(&current) {
            return Ok(());
        }
        let t0 = std::time::Instant::now();
        let snap = load_or_default(db_path)?;
        let (store, lattice, _, _) = snap.restore().map_err(|e| format!("{e:?}"))?;
        if holix_timing_enabled() {
            eprintln!(
                "[holix-timing] open_sqlite_ms={:.2}",
                t0.elapsed().as_secs_f64() * 1000.0
            );
        }
        self.snap = snap;
        self.store = store;
        self.lattice = lattice;
        self.stamp = Some(current);
        self.loaded = true;
        Ok(())
    }

    pub(crate) fn refresh_after_save(&mut self, db_path: &Path) -> Result<(), String> {
        let (store, lattice, _, _) = self.snap.restore().map_err(|e| format!("{e:?}"))?;
        self.store = store;
        self.lattice = lattice;
        self.stamp = Some(db_stamp(db_path));
        self.loaded = true;
        Ok(())
    }

    pub(crate) fn refresh_router(&mut self, db_path: &Path) {
        let vdb_path = db_path
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .join("router.vdb");
        if !vdb_path.exists() {
            self.router = None;
            self.router_stamp = None;
            return;
        }
        let delta_path = PathBuf::from(format!("{}.delta", vdb_path.display()));
        let mtime = |p: &Path| std::fs::metadata(p).and_then(|m| m.modified()).ok();
        let current = (mtime(&vdb_path), mtime(&delta_path));
        if self.router.is_some() && self.router_stamp.as_ref() == Some(&current) {
            return;
        }
        let t0 = std::time::Instant::now();
        self.router = holix_rs::semantic::OrionRouter::open(&vdb_path).ok();
        if let Some(ref router) = self.router {
            if let Ok(Some(mean)) = holix_rs::persist::load_corpus_mean(db_path) {
                router.set_depth0_metadata(Vec::new(), Some(mean));
            }
        }
        if holix_timing_enabled() {
            eprintln!(
                "[holix-timing] open_router_ms={:.2}",
                t0.elapsed().as_secs_f64() * 1000.0
            );
        }
        self.router_stamp = self.router.as_ref().map(|_| current);
    }

    pub(crate) fn resolve_embedder(
        &mut self,
        db_path: &Path,
    ) -> (std::sync::Arc<dyn holix_rs::semantic::Embedder>, usize) {
        let pinned = crate::model_cfg::read_pinned_manifest(db_path);
        let pinned_id = pinned
            .as_ref()
            .map(|m| m.embedder_id.clone())
            .unwrap_or_else(|| "feature_hash:64".to_string());
        let router_dim = pinned.as_ref().map(|m| m.embedder_dim).unwrap_or(64);
        if let Some((cached_id, cached)) = &self.embedder {
            if cached_id == &pinned_id {
                return (
                    std::sync::Arc::clone(cached),
                    self.pinned_dim.unwrap_or(router_dim),
                );
            }
        }
        let (embedder, warning) = crate::model_cfg::load_embedder_offline(&pinned_id);
        if let Some(w) = warning {
            if !self.warned_missing {
                eprintln!("{w}");
                self.warned_missing = true;
            }
        }
        self.pinned_dim = Some(router_dim);
        self.embedder = Some((pinned_id, std::sync::Arc::clone(&embedder)));
        (embedder, router_dim)
    }
}

pub(crate) fn workspace_root_from_db(db_path: &Path) -> PathBuf {
    if db_path.file_name().and_then(|s| s.to_str()) == Some("index.db") {
        if let Some(dot_holix) = db_path.parent() {
            if dot_holix.file_name().and_then(|s| s.to_str()) == Some(".holix") {
                if let Some(root) = dot_holix.parent() {
                    if !root.as_os_str().is_empty() {
                        return root.to_path_buf();
                    }
                    return PathBuf::from(".");
                }
            }
        }
    }
    if let Some(parent) = db_path.parent() {
        if !parent.as_os_str().is_empty() {
            return parent.to_path_buf();
        }
    }
    std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
}

pub(crate) struct RepoRuntime {
    pub(crate) alias: String,
    pub(crate) root: PathBuf,
    pub(crate) db_path: PathBuf,
    #[allow(dead_code)]
    pub(crate) readonly: bool,
    pub(crate) cache: ServeCache,
}

impl RepoRuntime {
    fn ensure_loaded(&mut self) -> Result<(), String> {
        if self.alias == "local" {
            return self.cache.ensure_loaded(&self.db_path);
        }
        let current = db_stamp(&self.db_path);
        if self.cache.loaded && self.cache.stamp.as_ref() == Some(&current) {
            return Ok(());
        }
        if !self.db_path.exists() {
            return Err(format!(
                "mounted repo '{}' index not found at {}",
                self.alias,
                self.db_path.display()
            ));
        }
        let snap = load_snapshot_readonly(&self.db_path).map_err(|e| format!("{e:?}"))?;
        let (store, lattice, _, _) = snap.restore().map_err(|e| format!("{e:?}"))?;
        self.cache.snap = snap;
        self.cache.store = store;
        self.cache.lattice = lattice;
        self.cache.stamp = Some(current);
        self.cache.loaded = true;
        Ok(())
    }
}

pub(crate) struct FederatedCache {
    pub(crate) local: RepoRuntime,
    pub(crate) mounts: BTreeMap<String, RepoRuntime>,
    mounts_loaded: bool,
    mount_stamp: DbStamp,
}

impl FederatedCache {
    fn new(db_path: &Path) -> Self {
        Self {
            local: RepoRuntime {
                alias: "local".to_string(),
                root: workspace_root_from_db(db_path),
                db_path: db_path.to_path_buf(),
                readonly: false,
                cache: ServeCache::default(),
            },
            mounts: BTreeMap::new(),
            mounts_loaded: false,
            mount_stamp: (None, None),
        }
    }

    fn refresh_mounts(&mut self) -> Result<(), String> {
        let global_path = global_registry_path();
        let local_path = local_mounts_path(&self.local.root);
        let mtime = |p: &Path| std::fs::metadata(p).and_then(|m| m.modified()).ok();
        let current_stamp = (
            global_path.as_deref().and_then(mtime),
            mtime(&local_path),
        );
        if self.mounts_loaded && self.mount_stamp == current_stamp {
            return Ok(());
        }
        let entries = load_merged_mounts(global_path.as_deref(), &local_path)?;
        let mut next = BTreeMap::new();
        for (alias, entry) in entries {
            let db_path = entry.db_path();
            let root = entry.root_path();
            let runtime = match self.mounts.remove(&alias) {
                Some(mut existing) if existing.db_path == db_path => {
                    existing.root = root;
                    existing.readonly = entry.readonly;
                    existing
                }
                _ => RepoRuntime {
                    alias: alias.clone(),
                    root,
                    db_path,
                    readonly: entry.readonly,
                    cache: ServeCache::default(),
                },
            };
            next.insert(alias, runtime);
        }
        self.mounts = next;
        self.mount_stamp = current_stamp;
        self.mounts_loaded = true;
        Ok(())
    }
}

fn repo_relative_uri(repo_root: &Path, asset_uri: &str) -> String {
    let norm_uri = asset_uri.replace('\\', "/");
    let norm_root = normalize_mount_path(repo_root)
        .unwrap_or_else(|_| repo_root.to_string_lossy().replace('\\', "/"));
    let root_trimmed = norm_root.trim_end_matches('/');
    let stripped = if !root_trimmed.is_empty() && norm_uri.starts_with(root_trimmed) {
        let rest = &norm_uri[root_trimmed.len()..];
        rest.strip_prefix('/').unwrap_or(rest)
    } else {
        norm_uri.as_str()
    };
    normalize_rel_path(stripped)
}

fn truncate_summary(text: &str, max_chars: usize) -> String {
    let clean = text
        .lines()
        .next()
        .unwrap_or("")
        .trim();
    if clean.chars().count() <= max_chars {
        return clean.to_string();
    }
    let prefix: String = clean.chars().take(max_chars.saturating_sub(3)).collect();
    format!("{prefix}...")
}

fn coord_to_json(coord: Coordinate) -> Value {
    match coord {
        Coordinate::TextRange { start_char, end_char } => {
            json!({ "kind": "text_range", "start_char": start_char, "end_char": end_char })
        }
        Coordinate::BinarySpan { byte_offset, length } => {
            json!({ "kind": "binary_span", "byte_offset": byte_offset, "length": length })
        }
        Coordinate::PdfRegion { page, bbox } => {
            json!({ "kind": "pdf_region", "page": page, "x": bbox.x, "y": bbox.y, "width": bbox.width, "height": bbox.height })
        }
        Coordinate::MediaTimestamp { start_ms, end_ms } => {
            json!({ "kind": "media_timestamp", "start_ms": start_ms, "end_ms": end_ms })
        }
    }
}

fn projection_item_json_from_store(
    alias: &str,
    root: &Path,
    store: &IndexStore,
    p: &FoldedProjection,
    extra_unfolded: Option<Option<u32>>,
) -> Value {
    let uri = store
        .asset(p.asset_id)
        .map(|a| a.uri.as_str())
        .unwrap_or("");
    let rel_uri = repo_relative_uri(root, uri);
    let ref_uri = format_projection_ref(alias, &rel_uri, p.coord);
    let mut obj = json!({
        "proj_id": p.id,
        "asset_id": p.asset_id,
        "repo": alias,
        "ref": ref_uri,
        "uri": uri,
        "coord": coord_to_json(p.coord),
        "label": p.label,
        "layers": p.layer_tokens,
    });
    if let Some(unfolded) = extra_unfolded {
        if let Some(map) = obj.as_object_mut() {
            map.insert("unfolded_tokens".to_string(), json!(unfolded));
        }
    }
    obj
}

fn projection_item_json(
    repo: &RepoRuntime,
    p: &FoldedProjection,
    extra_unfolded: Option<Option<u32>>,
) -> Value {
    projection_item_json_from_store(&repo.alias, &repo.root, &repo.cache.store, p, extra_unfolded)
}

fn resolve_asset_file_path(repo: &RepoRuntime, asset_uri: &str) -> PathBuf {
    let p = Path::new(asset_uri);
    if p.is_absolute() {
        return p.to_path_buf();
    }
    let joined = repo.root.join(p);
    if repo.alias != "local" || joined.exists() {
        joined
    } else {
        p.to_path_buf()
    }
}

fn hydrate_coord_from_asset(
    repo_root: &Path,
    asset: &holix_rs::store::AssetRecord,
    expected_hash: Option<u64>,
    coord: Coordinate,
    discovery_mode: bool,
    max_bytes: u64,
) -> Result<Vec<u8>, String> {
    if !holix_core_verified::retrieval::allow_raw_hydration(discovery_mode) {
        return Err(format!("{:?}", HydrateError::DiscoveryModeBlocked));
    }
    let file_path = {
        let p = Path::new(&asset.uri);
        if p.is_absolute() {
            p.to_path_buf()
        } else {
            let joined = repo_root.join(p);
            if joined.exists() {
                joined
            } else {
                p.to_path_buf()
            }
        }
    };
    let mut file =
        File::open(&file_path).map_err(|e| format!("{:?}", HydrateError::Io(e.to_string())))?;
    let actual_len = file
        .metadata()
        .map_err(|e| format!("{:?}", HydrateError::Io(e.to_string())))?
        .len();
    if actual_len != asset.payload_len {
        return Err(format!("{:?}", HydrateError::StaleFileLength));
    }
    if let Some(expected_hash) = expected_hash {
        let mut hasher = StreamingHash64::default();
        let mut buf = [0u8; 8192];
        loop {
            let n = file
                .read(&mut buf)
                .map_err(|e| format!("{:?}", HydrateError::Io(e.to_string())))?;
            if n == 0 {
                break;
            }
            hasher.update(&buf[..n]);
        }
        if hasher.finish() != expected_hash {
            return Err(format!("{:?}", HydrateError::StaleContentHash));
        }
    }
    if let Coordinate::PdfRegion { page, .. } = coord {
        let page_bytes = holix_rs::ingest::extract_pdf_page_text(&file_path, page)
            .map_err(|e| format!("{e:?}"))?;
        if page_bytes.len() as u64 > max_bytes {
            return Err(format!("{:?}", HydrateError::SpanExceedsMaxBytes));
        }
        return Ok(page_bytes);
    }
    let (offset, len) = hydrate_span_bounds(coord, asset.payload_len, discovery_mode, max_bytes)
        .map_err(|e| format!("{e:?}"))?;
    file.seek(SeekFrom::Start(offset))
        .map_err(|e| format!("{:?}", HydrateError::Io(e.to_string())))?;
    let cap =
        usize::try_from(len).map_err(|_| format!("{:?}", HydrateError::SpanExceedsMaxBytes))?;
    let mut out = Vec::with_capacity(cap);
    file.take(len)
        .read_to_end(&mut out)
        .map_err(|e| format!("{:?}", HydrateError::Io(e.to_string())))?;
    Ok(out)
}

fn hydrate_from_repo(
    repo: &RepoRuntime,
    proj_id: u32,
    discovery_mode: bool,
    max_bytes: u64,
) -> Result<Vec<u8>, String> {
    if !holix_core_verified::retrieval::allow_raw_hydration(discovery_mode) {
        return Err(format!("{:?}", HydrateError::DiscoveryModeBlocked));
    }
    let proj = repo
        .cache
        .store
        .projection(proj_id)
        .ok_or_else(|| "unknown proj_id".to_string())?;
    let asset = repo
        .cache
        .store
        .asset(proj.asset_id)
        .ok_or_else(|| format!("{:?}", HydrateError::UnknownAsset))?;
    let expected_hash = repo.cache.snap.assets.get(&proj.asset_id).map(|(_, h)| *h);
    hydrate_coord_from_asset(
        &repo.root,
        asset,
        expected_hash,
        proj.coord,
        discovery_mode,
        max_bytes,
    )
}

struct TargetSelection {
    repo_arg: Option<String>,
    include_mounts: bool,
    parsed_ref: Option<HolixUri>,
}

fn parse_target_selection(args: &Value) -> Result<TargetSelection, String> {
    let repo_arg = args
        .get("repo")
        .and_then(Value::as_str)
        .map(str::to_string);
    let include_mounts = args
        .get("include_mounts")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let parsed_ref = match args.get("ref").and_then(Value::as_str) {
        Some(raw) => Some(parse_uri(raw)?),
        None => None,
    };
    if let (Some(r), Some(u)) = (&repo_arg, &parsed_ref) {
        if r != &u.repo {
            return Err(format!(
                "conflicting repo '{}' and ref repo '{}'",
                r, u.repo
            ));
        }
    }
    Ok(TargetSelection {
        repo_arg,
        include_mounts,
        parsed_ref,
    })
}

fn collect_target_aliases(
    fed: &FederatedCache,
    sel: &TargetSelection,
) -> Result<(Vec<String>, bool), String> {
    if let Some(uri) = &sel.parsed_ref {
        return Ok((vec![uri.repo.clone()], true));
    }
    if let Some(repo) = &sel.repo_arg {
        return Ok((vec![repo.clone()], true));
    }
    if sel.include_mounts {
        let mut list = vec!["local".to_string()];
        list.extend(fed.mounts.keys().cloned());
        return Ok((list, false));
    }
    Ok((vec!["local".to_string()], true))
}

fn repo_mut<'a>(fed: &'a mut FederatedCache, alias: &str) -> Result<&'a mut RepoRuntime, String> {
    if alias == "local" {
        Ok(&mut fed.local)
    } else {
        fed.mounts
            .get_mut(alias)
            .ok_or_else(|| format!("unknown mounted repo '{alias}'"))
    }
}

fn collect_concepts_and_blackboard_from_snap(
    alias: &str,
    snap: &IndexSnapshot,
    query: Option<&str>,
    asset_id: Option<u64>,
    concepts_out: &mut Vec<Value>,
    blackboard_out: &mut Vec<Value>,
) {
    const MAX_NOTES: usize = 5;
    let q_lower = query.map(str::to_ascii_lowercase);
    for (node, gist) in snap.concept_nodes.values() {
        if concepts_out.len() >= MAX_NOTES {
            break;
        }
        let matches = match &q_lower {
            Some(q) => {
                node.label.to_ascii_lowercase().contains(q)
                    || gist.to_ascii_lowercase().contains(q)
            }
            None => true,
        };
        if matches {
            concepts_out.push(json!({
                "node_id": node.node_id,
                "rank": node.rank,
                "label": node.label,
                "gist": truncate_summary(gist, 120),
                "repo": alias,
                "ref": format_concept_ref(alias, &node.label),
            }));
        }
    }
    for entry in &snap.blackboard {
        if blackboard_out.len() >= MAX_NOTES {
            break;
        }
        if let Some(aid) = asset_id {
            if entry.asset_id != Some(aid) {
                continue;
            }
        }
        let matches = match &q_lower {
            Some(q) => {
                entry.summary.to_ascii_lowercase().contains(q)
                    || entry.author.to_ascii_lowercase().contains(q)
            }
            None => true,
        };
        if matches {
            blackboard_out.push(json!({
                "author": entry.author,
                "summary": truncate_summary(&entry.summary, 120),
                "asset_id": entry.asset_id,
                "repo": alias,
            }));
        }
    }
}

fn collect_concepts_and_blackboard(
    repo: &RepoRuntime,
    query: Option<&str>,
    asset_id: Option<u64>,
    concepts_out: &mut Vec<Value>,
    blackboard_out: &mut Vec<Value>,
) {
    collect_concepts_and_blackboard_from_snap(
        &repo.alias,
        &repo.cache.snap,
        query,
        asset_id,
        concepts_out,
        blackboard_out,
    );
}

#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn handle_tool_call(
    db_path: &Path,
    cache: &mut ServeCache,
    name: &str,
    args: &Value,
) -> Result<Value, String> {
    let mut fed = FederatedCache::new(db_path);
    fed.local.cache = std::mem::take(cache);
    let res = handle_federated_tool_call(&mut fed, name, args);
    *cache = std::mem::take(&mut fed.local.cache);
    res
}

pub(crate) fn handle_federated_tool_call(
    fed: &mut FederatedCache,
    name: &str,
    args: &Value,
) -> Result<Value, String> {
    match name {
        "holix_ingest" => {
            let target = args
                .get("path")
                .and_then(Value::as_str)
                .ok_or_else(|| "missing path".to_string())?;
            let no_semantic = args
                .get("no_semantic")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            fed.local.ensure_loaded()?;
            let db_path = fed.local.db_path.clone();
            let old_proj_ids: std::collections::HashSet<u32> =
                fed.local.cache.snap.projections.keys().copied().collect();
            let old_assets: std::collections::HashMap<u64, u64> = fed
                .local
                .cache
                .snap
                .assets
                .iter()
                .map(|(&aid, (_, h))| (aid, *h))
                .collect();
            let (ingested, skipped) =
                ingest_path_into_snapshot(&mut fed.local.cache.snap, Path::new(target))?;
            let removed_asset_ids: Vec<u64> = old_assets
                .keys()
                .copied()
                .filter(|aid| !fed.local.cache.snap.assets.contains_key(aid))
                .collect();
            let dirty_asset_ids: Vec<u64> = fed
                .local
                .cache
                .snap
                .assets
                .iter()
                .filter(|(aid, (_, h))| old_assets.get(aid) != Some(h))
                .map(|(&aid, _)| aid)
                .collect();
            let removed: Vec<u32> = old_proj_ids
                .iter()
                .copied()
                .filter(|pid| !fed.local.cache.snap.projections.contains_key(pid))
                .collect();
            holix_rs::persist::save_snapshot_delta(
                &db_path,
                &fed.local.cache.snap,
                &removed_asset_ids,
                &dirty_asset_ids,
                &removed,
            )
            .map_err(|e| format!("{e:?}"))?;
            fed.local.cache.refresh_after_save(&db_path)?;
            let vectors = if no_semantic {
                0
            } else {
                let changed: Vec<u32> = fed
                    .local
                    .cache
                    .snap
                    .projections
                    .keys()
                    .copied()
                    .filter(|pid| !old_proj_ids.contains(pid))
                    .collect();
                if let Some(router) = fed.local.cache.router.as_mut() {
                    let count = crate::sync_router_delta(
                        router,
                        &fed.local.cache.snap,
                        &changed,
                        &removed,
                    )?;
                    let vdb_path = db_path
                        .parent()
                        .unwrap_or_else(|| Path::new("."))
                        .join("router.vdb");
                    let delta_path = PathBuf::from(format!("{}.delta", vdb_path.display()));
                    let mtime = |p: &Path| std::fs::metadata(p).and_then(|m| m.modified()).ok();
                    fed.local.cache.router_stamp = Some((mtime(&vdb_path), mtime(&delta_path)));
                    count
                } else {
                    let count = crate::sync_router_delta_at_path(
                        &db_path,
                        &fed.local.cache.snap,
                        &changed,
                        &removed,
                    )?
                    .1;
                    fed.local.cache.refresh_router(&db_path);
                    count
                }
            };
            Ok(json!({
                "ingested": ingested,
                "skipped": skipped,
                "assets": fed.local.cache.snap.assets.len(),
                "projections": fed.local.cache.snap.projections.len(),
                "vectors": vectors,
            }))
        }
        "holix_discover" => {
            let budget = args
                .get("max_token_budget")
                .and_then(Value::as_u64)
                .and_then(|v| u32::try_from(v).ok())
                .unwrap_or(512);
            let asset_id = args.get("asset_id").and_then(Value::as_u64);
            let query = args.get("query").and_then(Value::as_str);
            let mut required_tags = std::collections::BTreeMap::new();
            if let Some(obj) = args.get("tags").and_then(Value::as_object) {
                for (k, v) in obj {
                    if let Some(vs) = v.as_str() {
                        required_tags.insert(k.clone(), vs.to_string());
                    }
                }
            }
            let sel = parse_target_selection(args)?;
            fed.refresh_mounts()?;
            let (aliases, strict) = collect_target_aliases(fed, &sel)?;

            let mut items = Vec::new();
            let mut intersections = Vec::new();
            let mut concepts = Vec::new();
            let mut blackboard = Vec::new();
            let mut annotations_out = Vec::new();
            let mut edges_out = Vec::new();
            let mut skipped_mounts = Vec::new();
            let mut total_tokens: u32 = 0;
            let expand_hops = args.get("expand_hops").and_then(Value::as_u64).unwrap_or(0);
            let mut active_aliases = Vec::with_capacity(aliases.len());
            for alias in aliases {
                let repo = repo_mut(fed, &alias)?;
                if sel.parsed_ref.is_some() {
                    if let Err(err) = repo.ensure_loaded() {
                        if !strict && !repo.db_path.exists() {
                            skipped_mounts.push(alias);
                            continue;
                        }
                        return Err(err);
                    }
                    if repo.alias == "local" {
                        let db_path = repo.db_path.clone();
                        crate::sync::sync_dirty_assets(
                            &mut repo.cache,
                            &db_path,
                            Duration::from_millis(500),
                        )?;
                    }
                } else if !repo.db_path.exists() {
                    if !strict {
                        skipped_mounts.push(alias);
                        continue;
                    }
                    return Err(format!("index db not found: {}", repo.db_path.display()));
                }
                active_aliases.push(alias);
            }

            let fts_ids_by_alias: std::collections::HashMap<String, Vec<u32>> = if asset_id.is_none()
                && sel.parsed_ref.is_none()
            {
                if let Some(q_str) = query.map(str::trim).filter(|s| !s.is_empty()) {
                    active_aliases
                        .iter()
                        .filter_map(|alias| {
                            let r = if alias == "local" {
                                Some(&fed.local)
                            } else {
                                fed.mounts.get(alias)
                            }?;
                            let hits = holix_rs::persist::search_fts(
                                &r.db_path,
                                q_str,
                                None,
                                &required_tags,
                                64,
                            )
                            .ok()?;
                            let ids: Vec<u32> = hits.into_iter().map(|h| h.proj_id).collect();
                            Some((alias.clone(), ids))
                        })
                        .collect()
                } else {
                    std::collections::HashMap::new()
                }
            } else {
                std::collections::HashMap::new()
            };
            let any_lexical_hit = fts_ids_by_alias.values().any(|ids| !ids.is_empty());

            for alias in active_aliases {
                let fts_ids_for_alias = fts_ids_by_alias.get(&alias).cloned();
                let repo = repo_mut(fed, &alias)?;

                let mut effective_asset_id = asset_id;
                let mut concept_query: Option<String> = None;
                if let Some(uri) = &sel.parsed_ref {
                    match resolve_uri(uri, &repo.cache.store, &repo.cache.snap, None)? {
                        ResolvedTarget::Projection {
                            proj_id,
                            asset_id: resolved_aid,
                            ..
                        } => {
                            if let Some(p) = repo.cache.store.projection(proj_id) {
                                let p_toks = p.unfolded_tokens(1).unwrap_or(0);
                                if total_tokens.saturating_add(p_toks) <= budget {
                                    total_tokens = total_tokens.saturating_add(p_toks);
                                    items.push(projection_item_json(repo, p, None));
                                }
                            }
                            effective_asset_id = Some(resolved_aid);
                            collect_concepts_and_blackboard(
                                repo,
                                query,
                                effective_asset_id,
                                &mut concepts,
                                &mut blackboard,
                            );
                            continue;
                        }
                        ResolvedTarget::Concept { label, .. } => {
                            concept_query = Some(label);
                        }
                    }
                }
                let effective_query = concept_query.as_deref().or(query);

                let use_direct_sqlite = sel.parsed_ref.is_none();
                let mut direct_snap_opt: Option<IndexSnapshot> = None;
                let remaining = budget.saturating_sub(total_tokens);
                if remaining > 0 {
                    let query_core = RetrievalQueryCore {
                        filter: MetadataFilterCore {
                            required_asset_id: effective_asset_id,
                            required_modality: None,
                            required_extractor: None,
                        },
                        requested_depth: 1,
                        max_token_budget: remaining,
                        discovery_mode: true,
                    };
                    let db_path = repo.db_path.clone();
                    let mut direct_store_opt: Option<IndexStore> = None;

                    let bundle = if use_direct_sqlite {
                        use holix_rs::semantic::{SemanticKind, VectorRouter};
                        let q_opt = effective_query.map(str::trim).filter(|s| !s.is_empty());
                        let lex_ids: Vec<u32> = if let Some(ids) = fts_ids_for_alias {
                            ids
                        } else if let Some(q_str) = q_opt {
                            holix_rs::persist::search_fts(
                                &db_path,
                                q_str,
                                None,
                                &required_tags,
                                64,
                            )
                            .ok()
                            .map(|hits| hits.into_iter().map(|h| h.proj_id).collect())
                            .unwrap_or_default()
                        } else {
                            Vec::new()
                        };

                        let mut candidate_ids = lex_ids.clone();
                        let mut active_router_embedder: Option<(
                            std::sync::Arc<dyn holix_rs::semantic::Embedder>,
                            usize,
                        )> = None;
                        let mut resolved_depth0_vec_hits: Option<Vec<(u32, f32)>> = None;
                        let mut lex_rerank_only = false;
                        let mut raw_q_vec: Option<Vec<f32>> = None;
                        if let Some(q_str) = q_opt {
                            if !any_lexical_hit || !lex_ids.is_empty() {
                                repo.cache.refresh_router(&db_path);
                                let (embedder, router_dim) = repo.cache.resolve_embedder(&db_path);
                                if let Some(router) = repo
                                    .cache
                                    .router
                                    .as_ref()
                                    .filter(|_| embedder.dim() == router_dim)
                                {
                                    if !lex_ids.is_empty() {
                                        // FTS5 already matched: skip Depth 0 unfold and re-rank lex_ids (<= 64) only.
                                        raw_q_vec = embedder.embed(q_str).ok();
                                        lex_rerank_only = true;
                                    } else if let Ok(q_vec) = embedder.embed(q_str) {
                                        let q_search = router
                                            .center_query_vec(&q_vec)
                                            .unwrap_or_else(|_| q_vec.clone());
                                        raw_q_vec = Some(q_vec);
                                        if let Ok(sem_hits) = router.search_kinds(
                                            &q_search,
                                            16,
                                            &[SemanticKind::Fold],
                                        ) {
                                            let raw_cids: Vec<u64> =
                                                sem_hits.iter().map(|(sid, _)| sid.local_id()).collect();
                                            let clusters = holix_rs::persist::load_depth0_clusters_for_ids(
                                                &db_path,
                                                &raw_cids,
                                            )
                                            .unwrap_or_default();
                                            if !clusters.is_empty() {
                                                // Two-stage fallback: <= 16 clusters x 32/cluster = <= 512 candidates.
                                                let d1_pids = holix_rs::persist::load_depth1_proj_ids_for_clusters(
                                                    &db_path,
                                                    &clusters,
                                                    32,
                                                )
                                                .unwrap_or_default();
                                                let cands = holix_rs::persist::load_rerank_candidates_sqlite(
                                                    &db_path,
                                                    &d1_pids,
                                                )
                                                .unwrap_or_default();
                                                if !cands.is_empty() {
                                                    let rerank_items: Vec<(u32, String)> = cands
                                                        .iter()
                                                        .map(|c| {
                                                            let txt = format_candidate_embed_text(
                                                                &c.uri,
                                                                &c.label,
                                                                c.callees.as_deref(),
                                                            );
                                                            (c.proj_id, txt)
                                                        })
                                                        .collect();
                                                    let dim = embedder.dim();
                                                    let texts: Vec<&str> = rerank_items
                                                        .iter()
                                                        .map(|(_, t)| t.as_str())
                                                        .collect();
                                                    let mut flat = vec![0.0f32; texts.len() * dim];
                                                    if let (Some(qv), Ok(())) = (
                                                        raw_q_vec.as_ref(),
                                                        embedder.embed_batch_into(&texts, &mut flat),
                                                    ) {
                                                        let mut scored: Vec<(u32, f32)> = rerank_items
                                                            .iter()
                                                            .enumerate()
                                                            .map(|(i, &(pid, _))| {
                                                                let slice = &flat[i * dim..(i + 1) * dim];
                                                                let dot: f32 = qv
                                                                    .iter()
                                                                    .zip(slice.iter())
                                                                    .map(|(a, b)| a * b)
                                                                    .sum();
                                                                let dist = (2.0 * (1.0 - dot)).max(0.0).sqrt();
                                                                (pid, dist)
                                                            })
                                                            .collect();
                                                        scored.sort_by(|a, b| {
                                                            a.1.total_cmp(&b.1)
                                                                .then_with(|| a.0.cmp(&b.0))
                                                        });
                                                        scored.truncate(64);
                                                        let mut seen_cand: std::collections::HashSet<u32> =
                                                            candidate_ids.iter().copied().collect();
                                                        for &(pid, _) in &scored {
                                                            if seen_cand.insert(pid) {
                                                                candidate_ids.push(pid);
                                                            }
                                                        }
                                                        resolved_depth0_vec_hits = Some(scored);
                                                    }
                                                }
                                            } else {
                                                let mut seen_cand: std::collections::HashSet<u32> =
                                                    candidate_ids.iter().copied().collect();
                                                for (sid, _) in sem_hits {
                                                    if let Ok(pid) = u32::try_from(sid.local_id()) {
                                                        if seen_cand.insert(pid) {
                                                            candidate_ids.push(pid);
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                    active_router_embedder = Some((embedder, router_dim));
                                }
                            }
                        }

                        let partial_snap = if q_opt.is_some() && candidate_ids.is_empty() {
                            IndexSnapshot::default()
                        } else {
                            holix_rs::persist::load_partial_snapshot_for_discover(
                                &db_path,
                                &candidate_ids,
                                effective_asset_id,
                                64,
                            )
                            .map_err(|e| format!("{e:?}"))?
                        };
                        if lex_rerank_only {
                            if let (Some((embedder, _)), Some(qv)) =
                                (active_router_embedder.as_ref(), raw_q_vec.as_ref())
                            {
                                let mut rerank_items: Vec<(u32, String)> = Vec::new();
                                for &pid in &lex_ids {
                                    if let Some(proj) = partial_snap.projections.get(&pid) {
                                        rerank_items.push((
                                            pid,
                                            crate::build_embed_text(&partial_snap, proj),
                                        ));
                                    }
                                }
                                if !rerank_items.is_empty() {
                                    let dim = embedder.dim();
                                    let texts: Vec<&str> =
                                        rerank_items.iter().map(|(_, t)| t.as_str()).collect();
                                    let mut flat = vec![0.0f32; texts.len() * dim];
                                    if embedder.embed_batch_into(&texts, &mut flat).is_ok() {
                                        let mut scored: Vec<(u32, f32)> = rerank_items
                                            .iter()
                                            .enumerate()
                                            .map(|(i, &(pid, _))| {
                                                let slice = &flat[i * dim..(i + 1) * dim];
                                                let dot: f32 = qv
                                                    .iter()
                                                    .zip(slice.iter())
                                                    .map(|(a, b)| a * b)
                                                    .sum();
                                                let dist = (2.0 * (1.0 - dot)).max(0.0).sqrt();
                                                (pid, dist)
                                            })
                                            .collect();
                                        scored.sort_by(|a, b| {
                                            a.1.total_cmp(&b.1).then_with(|| a.0.cmp(&b.0))
                                        });
                                        resolved_depth0_vec_hits = Some(scored);
                                    }
                                }
                            }
                        }
                        let (partial_store, _, _, _) =
                            partial_snap.restore().map_err(|e| format!("{e:?}"))?;
                        let bundle = if let Some(q_str) = q_opt {
                            if !any_lexical_hit || !lex_ids.is_empty() {
                                if let Some(ref vec_hits) = resolved_depth0_vec_hits {
                                    holix_rs::blackboard::retrieve_context_hybrid_with_resolved_vec(
                                        &partial_store,
                                        query_core,
                                        64,
                                        &lex_ids,
                                        vec_hits,
                                        &required_tags,
                                    )
                                } else if let (Some((embedder, _)), Some(router)) =
                                    (active_router_embedder.as_ref(), repo.cache.router.as_ref())
                                {
                                    holix_rs::blackboard::retrieve_context_hybrid_with_lexical(
                                        &partial_store,
                                        router,
                                        embedder.as_ref(),
                                        query_core,
                                        64,
                                        q_str,
                                        &lex_ids,
                                        &required_tags,
                                    )
                                } else {
                                    holix_rs::blackboard::retrieve_context_from_ids(
                                        &partial_store,
                                        query_core,
                                        64,
                                        &lex_ids,
                                        &required_tags,
                                    )
                                }
                            } else {
                                holix_rs::blackboard::retrieve_context_from_ids(
                                    &partial_store,
                                    query_core,
                                    64,
                                    &lex_ids,
                                    &required_tags,
                                )
                            }
                        } else {
                            holix_rs::blackboard::retrieve_context_with_tags(
                                &partial_store,
                                query_core,
                                64,
                                effective_query,
                                &required_tags,
                            )
                        };
                        direct_snap_opt = Some(partial_snap);
                        direct_store_opt = Some(partial_store);
                        bundle
                    } else if effective_asset_id.is_some() {
                        holix_rs::blackboard::retrieve_context_with_tags(
                            &repo.cache.store,
                            query_core,
                            64,
                            effective_query,
                            &required_tags,
                        )
                    } else if let Some(q_str) =
                        effective_query.map(str::trim).filter(|s| !s.is_empty())
                    {
                        let fts_ids = match fts_ids_for_alias {
                            Some(ids) => Some(ids),
                            None => holix_rs::persist::search_fts(
                                &db_path,
                                q_str,
                                None,
                                &required_tags,
                                64,
                            )
                            .ok()
                            .map(|hits| hits.into_iter().map(|h| h.proj_id).collect()),
                        };
                        if let Some(lex_ids) = fts_ids {
                            let local_lexical = !lex_ids.is_empty();
                            if !any_lexical_hit || local_lexical {
                                repo.cache.refresh_router(&db_path);
                                let (embedder, router_dim) = repo.cache.resolve_embedder(&db_path);
                                if let Some(router) = repo
                                    .cache
                                    .router
                                    .as_ref()
                                    .filter(|_| embedder.dim() == router_dim)
                                {
                                    holix_rs::blackboard::retrieve_context_hybrid_with_lexical(
                                        &repo.cache.store,
                                        router,
                                        embedder.as_ref(),
                                        query_core,
                                        64,
                                        q_str,
                                        &lex_ids,
                                        &required_tags,
                                    )
                                } else {
                                    holix_rs::blackboard::retrieve_context_from_ids(
                                        &repo.cache.store,
                                        query_core,
                                        64,
                                        &lex_ids,
                                        &required_tags,
                                    )
                                }
                            } else {
                                holix_rs::blackboard::retrieve_context_from_ids(
                                    &repo.cache.store,
                                    query_core,
                                    64,
                                    &lex_ids,
                                    &required_tags,
                                )
                            }
                        } else {
                            holix_rs::blackboard::retrieve_context_with_tags(
                                &repo.cache.store,
                                query_core,
                                64,
                                effective_query,
                                &required_tags,
                            )
                        }
                    } else {
                        holix_rs::blackboard::retrieve_context_with_tags(
                            &repo.cache.store,
                            query_core,
                            64,
                            effective_query,
                            &required_tags,
                        )
                    }
                    .ok_or_else(|| "budget packing failed".to_string())?;
                    let active_snap = direct_snap_opt.as_ref().unwrap_or(&repo.cache.snap);
                    let active_store = direct_store_opt.as_ref().unwrap_or(&repo.cache.store);
                    total_tokens = total_tokens.saturating_add(bundle.summary.total_tokens);
                    let mut seen_ann = std::collections::BTreeSet::new();
                    for p in &bundle.projections {
                        items.push(projection_item_json_from_store(
                            &repo.alias,
                            &repo.root,
                            active_store,
                            p,
                            None,
                        ));
                        if let Some((asset, _)) = active_snap.assets.get(&p.asset_id) {
                            if let Ok(anns) = holix_rs::persist::annotations_for_asset_uri(
                                &repo.db_path,
                                &asset.uri,
                                Some(&["warn", "override"]),
                            ) {
                                for a in anns {
                                    if seen_ann.insert(a.annotation_id) {
                                        annotations_out.push(json!({
                                            "annotation_id": a.annotation_id,
                                            "target_ref": a.target_ref,
                                            "severity": a.severity,
                                            "author": a.author,
                                            "body": a.body,
                                        }));
                                    }
                                }
                            }
                        }
                        if expand_hops > 0 {
                            if let Ok(edges) = holix_rs::persist::list_semantic_edges_for(
                                &repo.db_path,
                                0x1,
                                u64::from(p.id),
                                8,
                            ) {
                                for e in edges {
                                    edges_out.push(json!({
                                        "edge_id": e.edge_id,
                                        "src_kind": e.src_kind,
                                        "src_id": e.src_id,
                                        "dst_kind": e.dst_kind,
                                        "dst_id": e.dst_id,
                                        "relation": e.relation,
                                        "weight": e.weight,
                                        "evidence": e.evidence,
                                    }));
                                }
                            }
                        }
                    }
                }
                if !use_direct_sqlite && !repo.cache.snap.edges.is_empty() {
                    intersections.extend(
                        repo.cache
                            .lattice
                            .find_cross_document_intersections(&repo.cache.store),
                    );
                }
                if let Some(ref psnap) = direct_snap_opt {
                    collect_concepts_and_blackboard_from_snap(
                        &repo.alias,
                        psnap,
                        effective_query,
                        effective_asset_id,
                        &mut concepts,
                        &mut blackboard,
                    );
                } else {
                    collect_concepts_and_blackboard(
                        repo,
                        effective_query,
                        effective_asset_id,
                        &mut concepts,
                        &mut blackboard,
                    );
                }
            }

            let mut out = json!({
                "raw_hydration_allowed": false,
                "selected_count": items.len(),
                "total_tokens": total_tokens,
                "projections": items,
                "concepts": concepts,
                "blackboard": blackboard,
                "cross_document_intersections": intersections,
                "annotations": annotations_out,
                "semantic_edges": edges_out,
            });
            if !skipped_mounts.is_empty() {
                if let Some(map) = out.as_object_mut() {
                    map.insert("skipped_mounts".to_string(), json!(skipped_mounts));
                }
            }
            Ok(out)
        }
        "holix_unfold" => {
            let depth = args
                .get("requested_depth")
                .and_then(Value::as_u64)
                .and_then(|v| u32::try_from(v).ok())
                .unwrap_or(2);
            let budget = args
                .get("max_token_budget")
                .and_then(Value::as_u64)
                .and_then(|v| u32::try_from(v).ok())
                .unwrap_or(1024);
            let query = args.get("query").and_then(Value::as_str);
            let asset_id = args.get("asset_id").and_then(Value::as_u64);
            let sel = parse_target_selection(args)?;
            fed.refresh_mounts()?;
            let (aliases, strict) = collect_target_aliases(fed, &sel)?;

            let mut items = Vec::new();
            let mut skipped_mounts = Vec::new();
            let mut total_tokens: u32 = 0;

            for alias in aliases {
                let repo = repo_mut(fed, &alias)?;
                if let Err(err) = repo.ensure_loaded() {
                    if !strict && !repo.db_path.exists() {
                        skipped_mounts.push(alias);
                        continue;
                    }
                    return Err(err);
                }
                if repo.alias == "local" {
                    let db_path = repo.db_path.clone();
                    crate::sync::sync_dirty_assets(
                        &mut repo.cache,
                        &db_path,
                        Duration::from_millis(500),
                    )?;
                }

                let effective_asset_id = asset_id;
                let mut concept_query: Option<String> = None;
                if let Some(uri) = &sel.parsed_ref {
                    match resolve_uri(uri, &repo.cache.store, &repo.cache.snap, None)? {
                        ResolvedTarget::Projection { proj_id, .. } => {
                            if let Some(p) = repo.cache.store.projection(proj_id) {
                                let p_toks = p.unfolded_tokens(depth as usize).unwrap_or(0);
                                if total_tokens.saturating_add(p_toks) <= budget {
                                    total_tokens = total_tokens.saturating_add(p_toks);
                                    items.push(projection_item_json(
                                        repo,
                                        p,
                                        Some(p.unfolded_tokens(depth as usize)),
                                    ));
                                }
                            }
                            continue;
                        }
                        ResolvedTarget::Concept { label, .. } => {
                            concept_query = Some(label);
                        }
                    }
                }
                let effective_query = concept_query.as_deref().or(query);

                let remaining = budget.saturating_sub(total_tokens);
                if remaining > 0 {
                    let bundle = retrieve_context_filtered(
                        &repo.cache.store,
                        RetrievalQueryCore {
                            filter: MetadataFilterCore {
                                required_asset_id: effective_asset_id,
                                required_modality: None,
                                required_extractor: None,
                            },
                            requested_depth: depth,
                            max_token_budget: remaining,
                            discovery_mode: true,
                        },
                        64,
                        effective_query,
                    )
                    .ok_or_else(|| "unfold budget failed".to_string())?;
                    total_tokens = total_tokens.saturating_add(bundle.summary.total_tokens);
                    for p in &bundle.projections {
                        let mut item = projection_item_json(
                            repo,
                            p,
                            Some(p.unfolded_tokens(depth as usize)),
                        );
                        if depth >= 2 {
                            if let (
                                Some(asset),
                                holix_core_verified::coords::Coordinate::TextRange {
                                    start_char,
                                    end_char,
                                },
                            ) = (repo.cache.store.asset(p.asset_id), p.coord)
                            {
                                let candidate_path = std::path::Path::new(&asset.uri);
                                let resolved = if candidate_path.is_absolute() {
                                    candidate_path.to_path_buf()
                                } else {
                                    repo.root
                                        .join(candidate_path)
                                };
                                if let Ok(raw) = std::fs::read_to_string(&resolved) {
                                    let cfg = holix_rs::ast_queries::extract_depth2_control_flow(
                                        &raw,
                                        start_char as usize,
                                        end_char as usize,
                                    );
                                    if !cfg.is_empty() {
                                        if let Some(obj) = item.as_object_mut() {
                                            obj.insert("control_flow".to_string(), json!(cfg));
                                        }
                                    }
                                }
                            }
                        }
                        items.push(item);
                    }
                }
            }

            let mut out = json!({
                "selected_count": items.len(),
                "total_tokens": total_tokens,
                "projections": items,
            });
            if !skipped_mounts.is_empty() {
                if let Some(map) = out.as_object_mut() {
                    map.insert("skipped_mounts".to_string(), json!(skipped_mounts));
                }
            }
            Ok(out)
        }
        "holix_hydrate" => {
            let sel = parse_target_selection(args)?;
            let discovery_mode = args
                .get("discovery_mode")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let max_bytes = args
                .get("max_bytes")
                .and_then(Value::as_u64)
                .unwrap_or(DEFAULT_MAX_HYDRATE_BYTES);
            fed.refresh_mounts()?;

            if let Some(uri) = &sel.parsed_ref {
                let repo = repo_mut(fed, &uri.repo)?;
                if !repo.cache.loaded {
                    if let crate::uri::UriTarget::AssetPath { rel_path, anchor } = &uri.target {
                        let byte_span_opt = match anchor {
                            Some(crate::uri::Anchor::ByteSpan { start, end }) => {
                                Some((*start, *end))
                            }
                            _ => None,
                        };
                        if let Ok(Some(partial_snap)) =
                            holix_rs::persist::load_asset_for_hydrate_sqlite(
                                &repo.db_path,
                                rel_path,
                                byte_span_opt.is_none(),
                            )
                        {
                            if let Some((&_aid, (asset, expected_hash))) =
                                partial_snap.assets.iter().next()
                            {
                                let is_dirty = if repo.alias == "local"
                                    && !asset.immutable
                                    && asset.locator.is_none()
                                {
                                    let file_path = resolve_asset_file_path(repo, &asset.uri);
                                    let disk_mtime = crate::sync::file_mtime_ms(&file_path);
                                    let disk_len = std::fs::metadata(&file_path)
                                        .map(|m| m.len())
                                        .unwrap_or(0);
                                    disk_mtime != asset.mtime_ms || disk_len != asset.payload_len
                                } else {
                                    false
                                };
                                if !is_dirty {
                                    if let Some((start, end)) = byte_span_opt {
                                        let coord = Coordinate::TextRange {
                                            start_char: start,
                                            end_char: end.min(asset.payload_len),
                                        };
                                        let bytes = hydrate_coord_from_asset(
                                            &repo.root,
                                            asset,
                                            Some(*expected_hash),
                                            coord,
                                            discovery_mode,
                                            max_bytes,
                                        )?;
                                        return Ok(json!({
                                            "proj_id": 0,
                                            "repo": repo.alias,
                                            "ref": uri.to_string(),
                                            "reindexed": false,
                                            "stale_anchor": false,
                                            "byte_len": bytes.len(),
                                            "text": String::from_utf8_lossy(&bytes),
                                        }));
                                    }
                                    let (partial_store, _, _, _) =
                                        partial_snap.restore().map_err(|e| format!("{e:?}"))?;
                                    if let Ok(ResolvedTarget::Projection {
                                        proj_id,
                                        stale_anchor,
                                        ..
                                    }) = resolve_uri(uri, &partial_store, &partial_snap, None)
                                    {
                                        if let Some(proj) = partial_store.projection(proj_id) {
                                            let bytes = hydrate_coord_from_asset(
                                                &repo.root,
                                                asset,
                                                Some(*expected_hash),
                                                proj.coord,
                                                discovery_mode,
                                                max_bytes,
                                            )?;
                                            return Ok(json!({
                                                "proj_id": proj_id,
                                                "repo": repo.alias,
                                                "ref": uri.to_string(),
                                                "reindexed": false,
                                                "stale_anchor": stale_anchor,
                                                "byte_len": bytes.len(),
                                                "text": String::from_utf8_lossy(&bytes),
                                            }));
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
                repo.ensure_loaded()?;
                let resolved = resolve_uri(uri, &repo.cache.store, &repo.cache.snap, None)?;
                let (mut proj_id, asset_id, mut stale_anchor) = match resolved {
                    ResolvedTarget::Projection {
                        proj_id,
                        asset_id,
                        stale_anchor,
                    } => (proj_id, asset_id, stale_anchor),
                    ResolvedTarget::Concept { label, .. } => {
                        return Err(format!(
                            "cannot hydrate concept URI '@concept/{label}'; pass a file or span ref"
                        ));
                    }
                };
                let mut reindexed = false;
                if repo.alias == "local" {
                    let db_path = repo.db_path.clone();
                    if crate::sync::sync_single_asset(&mut repo.cache, &db_path, asset_id)? {
                        reindexed = true;
                        let fallback_lbl = repo
                            .cache
                            .store
                            .projection(proj_id)
                            .map(|p| p.label.clone());
                        match resolve_uri(
                            uri,
                            &repo.cache.store,
                            &repo.cache.snap,
                            fallback_lbl.as_deref(),
                        )? {
                            ResolvedTarget::Projection {
                                proj_id: new_pid,
                                stale_anchor: new_stale,
                                ..
                            } => {
                                proj_id = new_pid;
                                stale_anchor = new_stale;
                            }
                            ResolvedTarget::Concept { .. } => {}
                        }
                    }
                }
                let bytes = hydrate_from_repo(repo, proj_id, discovery_mode, max_bytes)?;
                return Ok(json!({
                    "proj_id": proj_id,
                    "repo": repo.alias,
                    "ref": uri.to_string(),
                    "reindexed": reindexed,
                    "stale_anchor": stale_anchor,
                    "byte_len": bytes.len(),
                    "text": String::from_utf8_lossy(&bytes),
                }));
            }

            let proj_id = args
                .get("proj_id")
                .and_then(Value::as_u64)
                .and_then(|v| u32::try_from(v).ok())
                .ok_or_else(|| "missing proj_id or ref".to_string())?;
            let alias = sel.repo_arg.as_deref().unwrap_or("local");
            let repo = repo_mut(fed, alias)?;
            repo.ensure_loaded()?;
            let target_asset_id = repo
                .cache
                .store
                .projection(proj_id)
                .map(|p| p.asset_id)
                .ok_or_else(|| "unknown proj_id".to_string())?;
            if repo.alias == "local" {
                let db_path = repo.db_path.clone();
                if crate::sync::sync_single_asset(&mut repo.cache, &db_path, target_asset_id)? {
                    return Err(format!(
                        "StaleProjectionReindexed: asset {target_asset_id} changed on disk and was re-indexed; re-run holix_discover"
                    ));
                }
            }
            let bytes = hydrate_from_repo(repo, proj_id, discovery_mode, max_bytes)?;
            Ok(json!({
                "proj_id": proj_id,
                "repo": repo.alias,
                "byte_len": bytes.len(),
                "text": String::from_utf8_lossy(&bytes),
            }))
        }
        "holix_annotate" => {
            let db_path = fed.local.db_path.clone();
            let cache = &mut fed.local.cache;
            let author = args
                .get("author")
                .and_then(Value::as_str)
                .unwrap_or("agent")
                .to_string();
            let summary = args
                .get("summary")
                .and_then(Value::as_str)
                .ok_or_else(|| "missing summary".to_string())?
                .to_string();
            let concept_node_id = args
                .get("concept_node_id")
                .and_then(Value::as_u64)
                .and_then(|v| u32::try_from(v).ok());
            let asset_id = args.get("asset_id").and_then(Value::as_u64);
            let evidence_proj_ids: Vec<u32> = args
                .get("evidence_proj_ids")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(|v| v.as_u64().and_then(|n| u32::try_from(n).ok()))
                        .collect()
                })
                .unwrap_or_default();

            let target_ref = args.get("target_ref").and_then(Value::as_str);
            let severity = args
                .get("severity")
                .and_then(Value::as_str)
                .unwrap_or("info");

            cache.ensure_loaded(&db_path)?;
            let mut annotation_id_out: Option<i64> = None;
            if let Some(tref) = target_ref {
                let parsed_uri = crate::uri::parse_uri(tref).ok();
                let asset_uri = parsed_uri
                    .as_ref()
                    .and_then(|u| match &u.target {
                        crate::uri::UriTarget::AssetPath { rel_path, .. } => {
                            Some(rel_path.clone())
                        }
                        crate::uri::UriTarget::Concept { .. } => None,
                    })
                    .unwrap_or_default();
                let anchor_hash = format!(
                    "{:016x}",
                    holix_rs::persist::content_hash_64(tref.as_bytes())
                );
                let tags = std::collections::BTreeMap::new();
                let aid = holix_rs::persist::insert_annotation(
                    &db_path,
                    tref,
                    &asset_uri,
                    &anchor_hash,
                    &author,
                    severity,
                    &summary,
                    &tags,
                )
                .map_err(|e| format!("{e:?}"))?;
                annotation_id_out = Some(aid);
                let (embedder, router_dim) = cache.resolve_embedder(&db_path);
                if embedder.dim() == router_dim {
                    if let Ok(mut router) = holix_rs::semantic::OrionRouter::open(
                        db_path
                            .parent()
                            .unwrap_or_else(|| Path::new("."))
                            .join("router.vdb"),
                    ) {
                        use holix_rs::semantic::{SemanticId, SemanticKind, VectorRouter};
                        if let Ok(vec) = embedder.embed(&format!("{tref} {summary}")) {
                            let _ = router.upsert(
                                SemanticId::new(SemanticKind::Annotation, aid as u64),
                                &vec,
                            );
                        }
                    }
                }
                cache.loaded = false;
                cache.ensure_loaded(&db_path)?;
            }
            if let Some(cid) = concept_node_id {
                let rank = args
                    .get("concept_rank")
                    .and_then(Value::as_u64)
                    .and_then(|v| u32::try_from(v).ok())
                    .unwrap_or(1);
                let label = args
                    .get("concept_label")
                    .and_then(Value::as_str)
                    .unwrap_or("Concept")
                    .to_string();
                let gist = args
                    .get("concept_gist")
                    .and_then(Value::as_str)
                    .unwrap_or(&summary)
                    .to_string();
                cache.snap.concept_nodes.entry(cid).or_insert((
                    ConceptNode {
                        node_id: cid,
                        rank,
                        label,
                    },
                    gist,
                ));
                for &pid in &evidence_proj_ids {
                    let is_opaque = cache
                        .snap
                        .projections
                        .get(&pid)
                        .map(|p| p.is_only_opaque())
                        .unwrap_or(true);
                    cache.snap.edges.push((
                        NodeRefCore::Projection {
                            proj_id: pid,
                            is_only_opaque: is_opaque,
                        },
                        cid,
                        EdgeRole::Evidences,
                    ));
                }
            }
            cache.snap.blackboard.push(BlackboardEntry {
                author,
                concept_node_id,
                asset_id,
                summary,
                evidence_proj_ids,
            });
            save_snapshot(&db_path, &cache.snap).map_err(|e| format!("{e:?}"))?;
            cache.refresh_after_save(&db_path)?;
            Ok(json!({
                "blackboard_len": cache.snap.blackboard.len(),
                "edges_len": cache.snap.edges.len(),
                "annotation_id": annotation_id_out,
            }))
        }
        "holix_concepts" => {
            let query = args.get("query").and_then(Value::as_str);
            let q_lower = query.map(str::to_ascii_lowercase);
            let concept_node_id = args
                .get("concept_node_id")
                .and_then(Value::as_u64)
                .and_then(|v| u32::try_from(v).ok());
            let asset_id = args.get("asset_id").and_then(Value::as_u64);
            let limit = args
                .get("limit")
                .and_then(Value::as_u64)
                .and_then(|v| usize::try_from(v).ok())
                .unwrap_or(20)
                .clamp(1, 100);
            let sel = parse_target_selection(args)?;
            fed.refresh_mounts()?;
            let (aliases, strict) = collect_target_aliases(fed, &sel)?;

            let mut concepts_out = Vec::new();
            let mut unlinked_blackboard = Vec::new();
            let mut skipped_mounts = Vec::new();
            let mut total_concepts = 0usize;
            let mut total_blackboard = 0usize;

            for alias in aliases {
                let repo = repo_mut(fed, &alias)?;
                let mut direct_concepts_snap: Option<IndexSnapshot> = None;
                if sel.parsed_ref.is_some() || asset_id.is_some() {
                    if let Err(err) = repo.ensure_loaded() {
                        if !strict && !repo.db_path.exists() {
                            skipped_mounts.push(alias);
                            continue;
                        }
                        return Err(err);
                    }
                    if repo.alias == "local" {
                        let db_path = repo.db_path.clone();
                        crate::sync::sync_dirty_assets(
                            &mut repo.cache,
                            &db_path,
                            Duration::from_millis(500),
                        )?;
                    }
                } else if !repo.db_path.exists() {
                    if !strict {
                        skipped_mounts.push(alias);
                        continue;
                    }
                    return Err(format!("index db not found: {}", repo.db_path.display()));
                } else {
                    direct_concepts_snap = Some(
                        holix_rs::persist::load_concepts_snapshot_sqlite(&repo.db_path)
                            .map_err(|e| format!("{e:?}"))?,
                    );
                }

                let mut effective_concept_id = concept_node_id;
                let mut effective_asset_id = asset_id;
                if let Some(uri) = &sel.parsed_ref {
                    match resolve_uri(uri, &repo.cache.store, &repo.cache.snap, None)? {
                        ResolvedTarget::Concept { node_id, .. } => {
                            effective_concept_id = Some(node_id);
                        }
                        ResolvedTarget::Projection { asset_id: aid, .. } => {
                            effective_asset_id = Some(aid);
                        }
                    }
                }

                let active_snap = direct_concepts_snap.as_ref().unwrap_or(&repo.cache.snap);
                total_concepts += active_snap.concept_nodes.len();
                total_blackboard += active_snap.blackboard.len();

                let mut edges_by_dst: std::collections::HashMap<
                    u32,
                    Vec<&(NodeRefCore, u32, holix_core_verified::lattice::EdgeRole)>,
                > = std::collections::HashMap::new();
                for edge in &active_snap.edges {
                    edges_by_dst.entry(edge.1).or_default().push(edge);
                }
                let mut bb_by_concept: std::collections::HashMap<
                    u32,
                    Vec<&holix_rs::blackboard::BlackboardEntry>,
                > = std::collections::HashMap::new();
                for entry in &active_snap.blackboard {
                    if let Some(cid) = entry.concept_node_id {
                        bb_by_concept.entry(cid).or_default().push(entry);
                    }
                }

                for (node, gist) in active_snap.concept_nodes.values() {
                    if concepts_out.len() >= limit {
                        break;
                    }
                    if let Some(cid) = effective_concept_id {
                        if node.node_id != cid {
                            continue;
                        }
                    }

                    let concept_bb = bb_by_concept.get(&node.node_id);
                    if let Some(q) = &q_lower {
                        let label_or_gist = node.label.to_ascii_lowercase().contains(q)
                            || gist.to_ascii_lowercase().contains(q);
                        let note_matches = !label_or_gist
                            && concept_bb.is_some_and(|entries| {
                                entries.iter().any(|e| {
                                    if let Some(aid) = effective_asset_id {
                                        if e.asset_id != Some(aid) {
                                            return false;
                                        }
                                    }
                                    e.summary.to_ascii_lowercase().contains(q)
                                        || e.author.to_ascii_lowercase().contains(q)
                                })
                            });
                        if !label_or_gist && !note_matches {
                            continue;
                        }
                    }

                    let mut upward_edges = Vec::new();
                    let mut evidence_set = std::collections::BTreeSet::new();
                    if let Some(edges) = edges_by_dst.get(&node.node_id) {
                        for (src, dst_id, role) in edges {
                            let edge_json = match *src {
                                NodeRefCore::Projection {
                                    proj_id,
                                    is_only_opaque,
                                } => {
                                    evidence_set.insert(proj_id);
                                    json!({
                                        "source_type": "projection",
                                        "source_id": proj_id,
                                        "is_only_opaque": is_only_opaque,
                                        "target_node_id": dst_id,
                                        "role": format!("{role:?}"),
                                    })
                                }
                                NodeRefCore::Concept { node_id: src_id, rank } => json!({
                                    "source_type": "concept",
                                    "source_id": src_id,
                                    "source_rank": rank,
                                    "target_node_id": dst_id,
                                    "role": format!("{role:?}"),
                                }),
                            };
                            upward_edges.push(edge_json);
                        }
                    }

                    let mut notes = Vec::new();
                    if let Some(entries) = concept_bb {
                        for entry in entries {
                            if let Some(aid) = effective_asset_id {
                                if entry.asset_id != Some(aid) {
                                    continue;
                                }
                            }
                            for &pid in &entry.evidence_proj_ids {
                                evidence_set.insert(pid);
                            }
                            notes.push(json!({
                                "author": entry.author,
                                "asset_id": entry.asset_id,
                                "summary": entry.summary,
                                "evidence_proj_ids": entry.evidence_proj_ids,
                            }));
                        }
                    }

                    if let Some(aid) = effective_asset_id {
                        let has_asset_evidence = evidence_set.iter().any(|pid| {
                            repo.cache
                                .store
                                .projection(*pid)
                                .is_some_and(|p| p.asset_id == aid)
                        });
                        if notes.is_empty() && !has_asset_evidence {
                            continue;
                        }
                    }

                    let evidence_proj_ids: Vec<u32> = evidence_set.into_iter().collect();
                    concepts_out.push(json!({
                        "node_id": node.node_id,
                        "rank": node.rank,
                        "label": node.label,
                        "gist": gist,
                        "repo": repo.alias,
                        "ref": format_concept_ref(&repo.alias, &node.label),
                        "evidence_proj_ids": evidence_proj_ids,
                        "upward_edges": upward_edges,
                        "blackboard_notes": notes,
                    }));
                }

                for entry in &active_snap.blackboard {
                    if unlinked_blackboard.len() >= limit {
                        break;
                    }
                    if entry.concept_node_id.is_some() {
                        continue;
                    }
                    if let Some(aid) = effective_asset_id {
                        if entry.asset_id != Some(aid) {
                            continue;
                        }
                    }
                    if let Some(q) = &q_lower {
                        if !entry.summary.to_ascii_lowercase().contains(q)
                            && !entry.author.to_ascii_lowercase().contains(q)
                        {
                            continue;
                        }
                    }
                    unlinked_blackboard.push(json!({
                        "author": entry.author,
                        "asset_id": entry.asset_id,
                        "repo": repo.alias,
                        "summary": entry.summary,
                        "evidence_proj_ids": entry.evidence_proj_ids,
                    }));
                }
            }

            let mut out = json!({
                "concepts": concepts_out,
                "unlinked_blackboard": unlinked_blackboard,
                "total_concepts": total_concepts,
                "total_blackboard": total_blackboard,
            });
            if !skipped_mounts.is_empty() {
                if let Some(map) = out.as_object_mut() {
                    map.insert("skipped_mounts".to_string(), json!(skipped_mounts));
                }
            }
            Ok(out)
        }
        "holix_link" => {
            let db_path = fed.local.db_path.clone();
            fed.local.cache.ensure_loaded(&db_path)?;
            let action = args
                .get("action")
                .and_then(Value::as_str)
                .unwrap_or("list");
            if action == "create" {
                let src_kind = args.get("src_kind").and_then(Value::as_u64).unwrap_or(1) as u8;
                let src_id = args
                    .get("src_id")
                    .and_then(Value::as_u64)
                    .ok_or_else(|| "missing src_id".to_string())?;
                let dst_kind = args.get("dst_kind").and_then(Value::as_u64).unwrap_or(1) as u8;
                let dst_id = args
                    .get("dst_id")
                    .and_then(Value::as_u64)
                    .ok_or_else(|| "missing dst_id".to_string())?;
                let relation = args
                    .get("relation")
                    .and_then(Value::as_str)
                    .unwrap_or("references");
                let weight = args.get("weight").and_then(Value::as_f64).unwrap_or(1.0);
                let evidence = args.get("evidence").and_then(Value::as_str).unwrap_or("");
                let edge_id = holix_rs::persist::upsert_semantic_edge(
                    &db_path, src_kind, src_id, dst_kind, dst_id, relation, weight, evidence,
                )
                .map_err(|e| format!("{e:?}"))?;
                Ok(json!({ "edge_id": edge_id, "relation": relation }))
            } else if action == "auto_entities" {
                let mut by_entity: std::collections::BTreeMap<String, Vec<(u64, u32)>> =
                    std::collections::BTreeMap::new();
                let mut asset_first_proj: std::collections::BTreeMap<u64, u32> =
                    std::collections::BTreeMap::new();
                for proj in fed.local.cache.snap.projections.values() {
                    asset_first_proj.entry(proj.asset_id).or_insert(proj.id);
                    for ent in holix_rs::prose::extract_pinned_entities(&proj.label) {
                        by_entity
                            .entry(ent)
                            .or_default()
                            .push((proj.asset_id, proj.id));
                    }
                }
                let repo_root = db_path
                    .parent()
                    .and_then(|p| p.parent())
                    .unwrap_or_else(|| Path::new("."));
                for (asset_id, pid) in asset_first_proj {
                    if let Some((asset, _)) = fed.local.cache.snap.assets.get(&asset_id) {
                        if !asset.immutable {
                            let uri_path = Path::new(&asset.uri);
                            let path = if uri_path.is_absolute() {
                                uri_path.to_path_buf()
                            } else {
                                repo_root.join(uri_path)
                            };
                            if let Ok(bytes) = std::fs::read(path) {
                                let sample = &bytes[..bytes.len().min(16_384)];
                                let text = String::from_utf8_lossy(sample);
                                for ent in holix_rs::prose::extract_pinned_entities(&text) {
                                    let entry = by_entity.entry(ent).or_default();
                                    if !entry.iter().any(|(a, _)| *a == asset_id) {
                                        entry.push((asset_id, pid));
                                    }
                                }
                            }
                        }
                    }
                }
                let mut created = 0usize;
                for (ent, refs) in by_entity {
                    if refs.len() < 2 {
                        continue;
                    }
                    let (a0, p0) = refs[0];
                    for &(ai, pi) in refs.iter().skip(1) {
                        if ai != a0
                            && holix_rs::persist::upsert_semantic_edge(
                                &db_path,
                                0x1,
                                u64::from(p0),
                                0x1,
                                u64::from(pi),
                                "same_entity",
                                1.0,
                                &ent,
                            )
                            .is_ok()
                        {
                            created += 1;
                        }
                    }
                }
                Ok(json!({ "linked_edges": created }))
            } else {
                let kind = args.get("kind").and_then(Value::as_u64).unwrap_or(1) as u8;
                let id = args
                    .get("id")
                    .and_then(Value::as_u64)
                    .ok_or_else(|| "missing id for holix_link list".to_string())?;
                let edges = holix_rs::persist::list_semantic_edges_for(&db_path, kind, id, 32)
                    .map_err(|e| format!("{e:?}"))?;
                let out: Vec<Value> = edges
                    .into_iter()
                    .map(|e| {
                        json!({
                            "edge_id": e.edge_id,
                            "src_kind": e.src_kind,
                            "src_id": e.src_id,
                            "dst_kind": e.dst_kind,
                            "dst_id": e.dst_id,
                            "relation": e.relation,
                            "weight": e.weight,
                            "evidence": e.evidence,
                        })
                    })
                    .collect();
                Ok(json!({ "edges": out }))
            }
        }
        "holix_blackboard" => {
            let db_path = fed.local.db_path.clone();
            fed.local.cache.ensure_loaded(&db_path)?;
            let action = args
                .get("action")
                .and_then(Value::as_str)
                .unwrap_or("query");
            match action {
                "write" => {
                    let session_id = args
                        .get("session_id")
                        .and_then(Value::as_str)
                        .unwrap_or("global");
                    let entry_type = args
                        .get("entry_type")
                        .and_then(Value::as_str)
                        .unwrap_or("fact");
                    let author = args
                        .get("author")
                        .and_then(Value::as_str)
                        .unwrap_or("agent");
                    let body = args
                        .get("body")
                        .or_else(|| args.get("summary"))
                        .and_then(Value::as_str)
                        .ok_or_else(|| "missing body".to_string())?;
                    let linked_refs = args
                        .get("linked_refs")
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    let entry_id = holix_rs::persist::insert_blackboard_record(
                        &db_path,
                        session_id,
                        entry_type,
                        author,
                        body,
                        linked_refs,
                    )
                    .map_err(|e| format!("{e:?}"))?;
                    let (embedder, router_dim) = fed.local.cache.resolve_embedder(&db_path);
                    if embedder.dim() == router_dim {
                        if let Ok(mut router) = holix_rs::semantic::OrionRouter::open(
                            db_path
                                .parent()
                                .unwrap_or_else(|| Path::new("."))
                                .join("router.vdb"),
                        ) {
                            use holix_rs::semantic::{
                                SemanticId, SemanticKind, VectorRouter,
                            };
                            if let Ok(vec) = embedder.embed(body) {
                                let _ = router.upsert(
                                    SemanticId::new(SemanticKind::Blackboard, entry_id as u64),
                                    &vec,
                                );
                            }
                        }
                    }
                    Ok(json!({ "entry_id": entry_id, "status": "active" }))
                }
                "resolve" | "supersede" => {
                    let entry_id = args
                        .get("entry_id")
                        .and_then(Value::as_i64)
                        .ok_or_else(|| "missing entry_id".to_string())?;
                    let new_status = if action == "resolve" {
                        "resolved"
                    } else {
                        "superseded"
                    };
                    let updated =
                        holix_rs::persist::update_blackboard_status(&db_path, entry_id, new_status)
                            .map_err(|e| format!("{e:?}"))?;
                    Ok(json!({ "entry_id": entry_id, "updated": updated, "status": new_status }))
                }
                _ => {
                    let query = args.get("query").and_then(Value::as_str).unwrap_or("");
                    let status = args.get("status").and_then(Value::as_str);
                    let session_id = args.get("session_id").and_then(Value::as_str);
                    let limit = args
                        .get("limit")
                        .and_then(Value::as_u64)
                        .map(|n| n as usize)
                        .unwrap_or(20);
                    let recs = holix_rs::persist::query_blackboard_records(
                        &db_path, query, status, session_id, limit,
                    )
                    .map_err(|e| format!("{e:?}"))?;
                    let entries: Vec<Value> = recs
                        .into_iter()
                        .map(|r| {
                            json!({
                                "entry_id": r.entry_id,
                                "session_id": r.session_id,
                                "entry_type": r.entry_type,
                                "status": r.status,
                                "author": r.author,
                                "body": r.body,
                                "linked_refs": r.linked_refs,
                                "version": r.version,
                            })
                        })
                        .collect();
                    Ok(json!({ "entries": entries }))
                }
            }
        }
        "holix_report" => {
            let target = args
                .get("target")
                .and_then(Value::as_str)
                .ok_or_else(|| "missing target holix:// URI".to_string())?
                .to_string();
            let body = args
                .get("body")
                .or_else(|| args.get("summary"))
                .and_then(Value::as_str)
                .ok_or_else(|| "missing report body or summary".to_string())?
                .to_string();
            let title = args
                .get("title")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let reported_from = args
                .get("reported_from")
                .and_then(Value::as_str)
                .unwrap_or("local")
                .to_string();
            let status_str = args
                .get("status")
                .and_then(Value::as_str)
                .unwrap_or("open");
            let status = crate::dmz::ReportStatus::parse(status_str)?;
            let id = args.get("id").and_then(Value::as_str).map(str::to_string);

            fed.refresh_mounts()?;
            let dmz_alias = match args.get("repo").and_then(Value::as_str) {
                Some("local") => {
                    return Err(
                        "ReadOnlyMountBlocked: holix_report requires a mounted read-write DMZ repo, not 'local'"
                            .to_string(),
                    );
                }
                Some(alias) => alias.to_string(),
                None => {
                    let rw: Vec<&str> = fed
                        .mounts
                        .iter()
                        .filter(|(_, m)| !m.readonly)
                        .map(|(k, _)| k.as_str())
                        .collect();
                    match rw.as_slice() {
                        [only] => (*only).to_string(),
                        [] => {
                            return Err(
                                "no read-write DMZ mount configured; mount one with 'holix mount <alias> <path> --rw'"
                                    .to_string(),
                            );
                        }
                        _ => {
                            return Err(
                                "multiple read-write DMZ mounts configured; specify 'repo'"
                                    .to_string(),
                            );
                        }
                    }
                }
            };

            let dmz_repo = repo_mut(fed, &dmz_alias)?;
            let written = crate::dmz::write_dmz_report(
                &dmz_repo.alias,
                &dmz_repo.root,
                dmz_repo.readonly,
                &crate::dmz::ReportRequest {
                    id,
                    target,
                    reported_from,
                    status,
                    title,
                    body,
                },
            )?;
            dmz_repo.cache.loaded = false;
            dmz_repo.ensure_loaded()?;
            Ok(json!({
                "id": written.id,
                "repo": dmz_alias,
                "rel_path": written.rel_path,
                "ref": written.dmz_ref,
                "status": written.status.as_str(),
                "target": written.target,
            }))
        }
        _ => Err(format!("unknown tool: {name}")),
    }
}

fn tools_list_json() -> Value {
    json!({
        "tools": [
            {
                "name": "holix_ingest",
                "description": "Ingest a file or directory into .holix/index.db and sync .holix/router.vdb",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "path": { "type": "string", "description": "File or directory path to ingest" },
                        "no_semantic": { "type": "boolean", "description": "Skip updating .holix/router.vdb semantic vectors during ingest" }
                    },
                    "required": ["path"]
                }
            },
            {
                "name": "holix_discover",
                "description": "Context-lean hybrid lexical + semantic discovery over Fold Layer 1 without raw hydration",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "query": { "type": "string", "description": "Optional query over asset URI, projection label, and .holix/router.vdb semantic vectors" },
                        "max_token_budget": { "type": "integer", "minimum": 1, "description": "Maximum token budget for packed Fold Layer 1 results (default 512)" },
                        "asset_id": { "type": "integer", "minimum": 1, "description": "Optional asset_id filter" },
                        "repo": { "type": "string", "description": "Optional repository alias ('local' or mounted repo alias)" },
                        "include_mounts": { "type": "boolean", "description": "When true, search 'local' and all mounted repositories within max_token_budget" },
                        "ref": { "type": "string", "description": "Optional holix:// URI reference to route and filter" },
                        "tags": { "type": "object", "description": "Optional key-value asset tag filter (e.g. {\"project\": \"core\", \"doc_type\": \"spec\"})" },
                        "expand_hops": { "type": "integer", "minimum": 0, "maximum": 1, "description": "Optional 1-hop semantic_edges expansion (0 or 1)" }
                    },
                    "required": []
                }
            },
            {
                "name": "holix_unfold",
                "description": "Unfold deeper token layers within max_token_budget",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "requested_depth": { "type": "integer", "minimum": 1, "description": "Number of folded token layers to unfold (default 2)" },
                        "max_token_budget": { "type": "integer", "minimum": 1, "description": "Maximum token budget across unfolded results (default 1024)" },
                        "asset_id": { "type": "integer", "minimum": 1, "description": "Optional asset_id filter" },
                        "query": { "type": "string", "description": "Optional case-insensitive substring filter over asset URI and projection label" },
                        "repo": { "type": "string", "description": "Optional repository alias ('local' or mounted repo alias)" },
                        "include_mounts": { "type": "boolean", "description": "When true, unfold across 'local' and all mounted repositories within max_token_budget" },
                        "ref": { "type": "string", "description": "Optional holix:// URI reference to route and unfold" }
                    },
                    "required": []
                }
            },
            {
                "name": "holix_hydrate",
                "description": "Lazily hydrate an exact source span from disk",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "proj_id": { "type": "integer", "minimum": 1, "description": "1-based projection ID to hydrate (optional when ref is provided)" },
                        "ref": { "type": "string", "description": "Portable holix://<repo>/<rel-path>#<anchor> reference (self-heals on local edits)" },
                        "repo": { "type": "string", "description": "Optional repository alias ('local' or mounted repo alias)" },
                        "discovery_mode": { "type": "boolean", "description": "When true, fails closed with DiscoveryModeBlocked (default false)" },
                        "max_bytes": { "type": "integer", "minimum": 1, "description": "Maximum byte cap for disk read" }
                    },
                    "required": []
                }
            },
            {
                "name": "holix_annotate",
                "description": "Append Blackboard notes or validated ConceptLattice edges",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "summary": { "type": "string", "description": "Observation or hypothesis summary" },
                        "author": { "type": "string", "description": "Author identifier (default agent)" },
                        "asset_id": { "type": "integer", "minimum": 1, "description": "Optional related asset_id" },
                        "concept_node_id": { "type": "integer", "minimum": 1, "description": "Optional ConceptNode ID to create or link" },
                        "concept_rank": { "type": "integer", "minimum": 1, "description": "ConceptNode rank for acyclic ordering" },
                        "concept_label": { "type": "string", "description": "ConceptNode label" },
                        "concept_gist": { "type": "string", "description": "ConceptNode gist (defaults to summary)" },
                        "target_ref": { "type": "string", "description": "Optional holix:// anchor to pin this annotation against" },
                        "severity": { "type": "string", "enum": ["info", "warn", "override"], "description": "Annotation severity (default info)" },
                        "evidence_proj_ids": {
                            "type": "array",
                            "items": { "type": "integer", "minimum": 1 },
                            "description": "Projection IDs evidencing the concept node"
                        }
                    },
                    "required": ["summary"]
                }
            },
            {
                "name": "holix_concepts",
                "description": "Inspect full ConceptNode gists, upward edges, evidence_proj_ids, and blackboard notes",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "query": { "type": "string", "description": "Optional case-insensitive substring filter over concept label, gist, or blackboard summary" },
                        "concept_node_id": { "type": "integer", "minimum": 1, "description": "Optional ConceptNode ID filter" },
                        "asset_id": { "type": "integer", "minimum": 1, "description": "Optional asset_id filter" },
                        "repo": { "type": "string", "description": "Optional repository alias ('local' or mounted repo alias)" },
                        "include_mounts": { "type": "boolean", "description": "When true, inspect 'local' and all mounted repositories" },
                        "ref": { "type": "string", "description": "Optional holix://<repo>/@concept/<label> or file URI filter" },
                        "limit": { "type": "integer", "minimum": 1, "maximum": 100, "description": "Maximum concepts/notes to return (default 20)" }
                    },
                    "required": []
                }
            },
            {
                "name": "holix_link",
                "description": "Create, auto-link by shared entities, or inspect typed cross-document semantic_edges",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "action": { "type": "string", "enum": ["list", "create", "auto_entities"], "description": "Link action (default list)" },
                        "src_kind": { "type": "integer", "description": "Source kind tag (default 1)" },
                        "src_id": { "type": "integer", "description": "Source object ID" },
                        "dst_kind": { "type": "integer", "description": "Destination kind tag (default 1)" },
                        "dst_id": { "type": "integer", "description": "Destination object ID" },
                        "relation": { "type": "string", "description": "Edge relation (references, same_entity, contradicts, supersedes, implements, similar_to)" },
                        "weight": { "type": "number", "description": "Edge weight (default 1.0)" },
                        "evidence": { "type": "string", "description": "Short rationale or matched entity token" },
                        "kind": { "type": "integer", "description": "Kind filter for list" },
                        "id": { "type": "integer", "description": "Object ID for list" }
                    },
                    "required": []
                }
            },
            {
                "name": "holix_blackboard",
                "description": "Write, resolve, supersede, or query durable semantic blackboard entries",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "action": { "type": "string", "enum": ["query", "write", "resolve", "supersede"], "description": "Blackboard action (default query)" },
                        "session_id": { "type": "string", "description": "Session identifier (default global)" },
                        "entry_type": { "type": "string", "enum": ["hypothesis", "decision", "fact", "blocker", "playbook"], "description": "Entry type (default fact)" },
                        "author": { "type": "string", "description": "Author identifier (default agent)" },
                        "body": { "type": "string", "description": "Blackboard entry body" },
                        "linked_refs": { "type": "string", "description": "Comma-separated holix:// references" },
                        "entry_id": { "type": "integer", "description": "Entry ID for resolve/supersede" },
                        "query": { "type": "string", "description": "Substring filter for query" },
                        "status": { "type": "string", "enum": ["active", "resolved", "superseded"], "description": "Status filter for query" },
                        "limit": { "type": "integer", "minimum": 1, "description": "Maximum entries to return (default 20)" }
                    },
                    "required": []
                }
            },
            {
                "name": "holix_report",
                "description": "Write and auto-ingest a Markdown report with YAML frontmatter into a read-write DMZ mount",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "target": { "type": "string", "description": "Target holix:// URI being reported" },
                        "body": { "type": "string", "description": "Markdown report body" },
                        "summary": { "type": "string", "description": "Alias for body when brief" },
                        "title": { "type": "string", "description": "Optional Markdown heading" },
                        "reported_from": { "type": "string", "description": "Origin repo or agent identifier (default local)" },
                        "status": { "type": "string", "enum": ["open", "workaround", "fixed"], "description": "Report status (default open)" },
                        "repo": { "type": "string", "description": "Optional DMZ mount alias (auto-selects unique --rw mount if omitted)" },
                        "id": { "type": "string", "description": "Optional report ID matching [a-zA-Z0-9_-]+" }
                    },
                    "required": ["target"]
                }
            }
        ]
    })
}

/// Runs the newline-delimited MCP `2026-07-28` JSON-RPC 2.0 stdio loop, flushing after every response.
pub fn run_stdio_loop<R: BufRead, W: Write>(
    db_path: &Path,
    reader: R,
    mut writer: W,
) -> std::io::Result<()> {
    let mut fed = FederatedCache::new(db_path);
    let _ = fed.local.cache.resolve_embedder(db_path);
    for line_res in reader.lines() {
        let line = line_res?;
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let req: JsonRpcRequest = match serde_json::from_str(trimmed) {
            Ok(r) => r,
            Err(e) => {
                let resp = err_resp(Value::Null, -32700, format!("parse error: {e}"));
                serde_json::to_writer(&mut writer, &resp)?;
                writer.write_all(b"\n")?;
                writer.flush()?;
                continue;
            }
        };
        let Some(id) = req.id else {
            // Notification; no response expected.
            continue;
        };

        let resp = match req.method.as_str() {
            "initialize" => ok_resp(
                id,
                json!({
                    "protocolVersion": "2026-07-28",
                    "capabilities": { "tools": {} },
                    "serverInfo": { "name": "holix", "version": env!("CARGO_PKG_VERSION") }
                }),
            ),
            "tools/list" => ok_resp(id, tools_list_json()),
            "tools/call" => {
                let tool_name = req
                    .params
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let tool_args = req.params.get("arguments").unwrap_or(&Value::Null);
                let t0 = std::time::Instant::now();
                let call_res = handle_federated_tool_call(&mut fed, tool_name, tool_args);
                if holix_timing_enabled() {
                    eprintln!(
                        "[holix-timing] tool={tool_name} tool_call_ms={:.2}",
                        t0.elapsed().as_secs_f64() * 1000.0
                    );
                }
                match call_res {
                    Ok(val) => ok_resp(
                        id,
                        json!({
                            "content": [{ "type": "text", "text": val.to_string() }]
                        }),
                    ),
                    Err(msg) => err_resp(id, -32602, msg),
                }
            }
            other => err_resp(id, -32601, format!("method not found: {other}")),
        };

        serde_json::to_writer(&mut writer, &resp)?;
        writer.write_all(b"\n")?;
        writer.flush()?;
    }
    Ok(())
}


#[cfg(test)]
mod tests {
    use super::*;
    use holix_rs::ingest::{missing_uris, IngestOptions};
    use holix_rs::persist::save_snapshot_delta;

    #[test]
    fn subset_ingest_missing_uris_and_ingest_paths_only_indexes_selected_files() {
        let base = std::env::temp_dir().join("holix_m17_subset_ingest_test");
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(base.join(".holix")).unwrap();
        let db_path = base.join(".holix").join("index.db");
        let delta_path = base.join(".holix").join("router.vdb.delta");

        let mut files = Vec::new();
        let mut uris = Vec::new();
        for i in 0..5 {
            let p = base.join(format!("mod_{i}.rs"));
            std::fs::write(&p, format!("pub fn subset_fn_{i}() -> u32 {{ {i} }}\n")).unwrap();
            files.push(p);
            uris.push(format!("mod_{i}.rs"));
        }

        let mut snap = IndexSnapshot::default();
        let missing_two = missing_uris(&snap, &uris[1..=2]);
        assert_eq!(missing_two, vec!["mod_1.rs".to_string(), "mod_2.rs".to_string()]);

        let delta_before = std::fs::metadata(&delta_path).map(|m| m.len()).unwrap_or(0);
        let opts = IngestOptions::default();
        let (ingested, skipped) =
            ingest_paths_into_snapshot(&mut snap, &files[1..=2], Some(&base), &opts).unwrap();
        assert_eq!(ingested, 2);
        assert_eq!(skipped, 0);

        let dirty: Vec<u64> = snap.assets.keys().copied().collect();
        let changed: Vec<u32> = snap.projections.keys().copied().collect();
        save_snapshot_delta(&db_path, &snap, &[], &dirty, &[]).unwrap();
        crate::sync_router_delta_at_path(&db_path, &snap, &changed, &[]).unwrap();

        let loaded = load_snapshot_readonly(&db_path).unwrap();
        assert_eq!(loaded.assets.len(), 2);
        assert!(missing_uris(&loaded, &uris[1..=2]).is_empty());
        assert_eq!(missing_uris(&loaded, &uris).len(), 3);

        let delta_after = std::fs::metadata(&delta_path).map(|m| m.len()).unwrap_or(0);
        let growth = delta_after.saturating_sub(delta_before);
        assert!(growth > 0 && growth < 32 * 1024, "unexpected delta growth: {growth}");

        let _ = std::fs::remove_dir_all(&base);
    }
}
