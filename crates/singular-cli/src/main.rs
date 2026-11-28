mod dmz;
mod mcp;
mod registry;
mod skill;
mod sync;
mod uri;

use std::io::{BufReader, BufWriter};
use std::path::PathBuf;

use clap::{Parser, Subcommand};
use singular_rs::persist::{load_snapshot, load_snapshot_readonly, save_snapshot, IndexSnapshot};

#[derive(Debug, Parser)]
#[command(
    name = "singular",
    version,
    about = "Singular formal-verified context-lean index CLI & MCP server"
)]
struct Cli {
    /// Path to the SQLite index database
    #[arg(long, default_value = ".singular/index.db")]
    db: PathBuf,
    #[command(subcommand)]
    command: Commands,
}

#[derive(Debug, Subcommand)]
enum Commands {
    /// Index a file or directory into .singular/index.db
    Ingest {
        /// File or directory path to ingest
        path: PathBuf,
    },
    /// Run the MCP stdio server (JSON-RPC 2.0)
    Serve,
    /// Print index database counts (assets, projections, concepts, edges, blackboard)
    Status,
    /// Render the version-stamped SKILL.md for agent discovery
    Skill,
    /// Register a read-only or read-write mounted repository alias
    Mount {
        /// Short alias used in singular://<alias>/... URIs
        alias: String,
        /// Path to the mounted repository root
        path: PathBuf,
        /// Allow writes (used for DMZ report repositories)
        #[arg(long)]
        rw: bool,
        /// Write to ~/.singular/registry.toml instead of .singular/mounts.toml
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
}

#[derive(Debug, Subcommand)]
enum DmzCommands {
    /// Initialize a Git-ready Global DMZ repository (crates/, resolved/, .singular/)
    Init {
        /// Directory path for the new DMZ repository
        path: PathBuf,
    },
}

fn main() {
    let cli = Cli::parse();
    match cli.command {
        Commands::Ingest { path } => {
            let mut snap = if cli.db.exists() {
                load_snapshot(&cli.db).unwrap_or_else(|e| {
                    eprintln!("singular: failed to load {}: {e:?}", cli.db.display());
                    std::process::exit(1);
                })
            } else {
                IndexSnapshot::default()
            };
            match mcp::ingest_path_into_snapshot(&mut snap, &path) {
                Ok((ingested, skipped)) => {
                    if let Err(e) = save_snapshot(&cli.db, &snap) {
                        eprintln!("singular: failed to save {}: {e:?}", cli.db.display());
                        std::process::exit(1);
                    }
                    println!(
                        "singular: ingested={ingested} skipped={skipped} assets={} projections={}",
                        snap.assets.len(),
                        snap.projections.len()
                    );
                }
                Err(e) => {
                    eprintln!("singular: ingest error: {e}");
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
                eprintln!("singular: stdio server error: {e}");
                std::process::exit(1);
            }
        }
        Commands::Status => {
            if !cli.db.exists() {
                println!("singular: no index at {}", cli.db.display());
                return;
            }
            match load_snapshot(&cli.db) {
                Ok(snap) => println!(
                    "singular: db={} assets={} projections={} concepts={} edges={} blackboard={}",
                    cli.db.display(),
                    snap.assets.len(),
                    snap.projections.len(),
                    snap.concept_nodes.len(),
                    snap.edges.len(),
                    snap.blackboard.len()
                ),
                Err(e) => {
                    eprintln!("singular: status error: {e:?}");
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
                eprintln!("singular: mount path error: {e}");
                std::process::exit(1);
            });
            let cfg_path = if global {
                registry::global_registry_path().unwrap_or_else(|| {
                    eprintln!("singular: cannot resolve home directory for --global");
                    std::process::exit(1);
                })
            } else {
                let cwd = std::env::current_dir().unwrap_or_else(|e| {
                    eprintln!("singular: cwd error: {e}");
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
                eprintln!("singular: mount error: {e}");
                std::process::exit(1);
            }
            let mode = if rw { "rw" } else { "ro" };
            println!("singular: mounted {alias} ({mode}) -> {norm_path} in {}", cfg_path.display());
        }
        Commands::Mounts => {
            let cwd = std::env::current_dir().unwrap_or_else(|e| {
                eprintln!("singular: cwd error: {e}");
                std::process::exit(1);
            });
            let local_cfg = registry::local_mounts_path(&cwd);
            let global_cfg = registry::global_registry_path();
            let mounts = registry::load_merged_mounts(global_cfg.as_deref(), &local_cfg)
                .unwrap_or_else(|e| {
                    eprintln!("singular: mounts error: {e}");
                    std::process::exit(1);
                });
            if mounts.is_empty() {
                println!("singular: no mounts configured");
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
                Ok(()) => println!("singular: initialized DMZ repo at {}", path.display()),
                Err(e) => {
                    eprintln!("singular: dmz init error: {e}");
                    std::process::exit(1);
                }
            },
        },
    }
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

    use singular_rs::persist::IndexSnapshot;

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
}
