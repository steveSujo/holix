use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// Single federated repository mount entry in `registry.toml` or `mounts.toml`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MountEntry {
    pub alias: String,
    pub path: String,
    #[serde(default = "default_readonly")]
    pub readonly: bool,
}

fn default_readonly() -> bool {
    true
}

impl MountEntry {
    /// Returns the mounted repository root as a `PathBuf`.
    pub fn root_path(&self) -> PathBuf {
        PathBuf::from(&self.path)
    }

    /// Returns the mounted repository's `.holix/index.db` path.
    pub fn db_path(&self) -> PathBuf {
        self.root_path().join(".holix").join("index.db")
    }
}

/// TOML wrapper holding `[[mounts]]` entries.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MountConfig {
    #[serde(default)]
    pub mounts: Vec<MountEntry>,
}

/// Validates that `alias` is non-empty, ASCII `[a-zA-Z0-9_-]+`, and not reserved (`local`, `self`).
pub fn validate_alias(alias: &str) -> Result<(), String> {
    if alias.is_empty() {
        return Err("mount alias cannot be empty".to_string());
    }
    if alias.eq_ignore_ascii_case("local") || alias.eq_ignore_ascii_case("self") {
        return Err(format!("mount alias `{alias}` is reserved"));
    }
    if !alias
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
    {
        return Err(format!(
            "mount alias `{alias}` must match [a-zA-Z0-9_-]+"
        ));
    }
    Ok(())
}

/// Normalizes `path` with forward slashes, canonicalizing existing targets and stripping Windows `\\?\` prefixes.
pub fn normalize_mount_path(path: &Path) -> Result<String, String> {
    let resolved = if path.exists() {
        std::fs::canonicalize(path).map_err(|e| e.to_string())?
    } else if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .map_err(|e| e.to_string())?
            .join(path)
    };
    let raw = resolved.to_string_lossy();
    let stripped = if let Some(unc) = raw.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{unc}")
    } else if let Some(plain) = raw.strip_prefix(r"\\?\") {
        plain.to_string()
    } else {
        raw.into_owned()
    };
    Ok(stripped.replace('\\', "/"))
}

/// Returns `~/.holix/registry.toml` when `USERPROFILE` or `HOME` is set.
pub fn global_registry_path() -> Option<PathBuf> {
    let home = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME"))?;
    Some(PathBuf::from(home).join(".holix").join("registry.toml"))
}

/// Returns `<workspace>/.holix/mounts.toml`.
pub fn local_mounts_path(workspace_root: &Path) -> PathBuf {
    workspace_root.join(".holix").join("mounts.toml")
}

/// Reads one `MountConfig` TOML file, returning an empty config when absent.
pub fn read_mount_config(path: &Path) -> Result<MountConfig, String> {
    if !path.exists() {
        return Ok(MountConfig::default());
    }
    let text = std::fs::read_to_string(path).map_err(|e| e.to_string())?;
    if text.trim().is_empty() {
        return Ok(MountConfig::default());
    }
    toml::from_str(&text).map_err(|e| format!("invalid TOML in {}: {e}", path.display()))
}

/// Merges global `registry.toml` and local `mounts.toml` into an alias-sorted map (local overrides global).
pub fn load_merged_mounts(
    global_path: Option<&Path>,
    local_path: &Path,
) -> Result<BTreeMap<String, MountEntry>, String> {
    let mut merged = BTreeMap::new();
    if let Some(gp) = global_path {
        for entry in read_mount_config(gp)?.mounts {
            validate_alias(&entry.alias)?;
            merged.insert(entry.alias.clone(), entry);
        }
    }
    for entry in read_mount_config(local_path)?.mounts {
        validate_alias(&entry.alias)?;
        merged.insert(entry.alias.clone(), entry);
    }
    Ok(merged)
}

/// Validates and upserts `entry` into `config_path`, keeping entries sorted by `alias`.
pub fn upsert_mount(config_path: &Path, entry: MountEntry) -> Result<(), String> {
    validate_alias(&entry.alias)?;
    let existing = read_mount_config(config_path)?;
    let mut by_alias: BTreeMap<String, MountEntry> = existing
        .mounts
        .into_iter()
        .map(|m| (m.alias.clone(), m))
        .collect();
    by_alias.insert(entry.alias.clone(), entry);
    let updated = MountConfig {
        mounts: by_alias.into_values().collect(),
    };
    if let Some(parent) = config_path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
    }
    let body = toml::to_string_pretty(&updated).map_err(|e| e.to_string())?;
    std::fs::write(config_path, body).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::{
        load_merged_mounts, normalize_mount_path, upsert_mount, validate_alias, MountEntry,
    };
    use holix_core_verified::coords::Modality;
    use holix_rs::persist::{
        content_hash_64, load_snapshot_readonly, save_snapshot, IndexSnapshot,
    };
    use holix_rs::store::AssetRecord;

    #[test]
    fn validates_aliases_and_strips_verbatim_prefix() {
        assert!(validate_alias("crate-a").is_ok());
        assert!(validate_alias("dmz_01").is_ok());
        assert!(validate_alias("").is_err());
        assert!(validate_alias("local").is_err());
        assert!(validate_alias("self").is_err());
        assert!(validate_alias("a/b").is_err());
        assert!(validate_alias("a#b").is_err());
        assert!(validate_alias("a@b").is_err());
        assert!(validate_alias("has space").is_err());

        let cwd = std::env::current_dir().unwrap();
        let norm = normalize_mount_path(&cwd).unwrap();
        assert!(!norm.starts_with(r"\\?\"));
        assert!(!norm.contains('\\'));
    }

    #[test]
    fn loads_global_and_local_mounts_and_opens_readonly_wal() {
        let base = std::env::temp_dir().join("holix_m8_registry_test");
        let _ = std::fs::remove_dir_all(&base);
        let upstream = base.join("crate-a");
        let dmz = base.join("dmz");
        let local_ws = base.join("ws");
        std::fs::create_dir_all(&upstream).unwrap();
        std::fs::create_dir_all(&dmz).unwrap();
        std::fs::create_dir_all(&local_ws).unwrap();

        let global_cfg = base.join("global_registry.toml");
        let local_cfg = local_ws.join(".holix").join("mounts.toml");

        upsert_mount(
            &global_cfg,
            MountEntry {
                alias: "dmz".to_string(),
                path: normalize_mount_path(&dmz).unwrap(),
                readonly: false,
            },
        )
        .unwrap();
        upsert_mount(
            &global_cfg,
            MountEntry {
                alias: "crate-a".to_string(),
                path: normalize_mount_path(&base.join("old")).unwrap(),
                readonly: true,
            },
        )
        .unwrap();
        upsert_mount(
            &local_cfg,
            MountEntry {
                alias: "crate-a".to_string(),
                path: normalize_mount_path(&upstream).unwrap(),
                readonly: true,
            },
        )
        .unwrap();

        let merged = load_merged_mounts(Some(&global_cfg), &local_cfg).unwrap();
        assert_eq!(merged.len(), 2);
        assert!(!merged["dmz"].readonly);
        assert!(merged["crate-a"].readonly);
        assert_eq!(merged["crate-a"].path, normalize_mount_path(&upstream).unwrap());

        // Write WAL SQLite DB in upstream, then open read-only without SQLITE_BUSY.
        let db_path = merged["crate-a"].db_path();
        let mut snap = IndexSnapshot::default();
        snap.assets.insert(
            1,
            (
                AssetRecord {
                    asset_id: 1,
                    modality: Modality::Text,
                    payload_len: 5,
                    uri: "lib.rs".to_string(),
                    mtime_ms: 0,
                    locator: None,
                    immutable: false,
                    tags: std::collections::BTreeMap::new(),
                },
                content_hash_64(b"fn f()"),
            ),
        );
        save_snapshot(&db_path, &snap).unwrap();

        let ro_snap = load_snapshot_readonly(&db_path).unwrap();
        assert_eq!(ro_snap.assets.len(), 1);

        // 0-byte DB fails gracefully with empty snapshot instead of SQLITE error.
        let empty_db = merged["dmz"].db_path();
        std::fs::create_dir_all(empty_db.parent().unwrap()).unwrap();
        std::fs::write(&empty_db, b"").unwrap();
        let empty_snap = load_snapshot_readonly(&empty_db).unwrap();
        assert!(empty_snap.assets.is_empty());

        let _ = std::fs::remove_dir_all(&base);
    }
}
