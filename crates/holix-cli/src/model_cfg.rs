use std::path::{Path, PathBuf};
use std::sync::Arc;

#[cfg(feature = "m2v")]
use holix_rs::semantic::M2vEmbedder;
use holix_rs::semantic::{Embedder, FeatureHashEmbedder};
use holix_rs::store_manager::StoreManifest;

/// Maps short user-facing aliases (`base`, `code`, `retrieval`, `fast`) to canonical `.m2v` IDs.
pub fn resolve_model_alias(spec: &str) -> String {
    let trimmed = spec.trim();
    match trimmed {
        "hash" | "feature_hash:64" => "feature_hash:64".to_string(),
        "base" => "m2v:blink-8m-256".to_string(),
        "code" => "m2v:potion-code-16m-256".to_string(),
        "retrieval" => "m2v:potion-retrieval-32m-256".to_string(),
        "fast" => "m2v:potion-base-2m-256".to_string(),
        other if Path::new(other).is_file() => format!("m2v:{other}"),
        other if other.starts_with("m2v:") => other.to_string(),
        other => format!("m2v:{other}"),
    }
}

fn strip_m2v_id(embedder_id: &str) -> Option<&str> {
    let raw = embedder_id.strip_prefix("m2v:")?;
    if let Some((name, suffix)) = raw.rsplit_once(":0x") {
        if suffix.len() == 8 && suffix.chars().all(|c| c.is_ascii_hexdigit()) {
            return Some(name);
        }
    }
    Some(raw)
}

/// Returns `~/.holix` using `HOME` or `USERPROFILE`.
pub fn holix_home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
        .map(|h| h.join(".holix"))
}

/// Returns `~/.holix/models`.
pub fn models_cache_dir() -> Option<PathBuf> {
    holix_home_dir().map(|h| h.join("models"))
}

/// Maps a canonical `m2v:<name>[:0x<crc32>]` ID to a local `.m2v` file path.
pub fn local_model_path(embedder_id: &str) -> Option<PathBuf> {
    let name = strip_m2v_id(embedder_id)?;
    let direct = PathBuf::from(name);
    if direct.is_file() {
        return Some(direct);
    }
    let sanitized = name.replace('/', "--");
    let filename = if sanitized.ends_with(".m2v") {
        sanitized
    } else {
        format!("{sanitized}.m2v")
    };
    models_cache_dir().map(|d| d.join(filename))
}

/// Reads `default_model` from `~/.holix/config.toml` when present.
pub fn read_user_default_model() -> Option<String> {
    let cfg_path = holix_home_dir()?.join("config.toml");
    let raw = std::fs::read_to_string(cfg_path).ok()?;
    let val: toml::Value = toml::from_str(&raw).ok()?;
    val.get("default_model")
        .and_then(|v| v.as_str())
        .map(resolve_model_alias)
}

/// Writes `default_model` into `~/.holix/config.toml`, preserving existing keys.
pub fn write_user_default_model(spec: &str) -> std::io::Result<String> {
    let canonical = resolve_model_alias(spec);
    let Some(home) = holix_home_dir() else {
        return Err(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            "HOME/USERPROFILE not set",
        ));
    };
    std::fs::create_dir_all(&home)?;
    let cfg_path = home.join("config.toml");
    let mut table = std::fs::read_to_string(&cfg_path)
        .ok()
        .and_then(|raw| toml::from_str::<toml::Table>(&raw).ok())
        .unwrap_or_default();
    table.insert(
        "default_model".to_string(),
        toml::Value::String(canonical.clone()),
    );
    let body = toml::to_string_pretty(&table).unwrap_or_default();
    std::fs::write(cfg_path, body)?;
    Ok(canonical)
}

/// Reads the pinned `StoreManifest` for `db_path` from either `store/CURRENT/manifest.json` or `.holix/manifest.json`.
pub fn read_pinned_manifest(db_path: &Path) -> Option<StoreManifest> {
    let dot_holix = db_path.parent()?;
    let store_current = dot_holix.join("store").join("CURRENT");
    if let Ok(gen_name) = std::fs::read_to_string(&store_current) {
        let gen_manifest = dot_holix
            .join("store")
            .join(gen_name.trim())
            .join("manifest.json");
        if let Ok(raw) = std::fs::read_to_string(gen_manifest) {
            if let Ok(m) = StoreManifest::from_json(&raw) {
                return Some(m);
            }
        }
    }
    let flat_manifest = dot_holix.join("manifest.json");
    std::fs::read_to_string(flat_manifest)
        .ok()
        .and_then(|raw| StoreManifest::from_json(&raw).ok())
}

/// Persists `manifest.json` alongside `db_path` (and updates active `store/CURRENT/manifest.json` if present).
pub fn write_pinned_manifest(db_path: &Path, manifest: &StoreManifest) -> std::io::Result<()> {
    let Some(dot_holix) = db_path.parent() else {
        return Ok(());
    };
    std::fs::create_dir_all(dot_holix)?;
    std::fs::write(dot_holix.join("manifest.json"), manifest.to_json())?;
    let store_current = dot_holix.join("store").join("CURRENT");
    if let Ok(gen_name) = std::fs::read_to_string(&store_current) {
        let gen_manifest = dot_holix
            .join("store")
            .join(gen_name.trim())
            .join("manifest.json");
        if gen_manifest.parent().is_some_and(Path::exists) {
            std::fs::write(gen_manifest, manifest.to_json())?;
        }
    }
    Ok(())
}

/// Resolves active embedder ID in strict priority:
/// `--model` flag > pinned `manifest.json` > `~/.holix/config.toml` > `feature_hash:64`.
pub fn resolve_embedder_id(cli_model: Option<&str>, db_path: &Path) -> String {
    if let Some(m) = cli_model {
        return resolve_model_alias(m);
    }
    if let Some(pinned) = read_pinned_manifest(db_path) {
        return pinned.embedder_id;
    }
    if let Some(user_default) = read_user_default_model() {
        return user_default;
    }
    "feature_hash:64".to_string()
}

/// Returns `true` when `path` is an intact `.m2v` file passing CRC32 verification.
pub fn is_model_complete(path: &Path) -> bool {
    if !path.is_file() {
        return false;
    }
    #[cfg(feature = "m2v")]
    {
        M2vEmbedder::open(path, "verify", true).is_ok()
    }
    #[cfg(not(feature = "m2v"))]
    {
        std::fs::metadata(path).is_ok_and(|meta| meta.is_file() && meta.len() > 64)
    }
}

/// Loads an `Embedder` offline for `embedder_id`.
/// Returns `(Arc<dyn Embedder>, Option<warning_message>)` so callers degrade cleanly to FTS5 / hash fallback.
pub fn load_embedder_offline(embedder_id: &str) -> (Arc<dyn Embedder>, Option<String>) {
    if embedder_id == "feature_hash:64" {
        return (Arc::new(FeatureHashEmbedder), None);
    }
    if let Some(path) = local_model_path(embedder_id) {
        if path.is_file() {
            #[cfg(feature = "m2v")]
            {
                match M2vEmbedder::open(&path, embedder_id, false) {
                    Ok(m) => return (Arc::new(m), None),
                    Err(e) => {
                        let short = strip_m2v_id(embedder_id).unwrap_or(embedder_id);
                        return (
                            Arc::new(FeatureHashEmbedder),
                            Some(format!(
                                "holix: failed to load local model '{embedder_id}' ({e}); run `holix model pull {short}` — falling back to FTS5 lexical discovery"
                            )),
                        );
                    }
                }
            }
            #[cfg(not(feature = "m2v"))]
            {
                return (
                    Arc::new(FeatureHashEmbedder),
                    Some(format!(
                        "holix: model '{embedder_id}' requires the `m2v` feature — falling back to FTS5 lexical discovery"
                    )),
                );
            }
        }
    }
    let short = strip_m2v_id(embedder_id).unwrap_or(embedder_id);
    (
        Arc::new(FeatureHashEmbedder),
        Some(format!(
            "holix: pinned model '{embedder_id}' weights missing locally; run `holix model pull {short}` — falling back to FTS5 lexical discovery"
        )),
    )
}

#[cfg(feature = "m2v")]
struct StagingGuard {
    path: PathBuf,
    active: bool,
}

#[cfg(feature = "m2v")]
impl Drop for StagingGuard {
    fn drop(&mut self) {
        if self.active {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

/// Downloads and CRC32-verifies a single `.m2v` model file into `~/.holix/models/<name>.m2v`.
/// Skips re-downloading intact `.m2v` files and replaces corrupt/truncated files atomically.
pub fn pull_model_weights(embedder_id: &str) -> Result<PathBuf, String> {
    #[cfg(not(feature = "m2v"))]
    {
        let _ = embedder_id;
        return Err("`holix model pull` requires the `m2v` feature".to_string());
    }
    #[cfg(feature = "m2v")]
    {
        let name = strip_m2v_id(embedder_id)
            .ok_or_else(|| format!("'{embedder_id}' is not a downloadable m2v ID"))?;
        let dest_path = local_model_path(embedder_id)
            .ok_or_else(|| "HOME/USERPROFILE is not set; cannot locate ~/.holix/models".to_string())?;
        if is_model_complete(&dest_path) {
            return Ok(dest_path);
        }
        let parent = dest_path
            .parent()
            .ok_or_else(|| format!("invalid cache path {}", dest_path.display()))?;
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("failed to create {}: {e}", parent.display()))?;

        let file_name = dest_path
            .file_name()
            .and_then(|s| s.to_str())
            .ok_or_else(|| format!("invalid cache file {}", dest_path.display()))?;
        let stage_path = parent.join(format!("{file_name}.tmp-{}", std::process::id()));
        if stage_path.exists() {
            let _ = std::fs::remove_file(&stage_path);
        }
        let mut guard = StagingGuard {
            path: stage_path.clone(),
            active: true,
        };

        let hf_endpoint = std::env::var("HF_ENDPOINT")
            .ok()
            .map(|s| s.trim().trim_end_matches('/').to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "https://huggingface.co".to_string());
        let hf_token = std::env::var("HF_TOKEN")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());

        let m2v_file = if name.ends_with(".m2v") {
            name.to_string()
        } else {
            format!("{name}.m2v")
        };
        let url = if name.contains('/') {
            format!("{hf_endpoint}/{name}/resolve/main/{m2v_file}")
        } else {
            format!("{hf_endpoint}/dataDaemon/m2v-models/resolve/main/{m2v_file}")
        };

        let mut req = ureq::get(&url);
        if let Some(ref tok) = hf_token {
            req = req.set("Authorization", &format!("Bearer {tok}"));
        }
        let resp = req
            .call()
            .map_err(|e| format!("failed to download {url}: {e}"))?;
        let expected_len = resp
            .header("Content-Length")
            .and_then(|v| v.parse::<u64>().ok());
        let mut out = std::fs::File::create(&stage_path)
            .map_err(|e| format!("failed to create {}: {e}", stage_path.display()))?;
        let mut reader = resp.into_reader();
        let written = std::io::copy(&mut reader, &mut out)
            .map_err(|e| format!("failed reading {url}: {e}"))?;
        drop(out);
        if written == 0 {
            return Err(format!("downloaded {m2v_file} from {url} is empty (0 bytes)"));
        }
        if let Some(exp) = expected_len {
            if written != exp {
                return Err(format!(
                    "truncated download for {m2v_file}: expected {exp} bytes, got {written}"
                ));
            }
        }

        M2vEmbedder::open(&stage_path, embedder_id, true)
            .map_err(|e| format!("CRC32/layout verification failed for {m2v_file}: {e}"))?;

        if dest_path.exists() {
            let _ = std::fs::remove_file(&dest_path);
        }
        std::fs::rename(&stage_path, &dest_path)
            .map_err(|e| format!("failed to commit {}: {e}", dest_path.display()))?;
        guard.active = false;
        Ok(dest_path)
    }
}
