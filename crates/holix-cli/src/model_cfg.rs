use std::path::{Path, PathBuf};

use holix_rs::semantic::{Embedder, FeatureHashEmbedder, Model2VecEmbedder};
use holix_rs::store_manager::StoreManifest;

/// Maps short user-facing aliases (`base`, `code`, `retrieval`, `fast`) to canonical embedder IDs.
pub fn resolve_model_alias(spec: &str) -> String {
    let trimmed = spec.trim();
    match trimmed {
        "hash" | "feature_hash:64" => "feature_hash:64".to_string(),
        "base" => "model2vec:minishlab/potion-base-4M".to_string(),
        "code" => "model2vec:minishlab/potion-code-16M-v2".to_string(),
        "retrieval" => "model2vec:minishlab/potion-retrieval-32M".to_string(),
        "fast" => "model2vec:minishlab/potion-base-2M".to_string(),
        other if Path::new(other).is_dir() => format!("model2vec:{other}"),
        other if other.starts_with("model2vec:") => other.to_string(),
        other => format!("model2vec:{other}"),
    }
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

/// Maps a canonical `model2vec:<name>` ID to a local directory inside `~/.holix/models/` or direct path.
pub fn local_model_dir(embedder_id: &str) -> Option<PathBuf> {
    let suffix = embedder_id.strip_prefix("model2vec:")?;
    let direct = PathBuf::from(suffix);
    if direct.is_dir() {
        return Some(direct);
    }
    let sanitized = suffix.replace('/', "--");
    models_cache_dir().map(|d| d.join(sanitized))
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

/// Loads an `Embedder` offline for `embedder_id`.
/// Returns `(embedder, Option<warning_message>)` so callers degrade cleanly to FTS5 / hash fallback.
pub fn load_embedder_offline(embedder_id: &str) -> (Box<dyn Embedder>, Option<String>) {
    if embedder_id == "feature_hash:64" {
        return (Box::new(FeatureHashEmbedder), None);
    }
    if let Some(dir) = local_model_dir(embedder_id) {
        if dir.is_dir() && dir.join("tokenizer.json").exists() {
            match Model2VecEmbedder::load_local(&dir, embedder_id, true) {
                Ok(m) => return (Box::new(m), None),
                Err(e) => {
                    let short = embedder_id.strip_prefix("model2vec:").unwrap_or(embedder_id);
                    return (
                        Box::new(FeatureHashEmbedder),
                        Some(format!(
                            "holix: failed to load local model '{embedder_id}' ({e}); run `holix model pull {short}` — falling back to FTS5 lexical discovery"
                        )),
                    );
                }
            }
        }
    }
    let short = embedder_id.strip_prefix("model2vec:").unwrap_or(embedder_id);
    (
        Box::new(FeatureHashEmbedder),
        Some(format!(
            "holix: pinned model '{embedder_id}' weights missing locally; run `holix model pull {short}` — falling back to FTS5 lexical discovery"
        )),
    )
}
