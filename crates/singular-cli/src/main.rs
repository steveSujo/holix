mod mcp;
mod skill;

use std::io::{BufReader, BufWriter};
use std::path::PathBuf;

use clap::{Parser, Subcommand};
use singular_rs::persist::{load_snapshot, save_snapshot, IndexSnapshot};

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
    }
}
