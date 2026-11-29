mod dmz;
mod mcp;
mod registry;
mod skill;
mod sync;
mod uri;

use std::io::{BufReader, BufWriter};
use std::path::PathBuf;

use clap::{Parser, Subcommand};
use holix_rs::persist::{load_snapshot, load_snapshot_readonly, save_snapshot, IndexSnapshot};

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
    },
    /// Run the MCP stdio server (JSON-RPC 2.0)
    Serve,
    /// Print index database counts (assets, projections, concepts, edges, blackboard)
    Status,
    /// Render the version-stamped SKILL.md for agent discovery
    Skill,
    /// Register a read-only or read-write mounted repository alias
    Mount {
        /// Short alias used in holix://<alias>/... URIs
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
    Reindex,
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
        Commands::Ingest { path, no_semantic } => {
            let mut snap = if cli.db.exists() {
                load_snapshot(&cli.db).unwrap_or_else(|e| {
                    eprintln!("holix: failed to load {}: {e:?}", cli.db.display());
                    std::process::exit(1);
                })
            } else {
                IndexSnapshot::default()
            };
            let old_proj_ids: Vec<u32> = snap.projections.keys().copied().collect();
            match mcp::ingest_path_into_snapshot(&mut snap, &path) {
                Ok((ingested, skipped)) => {
                    if let Err(e) = save_snapshot(&cli.db, &snap) {
                        eprintln!("holix: failed to save {}: {e:?}", cli.db.display());
                        std::process::exit(1);
                    }
                    let vectors = if no_semantic {
                        0
                    } else {
                        let removed: Vec<u32> = old_proj_ids
                            .into_iter()
                            .filter(|pid| !snap.projections.contains_key(pid))
                            .collect();
                        match sync_router_from_snapshot(&cli.db, &snap, &removed, false) {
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
        Commands::Status => {
            if !cli.db.exists() {
                println!("holix: no index at {}", cli.db.display());
                return;
            }
            match load_snapshot(&cli.db) {
                Ok(snap) => println!(
                    "holix: db={} assets={} projections={} concepts={} edges={} blackboard={}",
                    cli.db.display(),
                    snap.assets.len(),
                    snap.projections.len(),
                    snap.concept_nodes.len(),
                    snap.edges.len(),
                    snap.blackboard.len()
                ),
                Err(e) => {
                    eprintln!("holix: status error: {e:?}");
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
        Commands::Reindex => match run_reindex(&cli.db) {
            Ok((vdb_path, count)) => {
                println!("holix: reindexed {count} vectors into {}", vdb_path.display());
            }
            Err(e) => {
                eprintln!("holix: reindex error: {e}");
                std::process::exit(1);
            }
        },
    }
}

pub(crate) fn sync_router_from_snapshot(
    db_path: &std::path::Path,
    snap: &IndexSnapshot,
    removed_proj_ids: &[u32],
    clean: bool,
) -> Result<(PathBuf, usize), String> {
    use holix_rs::semantic::{
        Embedder, FeatureHashEmbedder, OrionRouter, SemanticId, SemanticKind, VectorRouter,
    };
    let vdb_path = db_path
        .parent()
        .unwrap_or_else(|| std::path::Path::new("."))
        .join("router.vdb");
    if clean {
        let _ = std::fs::remove_file(&vdb_path);
        let _ = std::fs::remove_file(format!("{}.delta", vdb_path.display()));
    }
    let mut router = OrionRouter::open(&vdb_path).map_err(|e| e.to_string())?;
    for &pid in removed_proj_ids {
        let _ = router.delete(SemanticId::new(SemanticKind::Fold, u64::from(pid)));
    }
    let embedder = FeatureHashEmbedder;
    let mut count = 0usize;
    for (&pid, proj) in &snap.projections {
        if let Ok(vec) = embedder.embed(&proj.label) {
            router
                .upsert(SemanticId::new(SemanticKind::Fold, u64::from(pid)), &vec)
                .map_err(|e| e.to_string())?;
            count += 1;
        }
    }
    Ok((vdb_path, count))
}

fn run_reindex(db_path: &std::path::Path) -> Result<(PathBuf, usize), String> {
    let snap = load_snapshot_readonly(db_path).map_err(|e| format!("{e:?}"))?;
    sync_router_from_snapshot(db_path, &snap, &[], true)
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
}
