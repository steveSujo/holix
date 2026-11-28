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
#[command(name = "singular", about = "Singular formal-verified context-lean index CLI & MCP server")]
struct Cli {
    #[arg(long, default_value = ".singular/index.db")]
    db: PathBuf,
    #[command(subcommand)]
    command: Commands,
}

#[derive(Debug, Subcommand)]
enum Commands {
    Ingest { path: PathBuf },
    Serve,
    Status,
    Skill,
    Mount {
        alias: String,
        path: PathBuf,
        #[arg(long)]
        rw: bool,
        #[arg(long)]
        global: bool,
    },
    Mounts,
    Dmz {
        #[command(subcommand)]
        command: DmzCommands,
    },
}

#[derive(Debug, Subcommand)]
enum DmzCommands {
    Init { path: PathBuf },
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
                    eprintln!(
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
                eprintln!("singular: no index at {}", cli.db.display());
                return;
            }
            match load_snapshot(&cli.db) {
                Ok(snap) => eprintln!(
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
            let norm_path = registry::normalize_mount_path(&path).unwrap_or_else(|e| {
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
            eprintln!("singular: mounted {alias} ({mode}) -> {norm_path} in {}", cfg_path.display());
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
                eprintln!("singular: no mounts configured");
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
