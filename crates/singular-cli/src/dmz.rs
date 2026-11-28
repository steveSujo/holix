use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use singular_rs::persist::{content_hash_64, load_snapshot, save_snapshot, IndexSnapshot};

use crate::mcp::ingest_single_file_into_snapshot;
use crate::sync::file_mtime_ms;
use crate::uri::{format_projection_ref, normalize_rel_path, parse_uri};

/// Lifecycle status for a cross-repo DMZ report note.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReportStatus {
    Open,
    Workaround,
    Fixed,
}

impl ReportStatus {
    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "open" => Ok(Self::Open),
            "workaround" => Ok(Self::Workaround),
            "fixed" => Ok(Self::Fixed),
            other => Err(format!(
                "invalid status '{other}'; expected 'open', 'workaround', or 'fixed'"
            )),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Workaround => "workaround",
            Self::Fixed => "fixed",
        }
    }
}

/// Input payload for creating or updating a DMZ Markdown report.
#[derive(Debug, Clone)]
pub struct ReportRequest {
    pub id: Option<String>,
    pub target: String,
    pub reported_from: String,
    pub status: ReportStatus,
    pub title: String,
    pub body: String,
}

/// Result returned after atomically writing and indexing a DMZ report.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReportWritten {
    pub id: String,
    pub rel_path: String,
    pub abs_path: PathBuf,
    pub dmz_ref: String,
    pub status: ReportStatus,
    pub target: String,
}

/// Scaffolds a Git-ready DMZ Markdown repository at `root`.
pub fn init_dmz_repo(root: &Path) -> Result<(), String> {
    std::fs::create_dir_all(root.join("crates")).map_err(|e| e.to_string())?;
    std::fs::create_dir_all(root.join("resolved")).map_err(|e| e.to_string())?;
    std::fs::create_dir_all(root.join(".singular")).map_err(|e| e.to_string())?;

    let gitignore = root.join(".gitignore");
    if !gitignore.exists() {
        std::fs::write(&gitignore, ".singular/\n").map_err(|e| e.to_string())?;
    }

    let readme = root.join("README.md");
    if !readme.exists() {
        std::fs::write(
            &readme,
            "# Singular Global DMZ\n\nCross-repo notes and issue reports indexed by Singular.\n",
        )
        .map_err(|e| e.to_string())?;
    }

    let db_path = root.join(".singular").join("index.db");
    if !db_path.exists() {
        let mut snap = IndexSnapshot::default();
        snap.roots.insert(".".to_string());
        save_snapshot(&db_path, &snap).map_err(|e| format!("{e:?}"))?;
    }
    Ok(())
}

fn sanitize_report_id(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || !trimmed
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return Err(format!(
            "report id '{raw}' must be non-empty and match [a-zA-Z0-9_-]+"
        ));
    }
    Ok(trimmed.to_string())
}

fn generate_report_id(target: &str, body: &str) -> String {
    let ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let mut seed = Vec::with_capacity(target.len() + body.len() + 1);
    seed.extend_from_slice(target.as_bytes());
    seed.push(b'\n');
    seed.extend_from_slice(body.as_bytes());
    let short_hash = content_hash_64(&seed) & 0xffff_ffff;
    format!("rep-{ms}-{short_hash:08x}")
}

fn quote_yaml(value: &str) -> String {
    let escaped = value.replace('\\', "\\\\").replace('"', "\\\"");
    format!("\"{escaped}\"")
}

fn atomic_write_file(dest: &Path, content: &[u8]) -> Result<(), String> {
    if let Some(parent) = dest.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let tmp_name = format!(
        ".{}.tmp.{}",
        dest.file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("report"),
        std::process::id()
    );
    let tmp_path = dest.with_file_name(tmp_name);
    std::fs::write(&tmp_path, content).map_err(|e| e.to_string())?;
    if dest.exists() {
        std::fs::remove_file(dest).map_err(|e| e.to_string())?;
    }
    if let Err(err) = std::fs::rename(&tmp_path, dest) {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(err.to_string());
    }
    Ok(())
}

/// Atomically writes a DMZ Markdown report and auto-ingests it into `<dmz_root>/.singular/index.db`.
/// Fails closed whenever `readonly == true`.
pub fn write_dmz_report(
    dmz_alias: &str,
    dmz_root: &Path,
    readonly: bool,
    req: &ReportRequest,
) -> Result<ReportWritten, String> {
    if readonly {
        return Err(format!(
            "ReadOnlyMountBlocked: cannot write report to read-only mount '{dmz_alias}'"
        ));
    }

    let parsed_target = parse_uri(&req.target)?;
    let report_id = match &req.id {
        Some(raw) => sanitize_report_id(raw)?,
        None => generate_report_id(&req.target, &req.body),
    };

    let rel_path = match req.status {
        ReportStatus::Fixed => format!("resolved/{report_id}.md"),
        ReportStatus::Open | ReportStatus::Workaround => {
            format!("crates/{}/{report_id}.md", parsed_target.repo)
        }
    };
    let rel_norm = normalize_rel_path(&rel_path);
    let abs_path = dmz_root.join(&rel_norm);

    let title = req.title.trim();
    let heading = if title.is_empty() {
        report_id.as_str()
    } else {
        title
    };
    let markdown = format!(
        "---\nid: {}\ntarget: {}\nreported_from: {}\nstatus: {}\n---\n\n# {}\n\n{}\n",
        quote_yaml(&report_id),
        quote_yaml(&req.target),
        quote_yaml(&req.reported_from),
        quote_yaml(req.status.as_str()),
        heading,
        req.body.trim_end()
    );

    atomic_write_file(&abs_path, markdown.as_bytes())?;

    let db_path = dmz_root.join(".singular").join("index.db");
    let mut snap = if db_path.exists() {
        load_snapshot(&db_path).map_err(|e| format!("{e:?}"))?
    } else {
        IndexSnapshot::default()
    };

    let existing_id = snap
        .assets
        .values()
        .find(|(a, _)| normalize_rel_path(&a.uri) == rel_norm)
        .map(|(a, _)| a.asset_id);
    if let Some(aid) = existing_id {
        snap.drop_asset(aid);
    }
    let mtime_ms = file_mtime_ms(&abs_path);
    ingest_single_file_into_snapshot(
        &mut snap,
        Path::new(&rel_norm),
        rel_norm.clone(),
        existing_id,
        markdown.as_bytes(),
        mtime_ms,
    )?;
    save_snapshot(&db_path, &snap).map_err(|e| format!("{e:?}"))?;

    let asset_id = snap
        .assets
        .values()
        .find(|(a, _)| normalize_rel_path(&a.uri) == rel_norm)
        .map(|(a, _)| a.asset_id);
    let dmz_ref = asset_id
        .and_then(|aid| {
            snap.projections
                .values()
                .find(|p| p.asset_id == aid)
                .map(|p| format_projection_ref(dmz_alias, &rel_norm, p.coord))
        })
        .unwrap_or_else(|| format!("singular://{dmz_alias}/{rel_norm}"));

    Ok(ReportWritten {
        id: report_id,
        rel_path: rel_norm,
        abs_path,
        dmz_ref,
        status: req.status,
        target: req.target.clone(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scaffolds_dmz_writes_report_and_blocks_readonly_mounts() {
        let base = std::env::temp_dir().join("singular_m8_4_dmz_tests");
        let _ = std::fs::remove_dir_all(&base);
        let dmz_root = base.join("dmz");

        init_dmz_repo(&dmz_root).expect("init dmz");
        assert!(dmz_root.join("crates").is_dir());
        assert!(dmz_root.join("resolved").is_dir());
        assert!(dmz_root.join(".gitignore").is_file());
        assert!(dmz_root.join(".singular").join("index.db").is_file());

        let req = ReportRequest {
            id: Some("issue-001".to_string()),
            target: "singular://crate-a/src/lib.rs#b:0-42".to_string(),
            reported_from: "cli-b".to_string(),
            status: ReportStatus::Open,
            title: "Tile edge panic".to_string(),
            body: "Boundary off-by-one when width is zero.".to_string(),
        };

        // Fail closed on readonly = true mounts.
        let ro_err = write_dmz_report("crate-a", &dmz_root, true, &req).unwrap_err();
        assert!(ro_err.contains("ReadOnlyMountBlocked"));
        assert!(!dmz_root
            .join("crates")
            .join("crate-a")
            .join("issue-001.md")
            .exists());

        // Write succeed on readonly = false, quotes YAML, and auto-ingests relative URI.
        let written = write_dmz_report("dmz", &dmz_root, false, &req).expect("write open report");
        assert_eq!(written.rel_path, "crates/crate-a/issue-001.md");
        assert!(written.dmz_ref.starts_with("singular://dmz/crates/crate-a/issue-001.md#"));
        let disk_md = std::fs::read_to_string(&written.abs_path).unwrap();
        assert!(disk_md.contains("target: \"singular://crate-a/src/lib.rs#b:0-42\""));
        assert!(disk_md.contains("status: \"open\""));

        let snap = load_snapshot(&dmz_root.join(".singular").join("index.db")).unwrap();
        assert!(snap
            .assets
            .values()
            .any(|(a, _)| a.uri == "crates/crate-a/issue-001.md"));

        // Overwrite existing id on Windows (e.g. open -> workaround) succeeds cleanly.
        let update_req = ReportRequest {
            status: ReportStatus::Workaround,
            body: "Use clamped width.".to_string(),
            ..req
        };
        let updated = write_dmz_report("dmz", &dmz_root, false, &update_req).expect("overwrite");
        let updated_md = std::fs::read_to_string(&updated.abs_path).unwrap();
        assert!(updated_md.contains("status: \"workaround\""));

        let _ = std::fs::remove_dir_all(&base);
    }
}
