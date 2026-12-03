mod dmz;
mod mcp;
mod model_cfg;
mod registry;
mod skill;
mod sync;
mod uri;

use std::io::{BufReader, BufWriter};
use std::path::PathBuf;

use clap::{Parser, Subcommand};
use holix_rs::persist::{load_snapshot, load_snapshot_readonly, IndexSnapshot};

#[derive(Debug, Parser)]
#[command(
    name = "holix",
    version,
    about = "Holix formal-verified context-lean index CLI & MCP server"
)]
struct Cli {
    /// Path to the SQLite index database
    #[arg(long, default_value = ".holix/index.db")]
    db: PathBuf,
    #[command(subcommand)]
    command: Commands,
}

#[derive(Debug, Subcommand)]
enum Commands {
    /// Index a file or directory into .holix/index.db and sync .holix/router.vdb
    Ingest {
        /// File or directory path to ingest
        path: PathBuf,
        /// Skip updating .holix/router.vdb semantic vectors during ingest
        #[arg(long)]
        no_semantic: bool,
        /// Additional glob or directory pattern to exclude
        #[arg(long = "exclude")]
        exclude: Vec<String>,
        /// Optional embedder alias (base, code, retrieval, fast, hash) or local model directory
        #[arg(long)]
        model: Option<String>,
    },
    /// Run the MCP stdio server (JSON-RPC 2.0)
    Serve,
    /// Print index database counts and store lifecycle metadata
    Status {
        /// Emit machine-readable JSON status
        #[arg(long)]
        json: bool,
    },
    /// Prune abandoned .tmp-* staging directories and stale store generations
    Gc {
        /// Minimum age before pruning unreferenced generations (e.g. 30d, 12h, 0s)
        #[arg(long, default_value = "30d")]
        older_than: String,
    },
    /// Render the version-stamped SKILL.md for agent discovery
    Skill,
    /// Register a read-only or read-write mounted repository alias
    Mount {
        /// Short alias used in `holix://<alias>/...` URIs
        alias: String,
        /// Path to the mounted repository root
        path: PathBuf,
        /// Allow writes (used for DMZ report repositories)
        #[arg(long)]
        rw: bool,
        /// Write to ~/.holix/registry.toml instead of .holix/mounts.toml
        #[arg(long)]
        global: bool,
    },
    /// List configured repository mounts and their index status
    Mounts,
    /// Manage Global DMZ report repositories
    Dmz {
        #[command(subcommand)]
        command: DmzCommands,
    },
    /// Query the local index directly via SQLite FTS5 without starting MCP
    Find {
        /// Search query (pass "" to filter purely by prefix or tags)
        query: String,
        /// Optional URI prefix filter (e.g. src/ or docs/)
        #[arg(long)]
        prefix: Option<String>,
        /// Optional key=value asset tag filter (repeatable)
        #[arg(long = "tag")]
        tags: Vec<String>,
        /// Emit machine-readable JSON output
        #[arg(long)]
        json: bool,
        /// Maximum number of hits to return
        #[arg(long, default_value_t = 20)]
        limit: usize,
    },
    /// Rebuild .holix/router.vdb from .holix/index.db deterministically
    Reindex {
        /// Optional embedder alias or local model path to pin and rebuild with
        #[arg(long)]
        model: Option<String>,
    },
    /// Manage offline semantic embedding models in ~/.holix/models/ and ~/.holix/config.toml
    Model {
        #[command(subcommand)]
        command: ModelCommands,
    },
}

#[derive(Debug, Subcommand)]
enum ModelCommands {
    /// Cache or register a static embedding model in ~/.holix/models/
    Pull {
        /// Model alias (base, code, retrieval, fast) or HuggingFace repo ID
        name: String,
    },
    /// List built-in aliases, cached local models, and current default
    List,
    /// Set the default model in ~/.holix/config.toml
    Use {
        /// Model alias (base, code, retrieval, fast, hash) or local path
        name: String,
    },
}

#[derive(Debug, Subcommand)]
enum DmzCommands {
    /// Initialize a Git-ready Global DMZ repository (crates/, resolved/, .holix/)
    Init {
        /// Directory path for the new DMZ repository
        path: PathBuf,
    },
}

fn main() {
    let cli = Cli::parse();
    match cli.command {
        Commands::Ingest {
            path,
            no_semantic,
            exclude,
            model,
        } => {
            if let Some(req_model) = model.as_deref() {
                let requested_id = model_cfg::resolve_model_alias(req_model);
                if let Some(pinned) = model_cfg::read_pinned_manifest(&cli.db) {
                    if pinned.embedder_id != requested_id {
                        eprintln!(
                            "holix: embedder mismatch (pinned '{}', requested '{}'); run `holix reindex --model {}` to rebuild router.vdb",
                            pinned.embedder_id, requested_id, req_model
                        );
                        std::process::exit(1);
                    }
                }
            }
            let resolved_embedder_id = model_cfg::resolve_embedder_id(model.as_deref(), &cli.db);
            let mut opts = holix_rs::ingest::IngestOptions::default();
            opts.exclude_globs.extend(exclude);
            let mut snap = if cli.db.exists() {
                load_snapshot(&cli.db).unwrap_or_else(|e| {
                    eprintln!("holix: failed to load {}: {e:?}", cli.db.display());
                    std::process::exit(1);
                })
            } else {
                IndexSnapshot::default()
            };
            let old_proj_ids: std::collections::HashSet<u32> =
                snap.projections.keys().copied().collect();
            let old_assets: std::collections::HashMap<u64, u64> = snap
                .assets
                .iter()
                .map(|(&aid, (_, h))| (aid, *h))
                .collect();
            let cwd = std::env::current_dir().ok();
            match mcp::ingest_path_into_snapshot_with_options(
                &mut snap,
                &path,
                cwd.as_deref(),
                &opts,
            ) {
                Ok((ingested, skipped)) => {
                    let removed_asset_ids: Vec<u64> = old_assets
                        .keys()
                        .copied()
                        .filter(|aid| !snap.assets.contains_key(aid))
                        .collect();
                    let dirty_asset_ids: Vec<u64> = snap
                        .assets
                        .iter()
                        .filter(|(aid, (_, h))| old_assets.get(aid) != Some(h))
                        .map(|(&aid, _)| aid)
                        .collect();
                    let removed: Vec<u32> = old_proj_ids
                        .iter()
                        .copied()
                        .filter(|pid| !snap.projections.contains_key(pid))
                        .collect();
                    if let Err(e) = holix_rs::persist::save_snapshot_delta(
                        &cli.db,
                        &snap,
                        &removed_asset_ids,
                        &dirty_asset_ids,
                        &removed,
                    ) {
                        eprintln!("holix: failed to save {}: {e:?}", cli.db.display());
                        std::process::exit(1);
                    }
                    let vectors = if no_semantic {
                        0
                    } else {
                        let changed: Vec<u32> = snap
                            .projections
                            .keys()
                            .copied()
                            .filter(|pid| !old_proj_ids.contains(pid))
                            .collect();
                        let (embedder, warning) =
                            model_cfg::load_embedder_offline(&resolved_embedder_id);
                        if let Some(w) = warning {
                            eprintln!("{w}");
                        }
                        if model_cfg::read_pinned_manifest(&cli.db).is_none() {
                            let manifest = holix_rs::store_manager::StoreManifest::new(
                                embedder.id(),
                                embedder.dim(),
                                true,
                            );
                            let _ = model_cfg::write_pinned_manifest(&cli.db, &manifest);
                        }
                        let vdb_path = cli
                            .db
                            .parent()
                            .unwrap_or_else(|| std::path::Path::new("."))
                            .join("router.vdb");
                        let sync_res = if !vdb_path.exists() {
                            sync_router_from_snapshot_with_embedder(
                                &cli.db,
                                &snap,
                                &[],
                                true,
                                embedder.as_ref(),
                            )
                        } else {
                            sync_router_delta_with_embedder(
                                &cli.db,
                                &snap,
                                &changed,
                                &removed,
                                embedder.as_ref(),
                            )
                        };
                        match sync_res {
                            Ok((_, count)) => count,
                            Err(e) => {
                                eprintln!("holix: failed to sync router.vdb: {e}");
                                std::process::exit(1);
                            }
                        }
                    };
                    println!(
                        "holix: ingested={ingested} skipped={skipped} assets={} projections={} vectors={vectors}",
                        snap.assets.len(),
                        snap.projections.len()
                    );
                }
                Err(e) => {
                    eprintln!("holix: ingest error: {e}");
                    std::process::exit(1);
                }
            }
        }
        Commands::Serve => {
            let stdin = std::io::stdin();
            let stdout = std::io::stdout();
            if let Err(e) =
                mcp::run_stdio_loop(&cli.db, BufReader::new(stdin.lock()), BufWriter::new(stdout.lock()))
            {
                eprintln!("holix: stdio server error: {e}");
                std::process::exit(1);
            }
        }
        Commands::Status { json } => {
            if !cli.db.exists() {
                if json {
                    println!(
                        "{}",
                        serde_json::json!({
                            "exists": false,
                            "db": cli.db.display().to_string(),
                        })
                    );
                } else {
                    println!("holix: no index at {}", cli.db.display());
                }
                return;
            }
            let manifest = model_cfg::read_pinned_manifest(&cli.db).unwrap_or_else(|| {
                holix_rs::store_manager::StoreManifest::new("feature_hash:64", 64, true)
            });
            match load_snapshot(&cli.db) {
                Ok(snap) => {
                    if json {
                        println!(
                            "{}",
                            serde_json::json!({
                                "exists": true,
                                "db": cli.db.display().to_string(),
                                "assets": snap.assets.len(),
                                "projections": snap.projections.len(),
                                "concepts": snap.concept_nodes.len(),
                                "edges": snap.edges.len(),
                                "blackboard": snap.blackboard.len(),
                                "format_epoch": manifest.format_epoch,
                                "sqlite_schema_ver": manifest.sqlite_schema_ver,
                                "slicer_ver": manifest.slicer_ver,
                                "embedder_id": manifest.embedder_id,
                                "embedder_dim": manifest.embedder_dim,
                                "immutable_sealed": manifest.immutable_sealed,
                                "integrity": "ok",
                            })
                        );
                    } else {
                        println!(
                            "holix: db={} assets={} projections={} concepts={} edges={} blackboard={} format_epoch={} sqlite_schema_ver={} slicer_ver={} embedder_id={} integrity=ok",
                            cli.db.display(),
                            snap.assets.len(),
                            snap.projections.len(),
                            snap.concept_nodes.len(),
                            snap.edges.len(),
                            snap.blackboard.len(),
                            manifest.format_epoch,
                            manifest.sqlite_schema_ver,
                            manifest.slicer_ver,
                            manifest.embedder_id,
                        );
                    }
                }
                Err(e) => {
                    eprintln!("holix: status error: {e:?}");
                    std::process::exit(1);
                }
            }
        }
        Commands::Gc { older_than } => {
            let secs = parse_duration_secs(&older_than).unwrap_or_else(|e| {
                eprintln!("holix: invalid --older-than '{older_than}': {e}");
                std::process::exit(1);
            });
            let store_dir = cli.db.parent().unwrap_or_else(|| std::path::Path::new("."));
            match holix_rs::store_manager::gc_store(store_dir, secs) {
                Ok(report) => println!(
                    "holix: gc removed_tmp={} removed_generations={}",
                    report.removed_tmp, report.removed_generations
                ),
                Err(e) => {
                    eprintln!("holix: gc error: {e}");
                    std::process::exit(1);
                }
            }
        }
        Commands::Skill => {
            print!("{}", skill::render_skill());
        }
        Commands::Mount {
            alias,
            path,
            rw,
            global,
        } => {
            let norm_path = validate_mount_dir(&path).unwrap_or_else(|e| {
                eprintln!("holix: mount path error: {e}");
                std::process::exit(1);
            });
            let cfg_path = if global {
                registry::global_registry_path().unwrap_or_else(|| {
                    eprintln!("holix: cannot resolve home directory for --global");
                    std::process::exit(1);
                })
            } else {
                let cwd = std::env::current_dir().unwrap_or_else(|e| {
                    eprintln!("holix: cwd error: {e}");
                    std::process::exit(1);
                });
                registry::local_mounts_path(&cwd)
            };
            let entry = registry::MountEntry {
                alias: alias.clone(),
                path: norm_path.clone(),
                readonly: !rw,
            };
            if let Err(e) = registry::upsert_mount(&cfg_path, entry) {
                eprintln!("holix: mount error: {e}");
                std::process::exit(1);
            }
            let mode = if rw { "rw" } else { "ro" };
            println!("holix: mounted {alias} ({mode}) -> {norm_path} in {}", cfg_path.display());
        }
        Commands::Mounts => {
            let cwd = std::env::current_dir().unwrap_or_else(|e| {
                eprintln!("holix: cwd error: {e}");
                std::process::exit(1);
            });
            let local_cfg = registry::local_mounts_path(&cwd);
            let global_cfg = registry::global_registry_path();
            let mounts = registry::load_merged_mounts(global_cfg.as_deref(), &local_cfg)
                .unwrap_or_else(|e| {
                    eprintln!("holix: mounts error: {e}");
                    std::process::exit(1);
                });
            if mounts.is_empty() {
                println!("holix: no mounts configured");
                return;
            }
            for entry in mounts.values() {
                let mode = if entry.readonly { "ro" } else { "rw" };
                let db_path = entry.db_path();
                let status = if !db_path.exists() {
                    "unindexed".to_string()
                } else {
                    match load_snapshot_readonly(&db_path) {
                        Ok(snap) if snap.assets.is_empty() && snap.projections.is_empty() => {
                            "unindexed".to_string()
                        }
                        Ok(snap) => format!(
                            "assets={} projections={}",
                            snap.assets.len(),
                            snap.projections.len()
                        ),
                        Err(e) => format!("error={e:?}"),
                    }
                };
                println!("{} [{}] {} ({})", entry.alias, mode, entry.path, status);
            }
        }
        Commands::Dmz { command } => match command {
            DmzCommands::Init { path } => match dmz::init_dmz_repo(&path) {
                Ok(()) => println!("holix: initialized DMZ repo at {}", path.display()),
                Err(e) => {
                    eprintln!("holix: dmz init error: {e}");
                    std::process::exit(1);
                }
            },
        },
        Commands::Find {
            query,
            prefix,
            tags,
            json,
            limit,
        } => match run_find(&cli.db, &query, prefix.as_deref(), &tags, json, limit) {
            Ok(out) => {
                if !out.is_empty() {
                    println!("{out}");
                }
            }
            Err(e) => {
                eprintln!("holix: find error: {e}");
                std::process::exit(1);
            }
        },
        Commands::Reindex { model } => {
            let embedder_id = model_cfg::resolve_embedder_id(model.as_deref(), &cli.db);
            let (embedder, warning) = model_cfg::load_embedder_offline(&embedder_id);
            if let Some(w) = warning {
                eprintln!("{w}");
            }
            match load_snapshot(&cli.db) {
                Ok(snap) => {
                    match sync_router_from_snapshot_with_embedder(
                        &cli.db,
                        &snap,
                        &[],
                        true,
                        embedder.as_ref(),
                    ) {
                        Ok((vdb_path, count)) => {
                            let manifest = holix_rs::store_manager::StoreManifest::new(
                                embedder.id(),
                                embedder.dim(),
                                true,
                            );
                            let _ = model_cfg::write_pinned_manifest(&cli.db, &manifest);
                            println!("holix: reindexed {count} vectors into {}", vdb_path.display());
                        }
                        Err(e) => {
                            eprintln!("holix: reindex error: {e}");
                            std::process::exit(1);
                        }
                    }
                }
                Err(e) => {
                    eprintln!("holix: reindex error: {e:?}");
                    std::process::exit(1);
                }
            }
        }
        Commands::Model { command } => match command {
            ModelCommands::Pull { name } => {
                let canonical = model_cfg::resolve_model_alias(&name);
                if canonical == "feature_hash:64" {
                    println!("holix: built-in embedder id={canonical}");
                } else {
                    match model_cfg::pull_model_weights(&canonical) {
                        Ok(dir) => {
                            println!("holix: model cache path={} id={canonical}", dir.display());
                        }
                        Err(e) => {
                            eprintln!("holix: model pull error: {e}");
                            std::process::exit(1);
                        }
                    }
                }
            }
            ModelCommands::List => {
                let default_model = model_cfg::read_user_default_model()
                    .unwrap_or_else(|| "feature_hash:64".to_string());
                println!("default: {default_model}");
                println!("aliases: code|base|retrieval|fast=blink-code-16m-256, hash=feature_hash:64");
                if let Some(dir) = model_cfg::models_cache_dir() {
                    if let Ok(entries) = std::fs::read_dir(&dir) {
                        for entry in entries.flatten() {
                            let path = entry.path();
                            if path.is_file() && path.extension().is_some_and(|e| e == "m2v") {
                                let status = if model_cfg::is_model_complete(&path) {
                                    "ready"
                                } else {
                                    "incomplete"
                                };
                                println!(
                                    "cached: {} ({status})",
                                    entry.file_name().to_string_lossy()
                                );
                            }
                        }
                    }
                }
            }
            ModelCommands::Use { name } => match model_cfg::write_user_default_model(&name) {
                Ok(canonical) => {
                    println!("holix: default_model={canonical}");
                }
                Err(e) => {
                    eprintln!("holix: model use error: {e}");
                    std::process::exit(1);
                }
            },
        },
    }
}

/// Incrementally updates `router` for only `changed_proj_ids` and `removed_proj_ids`.
fn parse_duration_secs(raw: &str) -> Result<u64, String> {
    let s = raw.trim();
    if let Some(d) = s.strip_suffix('d') {
        return d
            .parse::<u64>()
            .map(|v| v.saturating_mul(86_400))
            .map_err(|_| "invalid day count".to_string());
    }
    if let Some(h) = s.strip_suffix('h') {
        return h
            .parse::<u64>()
            .map(|v| v.saturating_mul(3_600))
            .map_err(|_| "invalid hour count".to_string());
    }
    if let Some(sec) = s.strip_suffix('s') {
        return sec
            .parse::<u64>()
            .map_err(|_| "invalid second count".to_string());
    }
    s.parse::<u64>()
        .map_err(|_| "expected <N>d, <N>h, or <N>s".to_string())
}

pub(crate) fn sync_router_delta(
    router: &mut holix_rs::semantic::OrionRouter,
    snap: &IndexSnapshot,
    changed_proj_ids: &[u32],
    removed_proj_ids: &[u32],
) -> Result<usize, String> {
    use holix_rs::semantic::FeatureHashEmbedder;
    sync_router_delta_for_embedder(
        router,
        snap,
        changed_proj_ids,
        removed_proj_ids,
        &FeatureHashEmbedder,
    )
}

const EMBED_FILLER_TOKENS: &[&str] = &[
    "pub",
    "fn",
    "def",
    "mut",
    "self",
    "unwrap",
    "clone",
    "len",
    "to_string",
];
const MAX_EMBED_CALL_TOKENS: usize = 8;

/// Formats `<file_stem> <parent_name> <symbol_name> <doc_text> <deduped_filtered_calls>`
/// for `blink-code-16m-256`, stripping syntax/stdlib filler and capping calls at `<= 8`.
pub(crate) fn format_embed_text(
    file_stem: &str,
    parent_name: Option<&str>,
    symbol_name: &str,
    doc_text: Option<&str>,
    calls: &[String],
) -> String {
    let mut parts: Vec<String> = Vec::new();
    let stem = file_stem.trim();
    if !stem.is_empty() {
        parts.push(stem.to_string());
    }
    if let Some(parent) = parent_name.map(str::trim).filter(|s| !s.is_empty()) {
        parts.push(parent.to_string());
    }
    let sym = symbol_name.trim();
    if !sym.is_empty() {
        parts.push(sym.to_string());
    }
    if let Some(doc) = doc_text.map(str::trim).filter(|s| !s.is_empty()) {
        parts.push(doc.to_string());
    }
    let mut seen_calls = std::collections::HashSet::new();
    let mut kept = 0usize;
    for call in calls {
        let token = call.trim();
        if token.is_empty() || EMBED_FILLER_TOKENS.contains(&token) {
            continue;
        }
        if seen_calls.insert(token) {
            parts.push(token.to_string());
            kept += 1;
            if kept >= MAX_EMBED_CALL_TOKENS {
                break;
            }
        }
    }
    parts.join(" ")
}

pub(crate) fn extract_calls_grouped_by_asset_with_counter(
    snap: &IndexSnapshot,
    proj_ids: &[u32],
    parse_count: &std::sync::atomic::AtomicUsize,
) -> std::collections::HashMap<u32, Vec<String>> {
    use holix_core_verified::coords::Coordinate;
    use std::collections::HashMap;

    let mut by_asset: HashMap<u64, Vec<(u32, usize, usize)>> = HashMap::new();
    for &pid in proj_ids {
        let Some(proj) = snap.projections.get(&pid) else {
            continue;
        };
        if proj.label.starts_with("outline:") {
            continue;
        }
        let Coordinate::TextRange {
            start_char,
            end_char,
        } = proj.coord
        else {
            continue;
        };
        by_asset
            .entry(proj.asset_id)
            .or_default()
            .push((pid, start_char as usize, end_char as usize));
    }

    thread_local! {
        static CLI_AST_CACHE: std::cell::RefCell<holix_rs::ast_queries::AstParserCache> =
            std::cell::RefCell::new(holix_rs::ast_queries::AstParserCache::new());
    }

    let mut out = HashMap::new();
    for (asset_id, entries) in by_asset {
        let Some(asset) = snap.assets.get(&asset_id) else {
            continue;
        };
        let path = std::path::Path::new(&asset.0.uri);
        let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
            continue;
        };
        let Some(lang) = holix_rs::ast_queries::AstLang::from_extension(ext) else {
            continue;
        };
        let Ok(src) = std::fs::read_to_string(path) else {
            continue;
        };
        parse_count.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let mut res =
            CLI_AST_CACHE.with(|cell| cell.borrow_mut().extract_captures(None, lang, &src));
        res.symbols
            .sort_unstable_by_key(|s| (s.start_byte, s.end_byte));
        for (pid, sb, eb) in entries {
            if let Ok(idx) = res
                .symbols
                .binary_search_by_key(&(sb, eb), |s| (s.start_byte, s.end_byte))
            {
                out.insert(pid, res.symbols[idx].calls.clone());
            }
        }
    }
    out
}

pub(crate) fn build_embed_text_with_calls(
    snap: &IndexSnapshot,
    proj: &holix_rs::store::FoldedProjection,
    calls: &[String],
) -> String {
    if proj.label.starts_with("outline:") {
        return proj.label.clone();
    }
    let file_stem = snap
        .assets
        .get(&proj.asset_id)
        .and_then(|a| {
            std::path::Path::new(&a.0.uri)
                .file_stem()
                .and_then(|s| s.to_str())
        })
        .unwrap_or("");
    let (head, doc_text) = match proj.label.split_once(" — ") {
        Some((h, d)) => (h.trim(), Some(d.trim())),
        None => (proj.label.trim(), None),
    };
    let (parent_name, symbol_name) = match head.split_once("::") {
        Some((p, s)) => (Some(p.trim()), s.trim()),
        None => (None, head),
    };
    let formatted = format_embed_text(file_stem, parent_name, symbol_name, doc_text, calls);
    if formatted.is_empty() {
        proj.label.clone()
    } else {
        formatted
    }
}

/// Builds ephemeral embed text from `proj` and `snap` without mutating `proj.label`.
pub(crate) fn build_embed_text(
    snap: &IndexSnapshot,
    proj: &holix_rs::store::FoldedProjection,
) -> String {
    if proj.label.starts_with("outline:") {
        return proj.label.clone();
    }
    if let Some(persisted) = snap.projection_callees.get(&proj.id) {
        let calls: Vec<String> = persisted
            .split_whitespace()
            .map(ToString::to_string)
            .collect();
        return build_embed_text_with_calls(snap, proj, &calls);
    }
    let counter = std::sync::atomic::AtomicUsize::new(0);
    let mut grouped = extract_calls_grouped_by_asset_with_counter(snap, &[proj.id], &counter);
    let calls = grouped.remove(&proj.id).unwrap_or_default();
    build_embed_text_with_calls(snap, proj, &calls)
}

pub(crate) fn sync_router_delta_for_embedder(
    router: &mut holix_rs::semantic::OrionRouter,
    snap: &IndexSnapshot,
    changed_proj_ids: &[u32],
    removed_proj_ids: &[u32],
    embedder: &dyn holix_rs::semantic::Embedder,
) -> Result<usize, String> {
    use holix_rs::semantic::{SemanticId, SemanticKind, VectorRouter};

    for &pid in removed_proj_ids {
        let _ = router.delete(SemanticId::new(SemanticKind::Fold, u64::from(pid)));
    }
    let missing_callees: Vec<u32> = changed_proj_ids
        .iter()
        .copied()
        .filter(|pid| !snap.projection_callees.contains_key(pid))
        .collect();
    let grouped_fallback = if missing_callees.is_empty() {
        std::collections::HashMap::new()
    } else {
        let counter = std::sync::atomic::AtomicUsize::new(0);
        extract_calls_grouped_by_asset_with_counter(snap, &missing_callees, &counter)
    };
    let mut count = 0usize;
    for &pid in changed_proj_ids {
        if let Some(proj) = snap.projections.get(&pid) {
            let embed_text = if let Some(persisted) = snap.projection_callees.get(&pid) {
                let calls: Vec<String> = persisted
                    .split_whitespace()
                    .map(ToString::to_string)
                    .collect();
                build_embed_text_with_calls(snap, proj, &calls)
            } else {
                let calls = grouped_fallback.get(&pid).map(Vec::as_slice).unwrap_or(&[]);
                build_embed_text_with_calls(snap, proj, calls)
            };
            if let Ok(vec) = embedder.embed(&embed_text) {
                router
                    .upsert(SemanticId::new(SemanticKind::Fold, u64::from(pid)), &vec)
                    .map_err(|e| e.to_string())?;
                count += 1;
            }
        }
    }
    Ok(count)
}

/// Opens `router.vdb` next to `db_path` and applies `sync_router_delta_for_embedder`.
pub(crate) fn sync_router_delta_with_embedder(
    db_path: &std::path::Path,
    snap: &IndexSnapshot,
    changed_proj_ids: &[u32],
    removed_proj_ids: &[u32],
    embedder: &dyn holix_rs::semantic::Embedder,
) -> Result<(PathBuf, usize), String> {
    use holix_rs::persist::{
        load_corpus_mean, load_depth0_clusters_for_asset, load_max_cluster_id,
        replace_depth0_clusters_for_asset,
    };
    use holix_rs::semantic::{Depth1Input, OrionRouter};

    let vdb_path = db_path
        .parent()
        .unwrap_or_else(|| std::path::Path::new("."))
        .join("router.vdb");
    let mut router = OrionRouter::open(&vdb_path).map_err(|e| e.to_string())?;
    if let Ok(Some(mean)) = load_corpus_mean(db_path) {
        router.set_depth0_metadata(Vec::new(), Some(mean));
        let mut dirty_assets = std::collections::BTreeSet::new();
        for &pid in changed_proj_ids {
            if let Some(p) = snap.projections.get(&pid) {
                dirty_assets.insert(p.asset_id);
            }
        }
        let mut max_cid = load_max_cluster_id(db_path).unwrap_or(0);
        let mut count = 0usize;
        for aid in dirty_assets {
            let old_clusters = load_depth0_clusters_for_asset(db_path, aid).unwrap_or_default();
            let old_ids: Vec<u64> = old_clusters.iter().map(|c| c.cluster_id).collect();
            let mut projs: Vec<_> = snap
                .projections
                .values()
                .filter(|p| {
                    p.asset_id == aid
                        && !holix_core_verified::tokens::projection_is_only_opaque(&p.kinds)
                })
                .collect();
            projs.sort_unstable_by_key(|p| p.id);
            let texts: Vec<(u32, String, bool, bool)> = projs
                .iter()
                .map(|p| {
                    (
                        p.id,
                        build_embed_text(snap, p),
                        p.label.contains(" — "),
                        p.label.starts_with("outline:"),
                    )
                })
                .collect();
            let inputs: Vec<Depth1Input<'_>> = texts
                .iter()
                .map(|(pid, txt, doc, bp)| Depth1Input {
                    proj_id: *pid,
                    asset_id: aid,
                    embed_text: txt.as_str(),
                    is_doc_commented: *doc,
                    is_boilerplate: *bp,
                })
                .collect();
            let (_, new_clusters) = router
                .sync_asset_depth0_batch_with_old(aid, &old_ids, max_cid, &inputs, embedder)
                .map_err(|e| e.to_string())?;
            if let Some(m) = new_clusters.iter().map(|c| c.cluster_id).max() {
                max_cid = max_cid.max(m);
            }
            replace_depth0_clusters_for_asset(db_path, aid, &new_clusters)
                .map_err(|e| format!("{e:?}"))?;
            count += new_clusters.len();
        }
        return Ok((vdb_path, count));
    }

    let count = sync_router_delta_for_embedder(
        &mut router,
        snap,
        changed_proj_ids,
        removed_proj_ids,
        embedder,
    )?;
    Ok((vdb_path, count))
}

/// Opens `router.vdb` next to `db_path` and applies `sync_router_delta`.
#[allow(dead_code)]
pub(crate) fn sync_router_delta_at_path(
    db_path: &std::path::Path,
    snap: &IndexSnapshot,
    changed_proj_ids: &[u32],
    removed_proj_ids: &[u32],
) -> Result<(PathBuf, usize), String> {
    use holix_rs::semantic::FeatureHashEmbedder;
    sync_router_delta_with_embedder(
        db_path,
        snap,
        changed_proj_ids,
        removed_proj_ids,
        &FeatureHashEmbedder,
    )
}

pub(crate) fn sync_router_from_snapshot_with_embedder(
    db_path: &std::path::Path,
    snap: &IndexSnapshot,
    removed_proj_ids: &[u32],
    clean: bool,
    embedder: &dyn holix_rs::semantic::Embedder,
) -> Result<(PathBuf, usize), String> {
    use holix_rs::persist::save_depth0_metadata;
    use holix_rs::semantic::{
        build_depth0_centroids, Depth1Input, OrionRouter, SemanticId, SemanticKind, VectorRouter,
    };

    let vdb_path = db_path
        .parent()
        .unwrap_or_else(|| std::path::Path::new("."))
        .join("router.vdb");
    if clean {
        let _ = std::fs::remove_file(&vdb_path);
        let _ = std::fs::remove_file(format!("{}.delta", vdb_path.display()));
    }
    if clean || !vdb_path.exists() {
        let missing_callees: Vec<u32> = snap
            .projections
            .keys()
            .copied()
            .filter(|pid| !snap.projection_callees.contains_key(pid))
            .collect();
        let grouped_fallback = if missing_callees.is_empty() {
            std::collections::HashMap::new()
        } else {
            let counter = std::sync::atomic::AtomicUsize::new(0);
            extract_calls_grouped_by_asset_with_counter(snap, &missing_callees, &counter)
        };
        let mut prepared: Vec<(u32, u64, String, bool, bool)> = Vec::new();
        for (&pid, proj) in &snap.projections {
            if holix_core_verified::tokens::projection_is_only_opaque(&proj.kinds) {
                continue;
            }
            let embed_text = if let Some(persisted) = snap.projection_callees.get(&pid) {
                let calls: Vec<String> = persisted
                    .split_whitespace()
                    .map(ToString::to_string)
                    .collect();
                build_embed_text_with_calls(snap, proj, &calls)
            } else {
                let calls = grouped_fallback.get(&pid).map(Vec::as_slice).unwrap_or(&[]);
                build_embed_text_with_calls(snap, proj, calls)
            };
            prepared.push((
                pid,
                proj.asset_id,
                embed_text,
                proj.label.contains(" — "),
                proj.label.starts_with("outline:"),
            ));
        }
        let inputs: Vec<Depth1Input<'_>> = prepared
            .iter()
            .map(|(pid, aid, txt, doc, bp)| Depth1Input {
                proj_id: *pid,
                asset_id: *aid,
                embed_text: txt.as_str(),
                is_doc_commented: *doc,
                is_boilerplate: *bp,
            })
            .collect();
        let built = build_depth0_centroids(&inputs, embedder, 1).map_err(|e| e.to_string())?;
        let _router = OrionRouter::build_depth0(
            Some(&vdb_path),
            &built.clusters,
            &[],
            built.corpus_mean.clone(),
            embedder.dim(),
        )
        .map_err(|e| e.to_string())?;
        let clusters_only: Vec<_> = built.clusters.iter().map(|(c, _)| *c).collect();
        save_depth0_metadata(db_path, &clusters_only, &built.corpus_mean)
            .map_err(|e| format!("{e:?}"))?;
        return Ok((vdb_path, clusters_only.len()));
    }

    let mut router = OrionRouter::open(&vdb_path).map_err(|e| e.to_string())?;
    for &pid in removed_proj_ids {
        let _ = router.delete(SemanticId::new(SemanticKind::Fold, u64::from(pid)));
    }
    let mut count = 0usize;
    for (&pid, proj) in &snap.projections {
        let embed_text = build_embed_text(snap, proj);
        if let Ok(vec) = embedder.embed(&embed_text) {
            router
                .upsert(SemanticId::new(SemanticKind::Fold, u64::from(pid)), &vec)
                .map_err(|e| e.to_string())?;
            count += 1;
        }
    }
    Ok((vdb_path, count))
}

#[allow(dead_code)]
pub(crate) fn sync_router_from_snapshot(
    db_path: &std::path::Path,
    snap: &IndexSnapshot,
    removed_proj_ids: &[u32],
    clean: bool,
) -> Result<(PathBuf, usize), String> {
    use holix_rs::semantic::FeatureHashEmbedder;
    sync_router_from_snapshot_with_embedder(
        db_path,
        snap,
        removed_proj_ids,
        clean,
        &FeatureHashEmbedder,
    )
}

fn parse_tag_kv(raw: &str) -> Result<(String, String), String> {
    let Some((k, v)) = raw.split_once('=') else {
        return Err(format!("invalid --tag '{raw}'; expected key=value"));
    };
    let key = k.trim();
    if key.is_empty() {
        return Err(format!("invalid --tag '{raw}'; empty key"));
    }
    Ok((key.to_string(), v.trim().to_string()))
}

fn run_find(
    db_path: &std::path::Path,
    query: &str,
    prefix: Option<&str>,
    raw_tags: &[String],
    json_out: bool,
    limit: usize,
) -> Result<String, String> {
    let mut tag_map = std::collections::BTreeMap::new();
    for raw in raw_tags {
        let (k, v) = parse_tag_kv(raw)?;
        tag_map.insert(k, v);
    }
    let hits = holix_rs::search_fts(db_path, query, prefix, &tag_map, limit)
        .map_err(|e| format!("{e:?}"))?;
    if json_out {
        let rows: Vec<serde_json::Value> = hits
            .iter()
            .map(|h| {
                serde_json::json!({
                    "proj_id": h.proj_id,
                    "asset_id": h.asset_id,
                    "uri": h.uri,
                    "label": h.label,
                    "coord": h.coord,
                    "tags": h.tags,
                })
            })
            .collect();
        return Ok(serde_json::json!({ "hits": rows, "count": rows.len() }).to_string());
    }
    let lines: Vec<String> = hits
        .iter()
        .map(|h| format!("{}#{} | {}", h.uri, h.proj_id, h.label))
        .collect();
    Ok(lines.join("\n"))
}

fn validate_mount_dir(path: &std::path::Path) -> Result<String, String> {
    if !path.is_dir() {
        return Err(format!(
            "mount directory does not exist or is not a directory: {}",
            path.display()
        ));
    }
    registry::normalize_mount_path(path)
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use holix_rs::persist::IndexSnapshot;

    use super::{mcp, validate_mount_dir};

    #[test]
    fn missing_ingest_path_returns_err() {
        let mut snap = IndexSnapshot::default();
        let err = mcp::ingest_path_into_snapshot(&mut snap, Path::new("no_such_path_v092.rs"))
            .unwrap_err();
        assert!(err.contains("path does not exist"), "got: {err}");
    }

    #[test]
    fn missing_mount_path_returns_err() {
        let err = validate_mount_dir(Path::new("no_such_mount_dir_v092")).unwrap_err();
        assert!(err.contains("does not exist"), "got: {err}");
    }

    #[test]
    fn find_command_filters_prefix_and_tags_as_json() {
        use std::collections::BTreeMap;
        use holix_rs::ingest_bytes;
        use holix_rs::persist::save_snapshot;

        let base = std::env::temp_dir().join("holix_m11_find_cli_test");
        let _ = std::fs::remove_dir_all(&base);
        let db_path = base.join(".holix").join("index.db");

        let mut snap = IndexSnapshot::default();
        let mut t1 = BTreeMap::new();
        t1.insert("project".to_string(), "alpha".to_string());
        ingest_bytes(
            &mut snap,
            "workspace/alpha/spec.md".to_string(),
            None,
            "md",
            b"# Spec\nTASK-9001 details",
            true,
            t1,
        )
        .unwrap();
        save_snapshot(&db_path, &snap).unwrap();

        let out = super::run_find(
            &db_path,
            "TASK-9001",
            Some("workspace/"),
            &["project=alpha".to_string()],
            true,
            10,
        )
        .unwrap();
        let v: serde_json::Value = serde_json::from_str(&out).unwrap();
        assert_eq!(v["count"], 1);
        assert_eq!(v["hits"][0]["uri"], "workspace/alpha/spec.md");

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn sync_router_delta_only_upserts_changed_and_deletes_removed_projections() {
        use std::collections::BTreeMap;
        use holix_rs::ingest_bytes;
        use holix_rs::semantic::{Embedder, FeatureHashEmbedder, OrionRouter, SemanticKind, VectorRouter};

        let base = std::env::temp_dir().join("holix_m16_sync_router_delta_test");
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(base.join(".holix")).unwrap();
        let db_path = base.join(".holix").join("index.db");
        let vdb_path = base.join(".holix").join("router.vdb");

        let mut snap = IndexSnapshot::default();
        let p1 = ingest_bytes(
            &mut snap,
            "a.rs".to_string(),
            None,
            "rs",
            b"fn alpha_keep() {}\n",
            true,
            BTreeMap::new(),
        )
        .unwrap();
        let a2 = ingest_bytes(
            &mut snap,
            "b.rs".to_string(),
            None,
            "rs",
            b"fn beta_remove() {}\n",
            true,
            BTreeMap::new(),
        )
        .unwrap();
        let p2: Vec<u32> = snap
            .projections
            .values()
            .filter(|p| p.asset_id == a2)
            .map(|p| p.id)
            .collect();

        let mut router = OrionRouter::open(&vdb_path).unwrap();
        let initial_ids: Vec<u32> = snap.projections.keys().copied().collect();
        let n0 = super::sync_router_delta(&mut router, &snap, &initial_ids, &[]).unwrap();
        assert_eq!(n0, initial_ids.len());

        // Add c.rs and remove b.rs; only c.rs projections should be upserted.
        let a3 = ingest_bytes(
            &mut snap,
            "c.rs".to_string(),
            None,
            "rs",
            b"fn gamma_added() {}\n",
            true,
            BTreeMap::new(),
        )
        .unwrap();
        let p3: Vec<u32> = snap
            .projections
            .values()
            .filter(|p| p.asset_id == a3)
            .map(|p| p.id)
            .collect();
        let n1 = super::sync_router_delta(&mut router, &snap, &p3, &p2).unwrap();
        assert_eq!(n1, p3.len());

        let q = FeatureHashEmbedder.embed("gamma_added").unwrap();
        let hits = router.search_kinds(&q, 5, &[SemanticKind::Fold]).unwrap();
        let p3_raws: Vec<u64> = p3
            .iter()
            .map(|&pid| holix_rs::semantic::SemanticId::new(SemanticKind::Fold, u64::from(pid)).raw())
            .collect();
        let p2_raws: Vec<u64> = p2
            .iter()
            .map(|&pid| holix_rs::semantic::SemanticId::new(SemanticKind::Fold, u64::from(pid)).raw())
            .collect();
        assert!(hits.iter().any(|(id, _)| p3_raws.contains(&id.raw())));
        assert!(!hits.iter().any(|(id, _)| p2_raws.contains(&id.raw())));
        assert!(p1 > 0);

        let _ = db_path;
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn model_cli_resolves_aliases_and_priority_order() {
        use clap::Parser;

        // 1. CLI parser must accept `holix model list`, `holix model use`, and `holix ingest --model`.
        assert!(crate::Cli::try_parse_from(["holix", "model", "list"]).is_ok());
        assert!(crate::Cli::try_parse_from(["holix", "model", "use", "code"]).is_ok());
        assert!(crate::Cli::try_parse_from(["holix", "ingest", ".", "--model", "fast"]).is_ok());

        // 2. End-to-end resolution priority: --model > manifest.json > ~/.holix/config.toml > feature_hash:64.
        let base = std::env::temp_dir().join("holix_tdd_m13_003_priority");
        let _ = std::fs::remove_dir_all(&base);
        let repo = base.join("repo");
        let home = base.join("home");
        std::fs::create_dir_all(&repo).unwrap();
        std::fs::create_dir_all(home.join(".holix")).unwrap();
        std::fs::write(repo.join("lib.rs"), "pub fn priority_ok() -> u32 { 1 }\n").unwrap();

        let exe = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .join("target")
            .join("debug")
            .join(if cfg!(windows) { "holix.exe" } else { "holix" });

        // Default with no config pins feature_hash:64.
        let out_default = std::process::Command::new(&exe)
            .current_dir(&repo)
            .env("HOME", &home)
            .env("USERPROFILE", &home)
            .args(["ingest", "."])
            .output()
            .unwrap();
        assert!(out_default.status.success(), "{}", String::from_utf8_lossy(&out_default.stderr));

        let status_out = std::process::Command::new(&exe)
            .current_dir(&repo)
            .env("HOME", &home)
            .env("USERPROFILE", &home)
            .args(["status", "--json"])
            .output()
            .unwrap();
        assert!(status_out.status.success());
        let status_json = String::from_utf8_lossy(&status_out.stdout);
        assert!(status_json.contains("feature_hash:64"), "status: {status_json}");

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn model_ingest_fails_closed_on_mismatched_embedder_with_reindex_hint() {
        let base = std::env::temp_dir().join("holix_tdd_m13_003_mismatch");
        let _ = std::fs::remove_dir_all(&base);
        let repo = base.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        std::fs::write(repo.join("lib.rs"), "pub fn pinned() -> u32 { 42 }\n").unwrap();

        let exe = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .join("target")
            .join("debug")
            .join(if cfg!(windows) { "holix.exe" } else { "holix" });

        let first = std::process::Command::new(&exe)
            .current_dir(&repo)
            .args(["ingest", "."])
            .output()
            .unwrap();
        assert!(first.status.success(), "{}", String::from_utf8_lossy(&first.stderr));

        let vdb_path = repo.join(".holix/router.vdb");
        let before_vdb = std::fs::read(&vdb_path).unwrap_or_default();

        // Explicit --model code on a feature_hash:64 repo without reindex must fail closed.
        let second = std::process::Command::new(&exe)
            .current_dir(&repo)
            .args(["ingest", ".", "--model", "code"])
            .output()
            .unwrap();
        assert!(
            !second.status.success(),
            "ingest with mismatched --model must fail closed without reindex"
        );
        let stderr = String::from_utf8_lossy(&second.stderr);
        assert!(
            stderr.contains("holix reindex --model code"),
            "expected actionable reindex hint, got: {stderr}"
        );
        let after_vdb = std::fs::read(&vdb_path).unwrap_or_default();
        assert_eq!(before_vdb, after_vdb, "router.vdb must not be modified on fail-closed error");

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn build_embed_text_formats_file_parent_symbol_doc_and_filtered_calls() {
        use std::collections::BTreeMap;
        use holix_rs::ingest_bytes;
        use holix_rs::semantic::{Embedder, FeatureHashEmbedder};

        let calls = vec![
            "pub".to_string(),
            "fn".to_string(),
            "unwrap".to_string(),
            "clone".to_string(),
            "len".to_string(),
            "to_string".to_string(),
            "c1".to_string(),
            "c1".to_string(),
            "c2".to_string(),
            "c3".to_string(),
            "c4".to_string(),
            "c5".to_string(),
            "c6".to_string(),
            "c7".to_string(),
            "c8".to_string(),
            "c9".to_string(),
        ];
        let formatted = super::format_embed_text(
            "router",
            Some("OrionRouter"),
            "open",
            Some("Opens router cleanly."),
            &calls,
        );
        assert_eq!(
            formatted,
            "router OrionRouter open Opens router cleanly. c1 c2 c3 c4 c5 c6 c7 c8"
        );
        for filler in ["pub", "fn", "unwrap", "clone", "len", "to_string", "c9"] {
            assert!(
                !formatted.split_whitespace().any(|w| w == filler),
                "unexpected filler/overflow token {filler} in {formatted:?}"
            );
        }

        // Compact display label preserved in IndexSnapshot, while embed_text distinguishes OrionRouter::open vs IndexStore::open
        let mut snap = IndexSnapshot::default();
        ingest_bytes(
            &mut snap,
            "src/router.rs".to_string(),
            None,
            "rs",
            b"struct OrionRouter;\nimpl OrionRouter {\n    /// Opens router cleanly.\n    pub fn open() {}\n}\n",
            true,
            BTreeMap::new(),
        )
        .unwrap();
        ingest_bytes(
            &mut snap,
            "src/store.rs".to_string(),
            None,
            "rs",
            b"struct IndexStore;\nimpl IndexStore {\n    /// Opens store cleanly.\n    pub fn open() {}\n}\n",
            true,
            BTreeMap::new(),
        )
        .unwrap();

        let router_open = snap
            .projections
            .values()
            .find(|p| p.label.starts_with("OrionRouter::open"))
            .expect("expected OrionRouter::open projection");
        let store_open = snap
            .projections
            .values()
            .find(|p| p.label.starts_with("IndexStore::open"))
            .expect("expected IndexStore::open projection");

        assert!(
            !router_open.label.contains("src/router.rs"),
            "display label must stay compact: {}",
            router_open.label
        );
        let et_router = super::build_embed_text(&snap, router_open);
        let et_store = super::build_embed_text(&snap, store_open);
        assert!(et_router.starts_with("router OrionRouter open "), "got: {et_router}");
        assert!(et_store.starts_with("store IndexStore open "), "got: {et_store}");

        let v1 = FeatureHashEmbedder.embed(&et_router).unwrap();
        let v2 = FeatureHashEmbedder.embed(&et_store).unwrap();
        assert_ne!(v1, v2, "vectors for OrionRouter::open and IndexStore::open must differ");
    }

    #[test]
    fn sync_router_groups_by_asset_without_per_projection_reparse() {
        let dir = std::env::temp_dir().join(format!(
            "holix_m21_002_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let c_path = dir.join("slab_ops.c");
        let mut src = String::new();
        for i in 0..10 {
            src.push_str(&format!(
                "void helper_{i}(void) {{}}\nvoid fn_{i}(void) {{ helper_{i}(); }}\n"
            ));
        }
        std::fs::write(&c_path, &src).unwrap();

        let mut snap = IndexSnapshot::default();
        holix_rs::ingest::ingest_bytes(
            &mut snap,
            c_path.to_string_lossy().to_string(),
            None,
            "c",
            src.as_bytes(),
            true,
            std::collections::BTreeMap::new(),
        )
        .unwrap();
        assert!(snap.projections.len() >= 10);

        // 1) Persisted callees survive SQLite round-trip and avoid disk reads.
        let db_path = dir.join("index.db");
        holix_rs::persist::save_snapshot(&db_path, &snap).unwrap();
        let loaded = holix_rs::persist::load_snapshot(&db_path).unwrap();
        let fn_5 = loaded
            .projections
            .values()
            .find(|p| p.label.starts_with("fn_5"))
            .expect("fn_5 projection");
        let fn_5_id = fn_5.id;
        std::fs::remove_file(&c_path).unwrap();
        let embed_no_disk = super::build_embed_text(&loaded, fn_5);
        assert!(
            embed_no_disk.contains("helper_5"),
            "expected persisted callee helper_5 without disk read, got: {embed_no_disk}"
        );

        // 2) Legacy NULL callees fallback groups by asset_id and parses at most once per file.
        std::fs::write(&c_path, &src).unwrap();
        let mut legacy = loaded;
        legacy.projection_callees.clear();
        let changed: Vec<u32> = legacy.projections.keys().copied().collect();
        let parses = std::sync::atomic::AtomicUsize::new(0);
        let grouped = super::extract_calls_grouped_by_asset_with_counter(
            &legacy,
            &changed,
            &parses,
        );
        assert_eq!(
            parses.load(std::sync::atomic::Ordering::Relaxed),
            1,
            "must parse each asset at most once across all its projections"
        );
        assert!(
            grouped
                .get(&fn_5_id)
                .is_some_and(|calls| calls.iter().any(|c| c == "helper_5")),
            "grouped parse must still recover helper_5"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
