use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use holix_core_verified::coords::{BoundingBox, Coordinate, Modality};
use holix_core_verified::lattice::{EdgeRole, NodeRefCore};
use holix_core_verified::tokens::TokenKind;

use crate::blackboard::{Blackboard, BlackboardEntry};
use crate::lattice_index::{ConceptLatticeIndex, ConceptNode};
use crate::store::{AssetRecord, FoldedProjection, IndexStore, StoreError};

/// Splits snake_case and camelCase identifiers into extra lexical tokens appended for FTS5 indexing.
pub fn split_identifier_fts_text(label: &str) -> String {
    let mut extras = Vec::new();
    for word in label.split(|c: char| !c.is_alphanumeric() && c != '_') {
        if word.contains('_') {
            for part in word.split('_').filter(|p| !p.is_empty()) {
                extras.push(part.to_string());
            }
        }
        let mut cur = String::new();
        for ch in word.chars() {
            if ch == '_' {
                if !cur.is_empty() {
                    extras.push(std::mem::take(&mut cur));
                }
                continue;
            }
            if ch.is_uppercase() && !cur.is_empty() && cur.chars().last().is_some_and(char::is_lowercase) {
                extras.push(std::mem::take(&mut cur));
            }
            cur.push(ch);
        }
        if !cur.is_empty() && cur != word {
            extras.push(cur);
        }
    }
    if extras.is_empty() {
        label.to_string()
    } else {
        format!("{label} {}", extras.join(" "))
    }
}

/// Deterministic FNV-1a 64-bit content hash for index-only change detection.
pub fn content_hash_64(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf29ce484222325;
    for &b in bytes {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    hash
}

/// Streaming FNV-1a hasher for large files so hydration checks never buffer entire files.
#[derive(Debug, Clone, Copy)]
pub struct StreamingHash64 {
    state: u64,
}

impl Default for StreamingHash64 {
    fn default() -> Self {
        Self {
            state: 0xcbf29ce484222325,
        }
    }
}

impl StreamingHash64 {
    pub fn update(&mut self, chunk: &[u8]) {
        for &b in chunk {
            self.state ^= u64::from(b);
            self.state = self.state.wrapping_mul(0x100000001b3);
        }
    }

    pub fn finish(self) -> u64 {
        self.state
    }
}

/// Errors emitted when persisting or loading an index database.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PersistError {
    Io(String),
    CorruptSchema(String),
    Store(StoreError),
    Sqlite(String),
}

impl From<StoreError> for PersistError {
    fn from(err: StoreError) -> Self {
        Self::Store(err)
    }
}

/// Deterministic, index-only snapshot of assets, folded projections, lattice nodes/edges, and blackboard notes.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct IndexSnapshot {
    pub assets: BTreeMap<u64, (AssetRecord, u64)>,
    pub projections: BTreeMap<u32, FoldedProjection>,
    pub projection_callees: BTreeMap<u32, String>,
    pub concept_nodes: BTreeMap<u32, (ConceptNode, String)>,
    pub edges: Vec<(NodeRefCore, u32, EdgeRole)>,
    pub blackboard: Vec<BlackboardEntry>,
    pub roots: BTreeSet<String>,
}

impl IndexSnapshot {
    /// Returns `true` when `asset_id` already exists with identical `content_hash`.
    pub fn is_unchanged(&self, asset_id: u64, content_hash: u64) -> bool {
        matches!(self.assets.get(&asset_id), Some((_, h)) if *h == content_hash)
    }

    /// Atomically drops an asset's projections and projection-sourced edges before re-ingesting.
    pub fn drop_asset(&mut self, asset_id: u64) {
        self.assets.remove(&asset_id);
        let removed_proj_ids: Vec<u32> = self
            .projections
            .iter()
            .filter(|(_, p)| p.asset_id == asset_id)
            .map(|(id, _)| *id)
            .collect();
        for pid in &removed_proj_ids {
            self.projections.remove(pid);
            self.projection_callees.remove(pid);
        }
        self.edges.retain(|(src, _, _)| match src {
            NodeRefCore::Projection { proj_id, .. } => !removed_proj_ids.contains(proj_id),
            NodeRefCore::Concept { .. } => true,
        });
    }

    /// Rebuilds live `IndexStore`, `ConceptLatticeIndex`, and `Blackboard` instances with full validation.
    pub fn restore(
        &self,
    ) -> Result<(IndexStore, ConceptLatticeIndex, Blackboard, u32), PersistError> {
        let mut store = IndexStore::new();
        for (asset, _) in self.assets.values() {
            store.register_asset(asset.clone())?;
        }
        let mut max_proj_id = 0u32;
        for proj in self.projections.values() {
            max_proj_id = max_proj_id.max(proj.id);
            store.insert_projection(proj.clone())?;
        }
        for (&pid, callees) in &self.projection_callees {
            store.insert_projection_callees(pid, callees.clone());
        }

        let mut lattice = ConceptLatticeIndex::new();
        for (node, _) in self.concept_nodes.values() {
            lattice
                .add_node(node.clone())
                .map_err(|e| PersistError::CorruptSchema(format!("lattice node: {e:?}")))?;
        }
        for &(src, dst, role) in &self.edges {
            lattice
                .add_upward_edge(src, dst, role)
                .map_err(|e| PersistError::CorruptSchema(format!("lattice edge: {e:?}")))?;
        }

        let mut bb = Blackboard::new();
        for entry in &self.blackboard {
            bb.post(entry.clone());
        }

        Ok((store, lattice, bb, max_proj_id.saturating_add(1)))
    }
}

pub fn modality_to_str(m: Modality) -> &'static str {
    match m {
        Modality::Text => "text",
        Modality::Pdf => "pdf",
        Modality::Audio => "audio",
        Modality::Video => "video",
        Modality::Binary => "binary",
    }
}

pub fn str_to_modality(s: &str) -> Result<Modality, PersistError> {
    match s {
        "text" => Ok(Modality::Text),
        "pdf" => Ok(Modality::Pdf),
        "audio" => Ok(Modality::Audio),
        "video" => Ok(Modality::Video),
        "binary" => Ok(Modality::Binary),
        other => Err(PersistError::CorruptSchema(format!(
            "unknown modality: {other}"
        ))),
    }
}

pub fn encode_coord(c: Coordinate) -> String {
    match c {
        Coordinate::TextRange {
            start_char,
            end_char,
        } => format!("text:{start_char}:{end_char}"),
        Coordinate::PdfRegion { page, bbox } => format!(
            "pdf:{page}:{}:{}:{}:{}",
            bbox.x, bbox.y, bbox.width, bbox.height
        ),
        Coordinate::MediaTimestamp { start_ms, end_ms } => format!("media:{start_ms}:{end_ms}"),
        Coordinate::BinarySpan {
            byte_offset,
            length,
        } => format!("bin:{byte_offset}:{length}"),
    }
}

pub fn decode_coord(s: &str) -> Result<Coordinate, PersistError> {
    let parts: Vec<&str> = s.split(':').collect();
    match parts.as_slice() {
        ["text", a, b] => Ok(Coordinate::TextRange {
            start_char: a
                .parse()
                .map_err(|_| PersistError::CorruptSchema(s.to_string()))?,
            end_char: b
                .parse()
                .map_err(|_| PersistError::CorruptSchema(s.to_string()))?,
        }),
        ["pdf", p, x, y, w, h] => Ok(Coordinate::PdfRegion {
            page: p
                .parse()
                .map_err(|_| PersistError::CorruptSchema(s.to_string()))?,
            bbox: BoundingBox {
                x: x.parse()
                    .map_err(|_| PersistError::CorruptSchema(s.to_string()))?,
                y: y.parse()
                    .map_err(|_| PersistError::CorruptSchema(s.to_string()))?,
                width: w
                    .parse()
                    .map_err(|_| PersistError::CorruptSchema(s.to_string()))?,
                height: h
                    .parse()
                    .map_err(|_| PersistError::CorruptSchema(s.to_string()))?,
            },
        }),
        ["media", a, b] => Ok(Coordinate::MediaTimestamp {
            start_ms: a
                .parse()
                .map_err(|_| PersistError::CorruptSchema(s.to_string()))?,
            end_ms: b
                .parse()
                .map_err(|_| PersistError::CorruptSchema(s.to_string()))?,
        }),
        ["bin", a, b] => Ok(Coordinate::BinarySpan {
            byte_offset: a
                .parse()
                .map_err(|_| PersistError::CorruptSchema(s.to_string()))?,
            length: b
                .parse()
                .map_err(|_| PersistError::CorruptSchema(s.to_string()))?,
        }),
        _ => Err(PersistError::CorruptSchema(format!("bad coord: {s}"))),
    }
}

pub fn role_to_str(r: EdgeRole) -> &'static str {
    match r {
        EdgeRole::Defines => "defines",
        EdgeRole::Overrides => "overrides",
        EdgeRole::Illustrates => "illustrates",
        EdgeRole::Evidences => "evidences",
    }
}

pub fn str_to_role(s: &str) -> Result<EdgeRole, PersistError> {
    match s {
        "defines" => Ok(EdgeRole::Defines),
        "overrides" => Ok(EdgeRole::Overrides),
        "illustrates" => Ok(EdgeRole::Illustrates),
        "evidences" => Ok(EdgeRole::Evidences),
        _ => Err(PersistError::CorruptSchema(format!("bad role: {s}"))),
    }
}

pub fn encode_kinds(kinds: &[TokenKind]) -> String {
    kinds
        .iter()
        .map(|k| match k {
            TokenKind::Semantic => "S",
            TokenKind::OpaqueTransport => "O",
        })
        .collect::<Vec<_>>()
        .join(",")
}

pub fn decode_kinds(s: &str) -> Result<Vec<TokenKind>, PersistError> {
    if s.is_empty() {
        return Ok(Vec::new());
    }
    s.split(',')
        .map(|part| match part {
            "S" => Ok(TokenKind::Semantic),
            "O" => Ok(TokenKind::OpaqueTransport),
            _ => Err(PersistError::CorruptSchema(format!("bad kind: {part}"))),
        })
        .collect()
}

fn push_json_escaped(out: &mut String, s: &str) {
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c => out.push(c),
        }
    }
    out.push('"');
}

/// Serializes `tags` deterministically as a compact JSON object without requiring `serde_json`.
pub fn encode_tags_json(tags: &BTreeMap<String, String>) -> String {
    let mut out = String::from("{");
    for (idx, (k, v)) in tags.iter().enumerate() {
        if idx > 0 {
            out.push(',');
        }
        push_json_escaped(&mut out, k);
        out.push(':');
        push_json_escaped(&mut out, v);
    }
    out.push('}');
    out
}

fn parse_json_str(chars: &mut std::iter::Peekable<std::str::Chars<'_>>) -> Result<String, PersistError> {
    if chars.next() != Some('"') {
        return Err(PersistError::CorruptSchema("expected JSON string".into()));
    }
    let mut out = String::new();
    while let Some(ch) = chars.next() {
        match ch {
            '"' => return Ok(out),
            '\\' => match chars.next() {
                Some('"') => out.push('"'),
                Some('\\') => out.push('\\'),
                Some('n') => out.push('\n'),
                Some('r') => out.push('\r'),
                Some('t') => out.push('\t'),
                Some(other) => out.push(other),
                None => return Err(PersistError::CorruptSchema("unterminated JSON escape".into())),
            },
            c => out.push(c),
        }
    }
    Err(PersistError::CorruptSchema("unterminated JSON string".into()))
}

/// Parses a JSON object emitted by `encode_tags_json` into a `BTreeMap<String, String>`.
pub fn decode_tags_json(raw: &str) -> Result<BTreeMap<String, String>, PersistError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed == "{}" {
        return Ok(BTreeMap::new());
    }
    let mut chars = trimmed.chars().peekable();
    if chars.next() != Some('{') {
        return Err(PersistError::CorruptSchema("tags_json must start with '{'".into()));
    }
    let mut out = BTreeMap::new();
    loop {
        while matches!(chars.peek(), Some(c) if c.is_whitespace()) {
            chars.next();
        }
        if chars.peek() == Some(&'}') {
            chars.next();
            break;
        }
        let key = parse_json_str(&mut chars)?;
        while matches!(chars.peek(), Some(c) if c.is_whitespace()) {
            chars.next();
        }
        if chars.next() != Some(':') {
            return Err(PersistError::CorruptSchema("expected ':' in tags_json".into()));
        }
        while matches!(chars.peek(), Some(c) if c.is_whitespace()) {
            chars.next();
        }
        let val = parse_json_str(&mut chars)?;
        out.insert(key, val);
        while matches!(chars.peek(), Some(c) if c.is_whitespace()) {
            chars.next();
        }
        match chars.peek() {
            Some(&',') => {
                chars.next();
            }
            Some(&'}') => {
                chars.next();
                break;
            }
            _ => return Err(PersistError::CorruptSchema("expected ',' or '}' in tags_json".into())),
        }
    }
    Ok(out)
}

#[cfg(feature = "sqlite")]
pub mod sqlite_db {
    use std::path::Path;

    use rusqlite::{params, Connection};
    use holix_core_verified::lattice::NodeRefCore;

    use super::{
        decode_coord, decode_kinds, decode_tags_json, encode_coord, encode_kinds, encode_tags_json,
        modality_to_str, role_to_str, str_to_modality, str_to_role, IndexSnapshot, PersistError,
    };
    use crate::store::Depth0Cluster;
    use crate::blackboard::BlackboardEntry;
    use crate::lattice_index::ConceptNode;
    use crate::store::{AssetRecord, FoldedProjection};

    fn map_sql(err: rusqlite::Error) -> PersistError {
        PersistError::Sqlite(err.to_string())
    }

    fn open_configured(path: &Path) -> Result<Connection, PersistError> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)
                    .map_err(|e| PersistError::Io(e.to_string()))?;
            }
        }
        let conn = Connection::open(path).map_err(map_sql)?;
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA synchronous = NORMAL;
             PRAGMA busy_timeout = 5000;
             PRAGMA foreign_keys = ON;
             CREATE TABLE IF NOT EXISTS assets (
                 asset_id INTEGER PRIMARY KEY,
                 uri TEXT NOT NULL,
                 content_hash TEXT NOT NULL,
                 payload_len INTEGER NOT NULL,
                 modality TEXT NOT NULL,
                 mtime_ms INTEGER NOT NULL DEFAULT 0,
                 locator TEXT,
                 immutable INTEGER NOT NULL DEFAULT 0,
                 tags_json TEXT NOT NULL DEFAULT '{}'
             );
             CREATE TABLE IF NOT EXISTS roots (
                 path TEXT PRIMARY KEY
             );
             CREATE TABLE IF NOT EXISTS projections (
                 proj_id INTEGER PRIMARY KEY,
                 asset_id INTEGER NOT NULL REFERENCES assets(asset_id) ON DELETE CASCADE,
                 modality TEXT NOT NULL,
                 extractor_id INTEGER NOT NULL,
                 coord TEXT NOT NULL,
                 kinds TEXT NOT NULL,
                 label TEXT NOT NULL DEFAULT '',
                 callees TEXT
             );
             CREATE TABLE IF NOT EXISTS folded_layers (
                 proj_id INTEGER NOT NULL REFERENCES projections(proj_id) ON DELETE CASCADE,
                 layer_idx INTEGER NOT NULL,
                 token_count INTEGER NOT NULL,
                 PRIMARY KEY (proj_id, layer_idx)
             );
             CREATE TABLE IF NOT EXISTS concept_nodes (
                 node_id INTEGER PRIMARY KEY,
                 rank INTEGER NOT NULL,
                 label TEXT NOT NULL,
                 gist TEXT NOT NULL
             );
             CREATE TABLE IF NOT EXISTS upward_edges (
                 edge_id INTEGER PRIMARY KEY AUTOINCREMENT,
                 src_kind TEXT NOT NULL,
                 src_id INTEGER NOT NULL,
                 src_rank INTEGER NOT NULL,
                 src_opaque INTEGER NOT NULL,
                 target_node_id INTEGER NOT NULL REFERENCES concept_nodes(node_id) ON DELETE CASCADE,
                 role TEXT NOT NULL
             );
             CREATE TABLE IF NOT EXISTS blackboard_entries (
                 entry_id INTEGER PRIMARY KEY AUTOINCREMENT,
                 author TEXT NOT NULL,
                 concept_node_id INTEGER,
                 asset_id INTEGER,
                 summary TEXT NOT NULL,
                 evidence_csv TEXT NOT NULL
             );
             CREATE VIRTUAL TABLE IF NOT EXISTS projections_fts USING fts5(
                 proj_id UNINDEXED,
                 asset_id UNINDEXED,
                 label,
                 uri,
                 tokenize='unicode61'
             );
             CREATE TABLE IF NOT EXISTS semantic_edges (
                 edge_id INTEGER PRIMARY KEY AUTOINCREMENT,
                 src_kind INTEGER NOT NULL,
                 src_id INTEGER NOT NULL,
                 dst_kind INTEGER NOT NULL,
                 dst_id INTEGER NOT NULL,
                 relation TEXT NOT NULL,
                 weight REAL NOT NULL,
                 evidence TEXT NOT NULL DEFAULT '',
                 created_at INTEGER NOT NULL DEFAULT 0
             );
             CREATE INDEX IF NOT EXISTS idx_semantic_edges_src ON semantic_edges(src_kind, src_id);
             CREATE INDEX IF NOT EXISTS idx_semantic_edges_dst ON semantic_edges(dst_kind, dst_id);
             CREATE TABLE IF NOT EXISTS annotations (
                 annotation_id INTEGER PRIMARY KEY AUTOINCREMENT,
                 target_ref TEXT NOT NULL,
                 asset_uri TEXT NOT NULL DEFAULT '',
                 anchor_hash TEXT NOT NULL DEFAULT '',
                 author TEXT NOT NULL DEFAULT 'agent',
                 severity TEXT NOT NULL DEFAULT 'info',
                 body TEXT NOT NULL,
                 tags_json TEXT NOT NULL DEFAULT '{}',
                 created_at INTEGER NOT NULL DEFAULT 0
             );
             CREATE TABLE IF NOT EXISTS depth0_clusters (
                 cluster_id INTEGER PRIMARY KEY,
                 asset_id INTEGER NOT NULL REFERENCES assets(asset_id) ON DELETE CASCADE,
                 start_proj_id INTEGER NOT NULL,
                 end_proj_id INTEGER NOT NULL
             );
             CREATE INDEX IF NOT EXISTS idx_depth0_clusters_asset ON depth0_clusters(asset_id);
             CREATE TABLE IF NOT EXISTS corpus_mean (
                 id INTEGER PRIMARY KEY CHECK (id = 1),
                 dim INTEGER NOT NULL,
                 mean_blob BLOB NOT NULL
             );
             CREATE VIRTUAL TABLE IF NOT EXISTS annotations_fts USING fts5(
                 annotation_id UNINDEXED,
                 target_ref,
                 body,
                 tokenize='unicode61'
             );
             CREATE VIRTUAL TABLE IF NOT EXISTS blackboard_fts USING fts5(
                 entry_id UNINDEXED,
                 session_id UNINDEXED,
                 entry_type UNINDEXED,
                 status UNINDEXED,
                 summary,
                 linked_refs,
                 tokenize='unicode61'
             );",
        )
        .map_err(map_sql)?;
        let _ = conn.execute(
            "ALTER TABLE blackboard_entries ADD COLUMN session_id TEXT NOT NULL DEFAULT 'global'",
            [],
        );
        let _ = conn.execute(
            "ALTER TABLE blackboard_entries ADD COLUMN entry_type TEXT NOT NULL DEFAULT 'fact'",
            [],
        );
        let _ = conn.execute(
            "ALTER TABLE blackboard_entries ADD COLUMN status TEXT NOT NULL DEFAULT 'active'",
            [],
        );
        let _ = conn.execute(
            "ALTER TABLE blackboard_entries ADD COLUMN linked_refs TEXT NOT NULL DEFAULT ''",
            [],
        );
        let _ = conn.execute(
            "ALTER TABLE blackboard_entries ADD COLUMN version INTEGER NOT NULL DEFAULT 1",
            [],
        );
        let _ = conn.execute(
            "ALTER TABLE blackboard_entries ADD COLUMN created_at INTEGER NOT NULL DEFAULT 0",
            [],
        );
        let _ = conn.execute(
            "ALTER TABLE projections ADD COLUMN label TEXT NOT NULL DEFAULT ''",
            [],
        );
        let _ = conn.execute(
            "ALTER TABLE projections ADD COLUMN callees TEXT",
            [],
        );
        let _ = conn.execute(
            "CREATE INDEX IF NOT EXISTS idx_projections_asset_proj ON projections(asset_id, proj_id)",
            [],
        );
        let _ = conn.execute(
            "ALTER TABLE assets ADD COLUMN mtime_ms INTEGER NOT NULL DEFAULT 0",
            [],
        );
        let _ = conn.execute(
            "ALTER TABLE assets ADD COLUMN locator TEXT",
            [],
        );
        let _ = conn.execute(
            "ALTER TABLE assets ADD COLUMN immutable INTEGER NOT NULL DEFAULT 0",
            [],
        );
        let _ = conn.execute(
            "ALTER TABLE assets ADD COLUMN tags_json TEXT NOT NULL DEFAULT '{}'",
            [],
        );
        let fts_count: i64 = conn
            .query_row("SELECT COUNT(*) FROM projections_fts", [], |r| r.get(0))
            .unwrap_or(0);
        if fts_count == 0 {
            let _ = conn.execute(
                "INSERT INTO projections_fts (proj_id, asset_id, label, uri)
                 SELECT p.proj_id, p.asset_id, p.label, a.uri
                 FROM projections p
                 JOIN assets a ON a.asset_id = p.asset_id",
                [],
            );
        }
        Ok(conn)
    }

    /// Persists an `IndexSnapshot` atomically into `.holix/index.db` without storing raw file bytes.
    pub fn save_sqlite_delta(
        path: &Path,
        snap: &IndexSnapshot,
        removed_asset_ids: &[u64],
        dirty_asset_ids: &[u64],
        removed_proj_ids: &[u32],
    ) -> Result<(), PersistError> {
        let mut conn = open_configured(path)?;
        let tx = conn.transaction().map_err(map_sql)?;
        {
            let mut stmt_root = tx
                .prepare("INSERT OR IGNORE INTO roots (path) VALUES (?1)")
                .map_err(map_sql)?;
            for root in &snap.roots {
                stmt_root.execute(params![root]).map_err(map_sql)?;
            }
        }
        {
            let mut stmt_del_fts = tx
                .prepare("DELETE FROM projections_fts WHERE asset_id = ?1")
                .map_err(map_sql)?;
            let mut stmt_del_asset = tx
                .prepare("DELETE FROM assets WHERE asset_id = ?1")
                .map_err(map_sql)?;
            for &aid in removed_asset_ids.iter().chain(dirty_asset_ids.iter()) {
                let aid_i64 = i64::try_from(aid)
                    .map_err(|_| PersistError::CorruptSchema("asset_id overflow".into()))?;
                stmt_del_fts.execute(params![aid_i64]).map_err(map_sql)?;
                stmt_del_asset.execute(params![aid_i64]).map_err(map_sql)?;
            }
        }
        {
            let mut stmt_del_upward = tx
                .prepare("DELETE FROM upward_edges WHERE src_kind = 'proj' AND src_id = ?1")
                .map_err(map_sql)?;
            let mut stmt_del_sem = tx
                .prepare(
                    "DELETE FROM semantic_edges WHERE (src_kind = 1 AND src_id = ?1) OR (dst_kind = 1 AND dst_id = ?1)",
                )
                .map_err(map_sql)?;
            for &pid in removed_proj_ids {
                let pid_i64 = i64::from(pid);
                stmt_del_upward.execute(params![pid_i64]).map_err(map_sql)?;
                stmt_del_sem.execute(params![pid_i64]).map_err(map_sql)?;
            }
        }
        {
            let dirty_set: std::collections::HashSet<u64> =
                dirty_asset_ids.iter().copied().collect();
            let mut stmt_ins_asset = tx
                .prepare(
                    "INSERT INTO assets (asset_id, uri, content_hash, payload_len, modality, mtime_ms, locator, immutable, tags_json) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                )
                .map_err(map_sql)?;
            for &aid in dirty_asset_ids {
                if let Some((asset, hash)) = snap.assets.get(&aid) {
                    let tags_json = encode_tags_json(&asset.tags);
                    stmt_ins_asset
                        .execute(params![
                            i64::try_from(asset.asset_id)
                                .map_err(|_| PersistError::CorruptSchema("asset_id overflow".into()))?,
                            asset.uri,
                            format!("{hash:016x}"),
                            i64::try_from(asset.payload_len)
                                .map_err(|_| PersistError::CorruptSchema("payload_len overflow".into()))?,
                            modality_to_str(asset.modality),
                            i64::try_from(asset.mtime_ms)
                                .map_err(|_| PersistError::CorruptSchema("mtime_ms overflow".into()))?,
                            asset.locator,
                            i64::from(asset.immutable),
                            tags_json,
                        ])
                        .map_err(map_sql)?;
                }
            }
            let mut stmt_ins_proj = tx
                .prepare(
                    "INSERT INTO projections (proj_id, asset_id, modality, extractor_id, coord, kinds, label, callees) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                )
                .map_err(map_sql)?;
            let mut stmt_ins_fts = tx
                .prepare(
                    "INSERT INTO projections_fts (proj_id, asset_id, label, uri) VALUES (?1, ?2, ?3, ?4)",
                )
                .map_err(map_sql)?;
            let mut stmt_ins_layer = tx
                .prepare(
                    "INSERT INTO folded_layers (proj_id, layer_idx, token_count) VALUES (?1, ?2, ?3)",
                )
                .map_err(map_sql)?;
            for proj in snap.projections.values() {
                if !dirty_set.contains(&proj.asset_id) {
                    continue;
                }
                let asset_uri = snap
                    .assets
                    .get(&proj.asset_id)
                    .map(|(a, _)| a.uri.as_str())
                    .unwrap_or("");
                let pid_i64 = i64::from(proj.id);
                let aid_i64 = i64::try_from(proj.asset_id)
                    .map_err(|_| PersistError::CorruptSchema("asset_id overflow".into()))?;
                stmt_ins_proj
                    .execute(params![
                        pid_i64,
                        aid_i64,
                        modality_to_str(proj.modality),
                        i64::from(proj.extractor_id),
                        encode_coord(proj.coord),
                        encode_kinds(&proj.kinds),
                        proj.label,
                        snap.projection_callees.get(&proj.id).map(String::as_str),
                    ])
                    .map_err(map_sql)?;
                let fts_label = super::split_identifier_fts_text(&proj.label);
                stmt_ins_fts
                    .execute(params![pid_i64, aid_i64, fts_label, asset_uri])
                    .map_err(map_sql)?;
                for (idx, &tok) in proj.layer_tokens.iter().enumerate() {
                    stmt_ins_layer
                        .execute(params![
                            pid_i64,
                            i64::try_from(idx)
                                .map_err(|_| PersistError::CorruptSchema("layer_idx overflow".into()))?,
                            i64::from(tok),
                        ])
                        .map_err(map_sql)?;
                }
            }
        }
        tx.commit().map_err(map_sql)
    }

    pub fn save_sqlite(path: &Path, snap: &IndexSnapshot) -> Result<(), PersistError> {
        let mut conn = open_configured(path)?;
        let tx = conn.transaction().map_err(map_sql)?;
        tx.execute_batch(
            "DELETE FROM blackboard_entries;
             DELETE FROM upward_edges;
             DELETE FROM concept_nodes;
             DELETE FROM folded_layers;
             DELETE FROM projections_fts;
             DELETE FROM projections;
             DELETE FROM assets;
             DELETE FROM roots;",
        )
        .map_err(map_sql)?;

        for root in &snap.roots {
            tx.execute("INSERT INTO roots (path) VALUES (?1)", params![root])
                .map_err(map_sql)?;
        }

        for (asset, hash) in snap.assets.values() {
            let tags_json = encode_tags_json(&asset.tags);
            tx.execute(
                "INSERT INTO assets (asset_id, uri, content_hash, payload_len, modality, mtime_ms, locator, immutable, tags_json) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                params![
                    i64::try_from(asset.asset_id).map_err(|_| PersistError::CorruptSchema("asset_id overflow".into()))?,
                    asset.uri,
                    format!("{hash:016x}"),
                    i64::try_from(asset.payload_len).map_err(|_| PersistError::CorruptSchema("payload_len overflow".into()))?,
                    modality_to_str(asset.modality),
                    i64::try_from(asset.mtime_ms).map_err(|_| PersistError::CorruptSchema("mtime_ms overflow".into()))?,
                    asset.locator,
                    i64::from(asset.immutable),
                    tags_json,
                ],
            )
            .map_err(map_sql)?;
        }

        for proj in snap.projections.values() {
            let asset_uri = snap
                .assets
                .get(&proj.asset_id)
                .map(|(a, _)| a.uri.as_str())
                .unwrap_or("");
            tx.execute(
                "INSERT INTO projections (proj_id, asset_id, modality, extractor_id, coord, kinds, label, callees) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                params![
                    i64::from(proj.id),
                    i64::try_from(proj.asset_id).map_err(|_| PersistError::CorruptSchema("asset_id overflow".into()))?,
                    modality_to_str(proj.modality),
                    i64::from(proj.extractor_id),
                    encode_coord(proj.coord),
                    encode_kinds(&proj.kinds),
                    proj.label,
                    snap.projection_callees.get(&proj.id).map(String::as_str),
                ],
            )
            .map_err(map_sql)?;
            let fts_label = super::split_identifier_fts_text(&proj.label);
            tx.execute(
                "INSERT INTO projections_fts (proj_id, asset_id, label, uri) VALUES (?1, ?2, ?3, ?4)",
                params![
                    i64::from(proj.id),
                    i64::try_from(proj.asset_id).map_err(|_| PersistError::CorruptSchema("asset_id overflow".into()))?,
                    fts_label,
                    asset_uri,
                ],
            )
            .map_err(map_sql)?;
            for (idx, &tok) in proj.layer_tokens.iter().enumerate() {
                tx.execute(
                    "INSERT INTO folded_layers (proj_id, layer_idx, token_count) VALUES (?1, ?2, ?3)",
                    params![
                        i64::from(proj.id),
                        i64::try_from(idx).map_err(|_| PersistError::CorruptSchema("layer_idx overflow".into()))?,
                        i64::from(tok),
                    ],
                )
                .map_err(map_sql)?;
            }
        }

        for (node, gist) in snap.concept_nodes.values() {
            tx.execute(
                "INSERT INTO concept_nodes (node_id, rank, label, gist) VALUES (?1, ?2, ?3, ?4)",
                params![i64::from(node.node_id), i64::from(node.rank), node.label, gist],
            )
            .map_err(map_sql)?;
        }

        for &(src, target, role) in &snap.edges {
            let (kind, id, rank, opaque) = match src {
                NodeRefCore::Projection {
                    proj_id,
                    is_only_opaque,
                } => ("proj", proj_id, 0u32, i64::from(is_only_opaque)),
                NodeRefCore::Concept { node_id, rank } => ("concept", node_id, rank, 0i64),
            };
            tx.execute(
                "INSERT INTO upward_edges (src_kind, src_id, src_rank, src_opaque, target_node_id, role) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![kind, i64::from(id), i64::from(rank), opaque, i64::from(target), role_to_str(role)],
            )
            .map_err(map_sql)?;
        }

        for entry in &snap.blackboard {
            let ev_csv = entry
                .evidence_proj_ids
                .iter()
                .map(u32::to_string)
                .collect::<Vec<_>>()
                .join(",");
            tx.execute(
                "INSERT INTO blackboard_entries (author, concept_node_id, asset_id, summary, evidence_csv) VALUES (?1, ?2, ?3, ?4, ?5)",
                params![
                    entry.author,
                    entry.concept_node_id.map(i64::from),
                    entry.asset_id.map(|v| v as i64),
                    entry.summary,
                    ev_csv,
                ],
            )
            .map_err(map_sql)?;
        }

        tx.commit().map_err(map_sql)?;
        Ok(())
    }

    /// Loads an `IndexSnapshot` from `.holix/index.db` in deterministic `BTreeMap` order.
    pub fn load_sqlite(path: &Path) -> Result<IndexSnapshot, PersistError> {
        let conn = open_configured(path)?;
        read_snapshot_from_conn(&conn)
    }

    /// Opens an existing `.holix/index.db` read-only with `busy_timeout` and returns an empty snapshot if uninitialized.
    fn open_readonly_conn(path: &Path) -> Result<Option<Connection>, PersistError> {
        let meta = match std::fs::metadata(path) {
            Ok(m) => m,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(PersistError::Io(e.to_string())),
        };
        if meta.len() == 0 {
            return Ok(None);
        }
        let flags = rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY
            | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX;
        let conn = Connection::open_with_flags(path, flags).map_err(map_sql)?;
        conn.execute_batch("PRAGMA busy_timeout = 5000;")
            .map_err(map_sql)?;
        let has_assets: bool = conn
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='assets')",
                [],
                |row| row.get(0),
            )
            .map_err(map_sql)?;
        if !has_assets {
            return Ok(None);
        }
        Ok(Some(conn))
    }

    /// Persists `depth0_clusters` and `corpus_mean` atomically (replacing previous `depth0_clusters`).
    pub fn save_depth0_metadata(
        path: &Path,
        clusters: &[Depth0Cluster],
        corpus_mean: &[f32],
    ) -> Result<(), PersistError> {
        let mut conn = open_configured(path)?;
        let tx = conn.transaction().map_err(map_sql)?;
        tx.execute("DELETE FROM depth0_clusters", [])
            .map_err(map_sql)?;
        {
            let mut stmt = tx
                .prepare(
                    "INSERT INTO depth0_clusters (cluster_id, asset_id, start_proj_id, end_proj_id) VALUES (?1, ?2, ?3, ?4)",
                )
                .map_err(map_sql)?;
            for c in clusters {
                stmt.execute(params![
                    i64::try_from(c.cluster_id)
                        .map_err(|_| PersistError::CorruptSchema("cluster_id overflow".into()))?,
                    i64::try_from(c.asset_id)
                        .map_err(|_| PersistError::CorruptSchema("asset_id overflow".into()))?,
                    i64::from(c.start_proj_id),
                    i64::from(c.end_proj_id),
                ])
                .map_err(map_sql)?;
            }
        }
        let mut blob = Vec::with_capacity(corpus_mean.len() * 4);
        for &v in corpus_mean {
            blob.extend_from_slice(&v.to_le_bytes());
        }
        tx.execute(
            "INSERT INTO corpus_mean (id, dim, mean_blob) VALUES (1, ?1, ?2)
             ON CONFLICT(id) DO UPDATE SET dim = excluded.dim, mean_blob = excluded.mean_blob",
            params![i64::try_from(corpus_mean.len()).unwrap_or(0), blob],
        )
        .map_err(map_sql)?;
        tx.commit().map_err(map_sql)?;
        Ok(())
    }

    /// Replaces `depth0_clusters` rows for a single `asset_id` atomically.
    pub fn replace_depth0_clusters_for_asset(
        path: &Path,
        asset_id: u64,
        clusters: &[Depth0Cluster],
    ) -> Result<(), PersistError> {
        let mut conn = open_configured(path)?;
        let tx = conn.transaction().map_err(map_sql)?;
        let aid_i64 = i64::try_from(asset_id)
            .map_err(|_| PersistError::CorruptSchema("asset_id overflow".into()))?;
        tx.execute(
            "DELETE FROM depth0_clusters WHERE asset_id = ?1",
            params![aid_i64],
        )
        .map_err(map_sql)?;
        {
            let mut stmt = tx
                .prepare(
                    "INSERT INTO depth0_clusters (cluster_id, asset_id, start_proj_id, end_proj_id) VALUES (?1, ?2, ?3, ?4)",
                )
                .map_err(map_sql)?;
            for c in clusters {
                stmt.execute(params![
                    i64::try_from(c.cluster_id)
                        .map_err(|_| PersistError::CorruptSchema("cluster_id overflow".into()))?,
                    aid_i64,
                    i64::from(c.start_proj_id),
                    i64::from(c.end_proj_id),
                ])
                .map_err(map_sql)?;
            }
        }
        tx.commit().map_err(map_sql)?;
        Ok(())
    }

    /// Loads `Depth0Cluster` rows for the given `cluster_ids`.
    pub fn load_depth0_clusters_for_ids(
        path: &Path,
        cluster_ids: &[u64],
    ) -> Result<Vec<Depth0Cluster>, PersistError> {
        if cluster_ids.is_empty() {
            return Ok(Vec::new());
        }
        let Some(conn) = open_readonly_conn(path)? else {
            return Ok(Vec::new());
        };
        let has_tbl: bool = conn
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='depth0_clusters')",
                [],
                |row| row.get(0),
            )
            .map_err(map_sql)?;
        if !has_tbl {
            return Ok(Vec::new());
        }
        let id_list = cluster_ids
            .iter()
            .map(u64::to_string)
            .collect::<Vec<_>>()
            .join(",");
        let sql = format!(
            "SELECT cluster_id, asset_id, start_proj_id, end_proj_id FROM depth0_clusters WHERE cluster_id IN ({id_list})"
        );
        let mut stmt = conn.prepare(&sql).map_err(map_sql)?;
        let rows = stmt
            .query_map([], |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, i64>(2)?,
                    row.get::<_, i64>(3)?,
                ))
            })
            .map_err(map_sql)?;
        let mut out = Vec::new();
        for row in rows {
            let (cid, aid, sp, ep) = row.map_err(map_sql)?;
            out.push(Depth0Cluster {
                cluster_id: u64::try_from(cid).unwrap_or(0),
                asset_id: u64::try_from(aid).unwrap_or(0),
                start_proj_id: u32::try_from(sp).unwrap_or(0),
                end_proj_id: u32::try_from(ep).unwrap_or(0),
            });
        }
        Ok(out)
    }

    /// Loads `Depth0Cluster` rows for a single `asset_id`.
    pub fn load_depth0_clusters_for_asset(
        path: &Path,
        asset_id: u64,
    ) -> Result<Vec<Depth0Cluster>, PersistError> {
        let Some(conn) = open_readonly_conn(path)? else {
            return Ok(Vec::new());
        };
        let has_tbl: bool = conn
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='depth0_clusters')",
                [],
                |row| row.get(0),
            )
            .map_err(map_sql)?;
        if !has_tbl {
            return Ok(Vec::new());
        }
        let aid_i64 = i64::try_from(asset_id).unwrap_or(0);
        let mut stmt = conn
            .prepare(
                "SELECT cluster_id, asset_id, start_proj_id, end_proj_id FROM depth0_clusters WHERE asset_id = ?1 ORDER BY cluster_id",
            )
            .map_err(map_sql)?;
        let rows = stmt
            .query_map(params![aid_i64], |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, i64>(2)?,
                    row.get::<_, i64>(3)?,
                ))
            })
            .map_err(map_sql)?;
        let mut out = Vec::new();
        for row in rows {
            let (cid, aid, sp, ep) = row.map_err(map_sql)?;
            out.push(Depth0Cluster {
                cluster_id: u64::try_from(cid).unwrap_or(0),
                asset_id: u64::try_from(aid).unwrap_or(0),
                start_proj_id: u32::try_from(sp).unwrap_or(0),
                end_proj_id: u32::try_from(ep).unwrap_or(0),
            });
        }
        Ok(out)
    }

    /// Loads the persisted `corpus_mean` vector if present.
    pub fn load_corpus_mean(path: &Path) -> Result<Option<Vec<f32>>, PersistError> {
        let Some(conn) = open_readonly_conn(path)? else {
            return Ok(None);
        };
        let has_tbl: bool = conn
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='corpus_mean')",
                [],
                |row| row.get(0),
            )
            .map_err(map_sql)?;
        if !has_tbl {
            return Ok(None);
        }
        let row: Option<(i64, Vec<u8>)> = conn
            .query_row("SELECT dim, mean_blob FROM corpus_mean WHERE id = 1", [], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .ok();
        let Some((dim, blob)) = row else {
            return Ok(None);
        };
        let expected_bytes = usize::try_from(dim).unwrap_or(0) * 4;
        if blob.len() != expected_bytes || !blob.len().is_multiple_of(4) {
            return Ok(None);
        }
        let vec = blob
            .as_chunks::<4>()
            .0
            .iter()
            .map(|c| f32::from_le_bytes(*c))
            .collect();
        Ok(Some(vec))
    }

    /// Loads the maximum `cluster_id` in `depth0_clusters` (0 if empty).
    pub fn load_max_cluster_id(path: &Path) -> Result<u64, PersistError> {
        let Some(conn) = open_readonly_conn(path)? else {
            return Ok(0);
        };
        let has_tbl: bool = conn
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='depth0_clusters')",
                [],
                |row| row.get(0),
            )
            .map_err(map_sql)?;
        if !has_tbl {
            return Ok(0);
        }
        let max_id: Option<i64> = conn
            .query_row("SELECT MAX(cluster_id) FROM depth0_clusters", [], |r| r.get(0))
            .unwrap_or(None);
        Ok(max_id.and_then(|v| u64::try_from(v).ok()).unwrap_or(0))
    }

    /// Lightweight projection metadata for two-stage `Depth 1` re-ranking without full snapshot restore.
    #[derive(Debug, Clone)]
    pub struct RerankCandidate {
        pub proj_id: u32,
        pub asset_id: u64,
        pub label: String,
        pub callees: Option<String>,
        pub uri: String,
    }

    /// Loads only `(proj_id, asset_id, label, callees, uri)` for `proj_ids` (two-stage re-rank).
    pub fn load_rerank_candidates_sqlite(
        path: &Path,
        proj_ids: &[u32],
    ) -> Result<Vec<RerankCandidate>, PersistError> {
        if proj_ids.is_empty() {
            return Ok(Vec::new());
        }
        let Some(conn) = open_readonly_conn(path)? else {
            return Ok(Vec::new());
        };
        let has_callees = has_column(&conn, "projections", "callees")?;
        let callees_col = if has_callees { "p.callees" } else { "NULL" };
        let id_list = proj_ids
            .iter()
            .map(u32::to_string)
            .collect::<Vec<_>>()
            .join(",");
        let sql = format!(
            "SELECT p.proj_id, p.asset_id, p.label, {callees_col}, a.uri
             FROM projections p
             JOIN assets a ON a.asset_id = p.asset_id
             WHERE p.proj_id IN ({id_list})"
        );
        let mut stmt = conn.prepare(&sql).map_err(map_sql)?;
        let rows = stmt
            .query_map([], |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, Option<String>>(3)?,
                    row.get::<_, String>(4)?,
                ))
            })
            .map_err(map_sql)?;
        let mut out = Vec::with_capacity(proj_ids.len());
        for row in rows {
            let (pid, aid, label, callees, uri) = row.map_err(map_sql)?;
            if let (Ok(proj_id), Ok(asset_id)) = (u32::try_from(pid), u64::try_from(aid)) {
                out.push(RerankCandidate {
                    proj_id,
                    asset_id,
                    label,
                    callees,
                    uri,
                });
            }
        }
        Ok(out)
    }

    /// Resolves `cluster_ids` to `Depth 1` `proj_id`s scoped strictly by `asset_id` with per-cluster `LIMIT`.
    pub fn load_depth1_proj_ids_for_clusters(
        path: &Path,
        clusters: &[Depth0Cluster],
        per_cluster_limit: usize,
    ) -> Result<Vec<u32>, PersistError> {
        if clusters.is_empty() || per_cluster_limit == 0 {
            return Ok(Vec::new());
        }
        let Some(conn) = open_readonly_conn(path)? else {
            return Ok(Vec::new());
        };
        let mut stmt = conn
            .prepare(
                "SELECT proj_id FROM projections WHERE asset_id = ?1 AND proj_id BETWEEN ?2 AND ?3 ORDER BY proj_id ASC LIMIT ?4",
            )
            .map_err(map_sql)?;
        let lim = i64::try_from(per_cluster_limit).unwrap_or(32);
        let mut out = Vec::new();
        let mut seen = std::collections::HashSet::new();
        for c in clusters {
            let aid = i64::try_from(c.asset_id).unwrap_or(0);
            let sp = i64::from(c.start_proj_id);
            let ep = i64::from(c.end_proj_id);
            let rows = stmt
                .query_map(params![aid, sp, ep, lim], |row| row.get::<_, i64>(0))
                .map_err(map_sql)?;
            for row in rows {
                if let Ok(pid) = u32::try_from(row.map_err(map_sql)?) {
                    if seen.insert(pid) {
                        out.push(pid);
                    }
                }
            }
        }
        Ok(out)
    }

    /// Loads `Depth 0` centroid, `ClusterMap`, and `corpus_mean` helper functions.
    pub fn load_sqlite_readonly(path: &Path) -> Result<IndexSnapshot, PersistError> {
        let Some(conn) = open_readonly_conn(path)? else {
            return Ok(IndexSnapshot::default());
        };
        read_snapshot_from_conn(&conn)
    }

    /// Loads a single asset (matched by normalized relative/suffix URI) and optionally its
    /// `projections` + `folded_layers` directly from SQLite for zero-restore `holix_hydrate`.
    pub fn load_asset_for_hydrate_sqlite(
        path: &Path,
        rel_path: &str,
        include_projections: bool,
    ) -> Result<Option<IndexSnapshot>, PersistError> {
        let Some(conn) = open_readonly_conn(path)? else {
            return Ok(None);
        };
        let norm = rel_path
            .replace('\\', "/")
            .trim_start_matches("./")
            .trim_start_matches('/')
            .to_string();
        if norm.is_empty() {
            return Ok(None);
        }
        let has_mtime = has_column(&conn, "assets", "mtime_ms")?;
        let has_locator = has_column(&conn, "assets", "locator")?;
        let has_immutable = has_column(&conn, "assets", "immutable")?;
        let has_tags = has_column(&conn, "assets", "tags_json")?;
        let mtime_expr = if has_mtime { "mtime_ms" } else { "0" };
        let loc_expr = if has_locator { "locator" } else { "NULL" };
        let imm_expr = if has_immutable { "immutable" } else { "0" };
        let tags_expr = if has_tags { "tags_json" } else { "'{}'" };

        let suffix_pat = format!("%/{norm}");
        let sql = format!(
            "SELECT asset_id, uri, content_hash, payload_len, modality, {mtime_expr}, {loc_expr}, {imm_expr}, {tags_expr}
             FROM assets
             WHERE REPLACE(uri, '\\', '/') = ?1 OR REPLACE(uri, '\\', '/') LIKE ?2
             ORDER BY CASE WHEN REPLACE(uri, '\\', '/') = ?1 THEN 0 ELSE 1 END, asset_id
             LIMIT 1"
        );
        let row_opt = {
            let mut stmt = conn.prepare(&sql).map_err(map_sql)?;
            let mut rows = stmt
                .query_map(params![norm, suffix_pat], |row| {
                    Ok((
                        row.get::<_, i64>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, i64>(3)?,
                        row.get::<_, String>(4)?,
                        row.get::<_, i64>(5)?,
                        row.get::<_, Option<String>>(6)?,
                        row.get::<_, i64>(7)?,
                        row.get::<_, String>(8)?,
                    ))
                })
                .map_err(map_sql)?;
            match rows.next() {
                Some(r) => Some(r.map_err(map_sql)?),
                None => None,
            }
        };
        let Some((aid, uri, hash_s, len_i, mod_s, mtime_i, locator, imm_i, tags_json)) = row_opt
        else {
            return Ok(None);
        };
        let asset_id = u64::try_from(aid)
            .map_err(|_| PersistError::CorruptSchema("bad asset_id".into()))?;
        let payload_len = u64::try_from(len_i)
            .map_err(|_| PersistError::CorruptSchema("bad payload_len".into()))?;
        let hash = u64::from_str_radix(&hash_s, 16)
            .map_err(|_| PersistError::CorruptSchema("bad content_hash".into()))?;
        let mtime_ms = u64::try_from(mtime_i).unwrap_or(0);
        let immutable = imm_i != 0;
        let tags = decode_tags_json(&tags_json)?;

        let mut snap = IndexSnapshot::default();
        snap.assets.insert(
            asset_id,
            (
                AssetRecord {
                    asset_id,
                    uri,
                    payload_len,
                    modality: str_to_modality(&mod_s)?,
                    mtime_ms,
                    locator,
                    immutable,
                    tags,
                },
                hash,
            ),
        );

        if include_projections {
            let mut loaded_pids = Vec::new();
            let mut stmt = conn
                .prepare(
                    "SELECT proj_id, modality, extractor_id, coord, kinds, label
                     FROM projections WHERE asset_id = ?1 ORDER BY proj_id",
                )
                .map_err(map_sql)?;
            let rows = stmt
                .query_map(params![aid], |row| {
                    Ok((
                        row.get::<_, i64>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, i64>(2)?,
                        row.get::<_, String>(3)?,
                        row.get::<_, String>(4)?,
                        row.get::<_, String>(5)?,
                    ))
                })
                .map_err(map_sql)?;
            for row in rows {
                let (pid, mod_s, ext, coord_s, kinds_s, label) = row.map_err(map_sql)?;
                let id = u32::try_from(pid)
                    .map_err(|_| PersistError::CorruptSchema("bad proj_id".into()))?;
                let extractor_id = u32::try_from(ext)
                    .map_err(|_| PersistError::CorruptSchema("bad extractor_id".into()))?;
                loaded_pids.push(id);
                snap.projections.insert(
                    id,
                    FoldedProjection {
                        id,
                        asset_id,
                        modality: str_to_modality(&mod_s)?,
                        extractor_id,
                        coord: decode_coord(&coord_s)?,
                        layer_tokens: Vec::new(),
                        kinds: decode_kinds(&kinds_s)?,
                        label,
                    },
                );
            }
            if !loaded_pids.is_empty() {
                let pid_list = loaded_pids
                    .iter()
                    .map(u32::to_string)
                    .collect::<Vec<_>>()
                    .join(",");
                let layer_sql = format!(
                    "SELECT proj_id, token_count FROM folded_layers WHERE proj_id IN ({pid_list}) ORDER BY proj_id, layer_idx"
                );
                let mut stmt = conn.prepare(&layer_sql).map_err(map_sql)?;
                let rows = stmt
                    .query_map([], |row| Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?)))
                    .map_err(map_sql)?;
                for row in rows {
                    let (pid, tok) = row.map_err(map_sql)?;
                    let id = u32::try_from(pid)
                        .map_err(|_| PersistError::CorruptSchema("bad proj_id".into()))?;
                    let tok_u32 = u32::try_from(tok)
                        .map_err(|_| PersistError::CorruptSchema("bad token_count".into()))?;
                    if let Some(proj) = snap.projections.get_mut(&id) {
                        proj.layer_tokens.push(tok_u32);
                    }
                }
            }
        }
        Ok(Some(snap))
    }

    /// Loads only `concept_nodes`, `upward_edges`, and `blackboard_entries` directly from SQLite.
    pub fn load_concepts_snapshot_sqlite(path: &Path) -> Result<IndexSnapshot, PersistError> {
        let Some(conn) = open_readonly_conn(path)? else {
            return Ok(IndexSnapshot::default());
        };
        let mut snap = IndexSnapshot::default();
        read_concepts_and_blackboard(&conn, &mut snap)?;
        Ok(snap)
    }

    /// Loads only the targeted `proj_ids` (or up to `limit` rows) + their `folded_layers` and `assets`.
    pub fn load_partial_snapshot_for_discover(
        path: &Path,
        proj_ids: &[u32],
        asset_id: Option<u64>,
        limit: usize,
    ) -> Result<IndexSnapshot, PersistError> {
        let Some(conn) = open_readonly_conn(path)? else {
            return Ok(IndexSnapshot::default());
        };
        let mut snap = IndexSnapshot::default();
        let cap = i64::try_from(limit.max(1)).unwrap_or(64);
        let where_clause = if !proj_ids.is_empty() {
            let list = proj_ids
                .iter()
                .map(u32::to_string)
                .collect::<Vec<_>>()
                .join(",");
            format!("WHERE proj_id IN ({list})")
        } else if let Some(aid) = asset_id {
            format!("WHERE asset_id = {aid} ORDER BY proj_id LIMIT {cap}")
        } else {
            format!("ORDER BY proj_id LIMIT {cap}")
        };
        let has_callees = has_column(&conn, "projections", "callees")?;
        let callees_col = if has_callees { "callees" } else { "NULL" };
        let proj_sql = format!(
            "SELECT proj_id, asset_id, modality, extractor_id, coord, kinds, label, {callees_col} FROM projections {where_clause}"
        );
        let mut asset_ids = std::collections::BTreeSet::new();
        let mut loaded_pids = Vec::new();
        {
            let mut stmt = conn.prepare(&proj_sql).map_err(map_sql)?;
            let rows = stmt
                .query_map([], |row| {
                    Ok((
                        row.get::<_, i64>(0)?,
                        row.get::<_, i64>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, i64>(3)?,
                        row.get::<_, String>(4)?,
                        row.get::<_, String>(5)?,
                        row.get::<_, String>(6)?,
                        row.get::<_, Option<String>>(7)?,
                    ))
                })
                .map_err(map_sql)?;
            for row in rows {
                let (pid, aid, mod_s, ext, coord_s, kinds_s, label, callees) =
                    row.map_err(map_sql)?;
                let id = u32::try_from(pid)
                    .map_err(|_| PersistError::CorruptSchema("bad proj_id".into()))?;
                let asset_id = u64::try_from(aid)
                    .map_err(|_| PersistError::CorruptSchema("bad asset_id".into()))?;
                let extractor_id = u32::try_from(ext)
                    .map_err(|_| PersistError::CorruptSchema("bad extractor_id".into()))?;
                asset_ids.insert(asset_id);
                loaded_pids.push(id);
                snap.projections.insert(
                    id,
                    FoldedProjection {
                        id,
                        asset_id,
                        modality: str_to_modality(&mod_s)?,
                        extractor_id,
                        coord: decode_coord(&coord_s)?,
                        layer_tokens: Vec::new(),
                        kinds: decode_kinds(&kinds_s)?,
                        label,
                    },
                );
                if let Some(c) = callees {
                    snap.projection_callees.insert(id, c);
                }
            }
        }
        if !loaded_pids.is_empty() {
            let pid_list = loaded_pids
                .iter()
                .map(u32::to_string)
                .collect::<Vec<_>>()
                .join(",");
            let layer_sql = format!(
                "SELECT proj_id, token_count FROM folded_layers WHERE proj_id IN ({pid_list}) ORDER BY proj_id, layer_idx"
            );
            let mut stmt = conn.prepare(&layer_sql).map_err(map_sql)?;
            let rows = stmt
                .query_map([], |row| Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?)))
                .map_err(map_sql)?;
            for row in rows {
                let (pid, tok) = row.map_err(map_sql)?;
                let id = u32::try_from(pid)
                    .map_err(|_| PersistError::CorruptSchema("bad proj_id".into()))?;
                let tok_u32 = u32::try_from(tok)
                    .map_err(|_| PersistError::CorruptSchema("bad token_count".into()))?;
                if let Some(proj) = snap.projections.get_mut(&id) {
                    proj.layer_tokens.push(tok_u32);
                }
            }
        }
        if !asset_ids.is_empty() {
            let aid_list = asset_ids
                .iter()
                .map(u64::to_string)
                .collect::<Vec<_>>()
                .join(",");
            let has_mtime = has_column(&conn, "assets", "mtime_ms")?;
            let has_locator = has_column(&conn, "assets", "locator")?;
            let has_immutable = has_column(&conn, "assets", "immutable")?;
            let has_tags = has_column(&conn, "assets", "tags_json")?;
            let mtime_expr = if has_mtime { "mtime_ms" } else { "0" };
            let loc_expr = if has_locator { "locator" } else { "NULL" };
            let imm_expr = if has_immutable { "immutable" } else { "0" };
            let tags_expr = if has_tags { "tags_json" } else { "'{}'" };
            let asset_sql = format!(
                "SELECT asset_id, uri, content_hash, payload_len, modality, {mtime_expr}, {loc_expr}, {imm_expr}, {tags_expr} FROM assets WHERE asset_id IN ({aid_list})"
            );
            let mut stmt = conn.prepare(&asset_sql).map_err(map_sql)?;
            let rows = stmt
                .query_map([], |row| {
                    Ok((
                        row.get::<_, i64>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, i64>(3)?,
                        row.get::<_, String>(4)?,
                        row.get::<_, i64>(5)?,
                        row.get::<_, Option<String>>(6)?,
                        row.get::<_, i64>(7)?,
                        row.get::<_, String>(8)?,
                    ))
                })
                .map_err(map_sql)?;
            for row in rows {
                let (aid, uri, hash_s, len_i, mod_s, mtime_i, locator, imm_i, tags_json) =
                    row.map_err(map_sql)?;
                let asset_id = u64::try_from(aid)
                    .map_err(|_| PersistError::CorruptSchema("bad asset_id".into()))?;
                let payload_len = u64::try_from(len_i)
                    .map_err(|_| PersistError::CorruptSchema("bad payload_len".into()))?;
                let hash = u64::from_str_radix(&hash_s, 16)
                    .map_err(|_| PersistError::CorruptSchema("bad content_hash".into()))?;
                let mtime_ms = u64::try_from(mtime_i).unwrap_or(0);
                let immutable = imm_i != 0;
                let tags = decode_tags_json(&tags_json)?;
                snap.assets.insert(
                    asset_id,
                    (
                        AssetRecord {
                            asset_id,
                            uri,
                            payload_len,
                            modality: str_to_modality(&mod_s)?,
                            mtime_ms,
                            locator,
                            immutable,
                            tags,
                        },
                        hash,
                    ),
                );
            }
        }
        read_concepts_and_blackboard(&conn, &mut snap)?;
        Ok(snap)
    }

    fn read_concepts_and_blackboard(
        conn: &Connection,
        snap: &mut IndexSnapshot,
    ) -> Result<(), PersistError> {
        {
            let mut stmt = conn
                .prepare("SELECT node_id, rank, label, gist FROM concept_nodes ORDER BY node_id")
                .map_err(map_sql)?;
            let rows = stmt
                .query_map([], |row| {
                    Ok((
                        row.get::<_, i64>(0)?,
                        row.get::<_, i64>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, String>(3)?,
                    ))
                })
                .map_err(map_sql)?;
            for row in rows {
                let (nid, rank_i, label, gist) = row.map_err(map_sql)?;
                let node_id = u32::try_from(nid)
                    .map_err(|_| PersistError::CorruptSchema("bad node_id".into()))?;
                let rank = u32::try_from(rank_i)
                    .map_err(|_| PersistError::CorruptSchema("bad rank".into()))?;
                snap.concept_nodes
                    .insert(node_id, (ConceptNode { node_id, rank, label }, gist));
            }
        }
        {
            let mut stmt = conn
                .prepare("SELECT src_kind, src_id, src_rank, src_opaque, target_node_id, role FROM upward_edges ORDER BY edge_id")
                .map_err(map_sql)?;
            let rows = stmt
                .query_map([], |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, i64>(1)?,
                        row.get::<_, i64>(2)?,
                        row.get::<_, i64>(3)?,
                        row.get::<_, i64>(4)?,
                        row.get::<_, String>(5)?,
                    ))
                })
                .map_err(map_sql)?;
            for row in rows {
                let (sk, sid, srank, sopaque, target_i, role_s) = row.map_err(map_sql)?;
                let id = u32::try_from(sid)
                    .map_err(|_| PersistError::CorruptSchema("bad src_id".into()))?;
                let src = match sk.as_str() {
                    "proj" => NodeRefCore::Projection {
                        proj_id: id,
                        is_only_opaque: sopaque != 0,
                    },
                    "concept" => NodeRefCore::Concept {
                        node_id: id,
                        rank: u32::try_from(srank)
                            .map_err(|_| PersistError::CorruptSchema("bad src_rank".into()))?,
                    },
                    other => {
                        return Err(PersistError::CorruptSchema(format!(
                            "unknown edge src_kind: {other}"
                        )));
                    }
                };
                let dst = u32::try_from(target_i)
                    .map_err(|_| PersistError::CorruptSchema("bad target_node_id".into()))?;
                snap.edges.push((src, dst, str_to_role(&role_s)?));
            }
        }
        {
            let mut stmt = conn
                .prepare("SELECT author, concept_node_id, asset_id, summary, evidence_csv FROM blackboard_entries ORDER BY entry_id")
                .map_err(map_sql)?;
            let rows = stmt
                .query_map([], |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, Option<i64>>(1)?,
                        row.get::<_, Option<i64>>(2)?,
                        row.get::<_, String>(3)?,
                        row.get::<_, String>(4)?,
                    ))
                })
                .map_err(map_sql)?;
            for row in rows {
                let (author, cid_o, aid_o, summary, ev_csv) = row.map_err(map_sql)?;
                let concept_node_id = cid_o.and_then(|v| u32::try_from(v).ok());
                let asset_id = aid_o.and_then(|v| u64::try_from(v).ok());
                let evidence_proj_ids = if ev_csv.is_empty() {
                    Vec::new()
                } else {
                    ev_csv
                        .split(',')
                        .filter(|s| !s.is_empty())
                        .filter_map(|s| s.parse::<u32>().ok())
                        .collect()
                };
                snap.blackboard.push(BlackboardEntry {
                    author,
                    concept_node_id,
                    asset_id,
                    summary,
                    evidence_proj_ids,
                });
            }
        }
        Ok(())
    }

    fn has_column(conn: &Connection, table: &str, col: &str) -> Result<bool, PersistError> {
        let mut stmt = conn
            .prepare(&format!("PRAGMA table_info({table})"))
            .map_err(map_sql)?;
        let mut rows = stmt.query([]).map_err(map_sql)?;
        while let Some(row) = rows.next().map_err(map_sql)? {
            let name: String = row.get(1).map_err(map_sql)?;
            if name == col {
                return Ok(true);
            }
        }
        Ok(false)
    }

    fn read_snapshot_from_conn(conn: &Connection) -> Result<IndexSnapshot, PersistError> {
        let mut snap = IndexSnapshot::default();
        let has_mtime = has_column(conn, "assets", "mtime_ms")?;
        let has_locator = has_column(conn, "assets", "locator")?;
        let has_immutable = has_column(conn, "assets", "immutable")?;
        let has_tags = has_column(conn, "assets", "tags_json")?;
        let has_roots: bool = conn
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='roots')",
                [],
                |row| row.get(0),
            )
            .map_err(map_sql)?;
        if has_roots {
            let mut stmt = conn
                .prepare("SELECT path FROM roots ORDER BY path")
                .map_err(map_sql)?;
            let rows = stmt
                .query_map([], |row| row.get::<_, String>(0))
                .map_err(map_sql)?;
            for row in rows {
                snap.roots.insert(row.map_err(map_sql)?);
            }
        }

        {
            let mtime_expr = if has_mtime { "mtime_ms" } else { "0" };
            let locator_expr = if has_locator { "locator" } else { "NULL" };
            let immutable_expr = if has_immutable { "immutable" } else { "0" };
            let tags_expr = if has_tags { "tags_json" } else { "'{}'" };
            let sql = format!(
                "SELECT asset_id, uri, content_hash, payload_len, modality, {mtime_expr}, {locator_expr}, {immutable_expr}, {tags_expr} FROM assets ORDER BY asset_id"
            );
            let mut stmt = conn.prepare(&sql).map_err(map_sql)?;
            let rows = stmt
                .query_map([], |row| {
                    let asset_id: i64 = row.get(0)?;
                    let uri: String = row.get(1)?;
                    let hash_hex: String = row.get(2)?;
                    let payload_len: i64 = row.get(3)?;
                    let modality: String = row.get(4)?;
                    let mtime_ms: i64 = row.get(5)?;
                    let locator: Option<String> = row.get(6)?;
                    let immutable: i64 = row.get(7)?;
                    let tags_json: String = row.get(8)?;
                    Ok((
                        asset_id,
                        uri,
                        hash_hex,
                        payload_len,
                        modality,
                        mtime_ms,
                        locator,
                        immutable != 0,
                        tags_json,
                    ))
                })
                .map_err(map_sql)?;
            for row in rows {
                let (id, uri, hash_hex, len, mod_s, mtime_i, locator, immutable, tags_json) =
                    row.map_err(map_sql)?;
                let asset_id = u64::try_from(id)
                    .map_err(|_| PersistError::CorruptSchema("negative asset_id".into()))?;
                let payload_len = u64::try_from(len)
                    .map_err(|_| PersistError::CorruptSchema("negative payload_len".into()))?;
                let mtime_ms = u64::try_from(mtime_i).unwrap_or(0);
                let hash = u64::from_str_radix(&hash_hex, 16)
                    .map_err(|_| PersistError::CorruptSchema("bad content_hash".into()))?;
                let tags = decode_tags_json(&tags_json)?;
                snap.assets.insert(
                    asset_id,
                    (
                        AssetRecord {
                            asset_id,
                            modality: str_to_modality(&mod_s)?,
                            payload_len,
                            uri,
                            mtime_ms,
                            locator,
                            immutable,
                            tags,
                        },
                        hash,
                    ),
                );
            }
        }

        {
            let mut stmt = conn
                .prepare("SELECT proj_id, asset_id, modality, extractor_id, coord, kinds, label, callees FROM projections ORDER BY proj_id")
                .map_err(map_sql)?;
            let rows = stmt
                .query_map([], |row| {
                    Ok((
                        row.get::<_, i64>(0)?,
                        row.get::<_, i64>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, i64>(3)?,
                        row.get::<_, String>(4)?,
                        row.get::<_, String>(5)?,
                        row.get::<_, String>(6)?,
                        row.get::<_, Option<String>>(7)?,
                    ))
                })
                .map_err(map_sql)?;
            for row in rows {
                let (pid, aid, mod_s, ext, coord_s, kinds_s, label, callees) = row.map_err(map_sql)?;
                let id = u32::try_from(pid)
                    .map_err(|_| PersistError::CorruptSchema("bad proj_id".into()))?;
                let asset_id = u64::try_from(aid)
                    .map_err(|_| PersistError::CorruptSchema("bad asset_id".into()))?;
                let extractor_id = u32::try_from(ext)
                    .map_err(|_| PersistError::CorruptSchema("bad extractor_id".into()))?;
                snap.projections.insert(
                    id,
                    FoldedProjection {
                        id,
                        asset_id,
                        modality: str_to_modality(&mod_s)?,
                        extractor_id,
                        coord: decode_coord(&coord_s)?,
                        layer_tokens: Vec::new(),
                        kinds: decode_kinds(&kinds_s)?,
                        label,
                    },
                );
                if let Some(c) = callees {
                    snap.projection_callees.insert(id, c);
                }
            }
        }

        {
            let mut stmt = conn
                .prepare("SELECT proj_id, token_count FROM folded_layers ORDER BY proj_id, layer_idx")
                .map_err(map_sql)?;
            let rows = stmt
                .query_map([], |row| Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?)))
                .map_err(map_sql)?;
            for row in rows {
                let (pid, tok) = row.map_err(map_sql)?;
                let id = u32::try_from(pid)
                    .map_err(|_| PersistError::CorruptSchema("bad layer proj_id".into()))?;
                let token_count = u32::try_from(tok)
                    .map_err(|_| PersistError::CorruptSchema("bad token_count".into()))?;
                let proj = snap.projections.get_mut(&id).ok_or_else(|| {
                    PersistError::CorruptSchema(format!("dangling folded_layer proj_id {id}"))
                })?;
                proj.layer_tokens.push(token_count);
            }
        }

        {
            let mut stmt = conn
                .prepare("SELECT node_id, rank, label, gist FROM concept_nodes ORDER BY node_id")
                .map_err(map_sql)?;
            let rows = stmt
                .query_map([], |row| {
                    Ok((
                        row.get::<_, i64>(0)?,
                        row.get::<_, i64>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, String>(3)?,
                    ))
                })
                .map_err(map_sql)?;
            for row in rows {
                let (nid, rank, label, gist) = row.map_err(map_sql)?;
                let node_id = u32::try_from(nid)
                    .map_err(|_| PersistError::CorruptSchema("bad node_id".into()))?;
                let rank = u32::try_from(rank)
                    .map_err(|_| PersistError::CorruptSchema("bad rank".into()))?;
                snap.concept_nodes.insert(
                    node_id,
                    (
                        ConceptNode {
                            node_id,
                            rank,
                            label,
                        },
                        gist,
                    ),
                );
            }
        }

        {
            let mut stmt = conn
                .prepare("SELECT src_kind, src_id, src_rank, src_opaque, target_node_id, role FROM upward_edges ORDER BY edge_id")
                .map_err(map_sql)?;
            let rows = stmt
                .query_map([], |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, i64>(1)?,
                        row.get::<_, i64>(2)?,
                        row.get::<_, i64>(3)?,
                        row.get::<_, i64>(4)?,
                        row.get::<_, String>(5)?,
                    ))
                })
                .map_err(map_sql)?;
            for row in rows {
                let (kind, sid, srank, sopaque, tid, role_s) = row.map_err(map_sql)?;
                let sid_u32 = u32::try_from(sid)
                    .map_err(|_| PersistError::CorruptSchema("bad src_id".into()))?;
                let target = u32::try_from(tid)
                    .map_err(|_| PersistError::CorruptSchema("bad target_node_id".into()))?;
                let src = match kind.as_str() {
                    "proj" => NodeRefCore::Projection {
                        proj_id: sid_u32,
                        is_only_opaque: sopaque != 0,
                    },
                    "concept" => NodeRefCore::Concept {
                        node_id: sid_u32,
                        rank: u32::try_from(srank)
                            .map_err(|_| PersistError::CorruptSchema("bad src_rank".into()))?,
                    },
                    _ => {
                        return Err(PersistError::CorruptSchema(format!(
                            "bad edge src_kind: {kind}"
                        )))
                    }
                };
                snap.edges.push((src, target, str_to_role(&role_s)?));
            }
        }

        {
            let mut stmt = conn
                .prepare("SELECT author, concept_node_id, asset_id, summary, evidence_csv FROM blackboard_entries ORDER BY entry_id")
                .map_err(map_sql)?;
            let rows = stmt
                .query_map([], |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, Option<i64>>(1)?,
                        row.get::<_, Option<i64>>(2)?,
                        row.get::<_, String>(3)?,
                        row.get::<_, String>(4)?,
                    ))
                })
                .map_err(map_sql)?;
            for row in rows {
                let (author, cid, aid, summary, ev_csv) = row.map_err(map_sql)?;
                let evidence_proj_ids = if ev_csv.is_empty() {
                    Vec::new()
                } else {
                    ev_csv
                        .split(',')
                        .map(|s| {
                            s.parse::<u32>()
                                .map_err(|_| PersistError::CorruptSchema("bad evidence id".into()))
                        })
                        .collect::<Result<Vec<_>, _>>()?
                };
                snap.blackboard.push(BlackboardEntry {
                    author,
                    concept_node_id: cid
                        .map(u32::try_from)
                        .transpose()
                        .map_err(|_| PersistError::CorruptSchema("bad bb concept_id".into()))?,
                    asset_id: aid.map(|v| v as u64),
                    summary,
                    evidence_proj_ids,
                });
            }
        }

        Ok(snap)
    }

    /// Lightweight hit returned by direct SQLite FTS5 or filtered asset search.
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct FtsHit {
        pub proj_id: u32,
        pub asset_id: u64,
        pub uri: String,
        pub label: String,
        pub coord: String,
        pub tags: std::collections::BTreeMap<String, String>,
    }

    fn quote_fts5_query(raw: &str) -> String {
        raw.split_whitespace()
            .filter(|t| !t.is_empty())
            .map(|tok| {
                let escaped = tok.replace('"', "\"\"");
                format!("\"{escaped}\"*")
            })
            .collect::<Vec<_>>()
            .join(" ")
    }

    /// Queries `.holix/index.db` read-only via `projections_fts` (or falls back on empty query or
    /// pre-M11 DBs) without loading `IndexSnapshot` into RAM. Applies `limit` after `prefix` and `tags`.
    pub fn search_fts(
        db_path: &Path,
        query: &str,
        prefix: Option<&str>,
        tags: &std::collections::BTreeMap<String, String>,
        limit: usize,
    ) -> Result<Vec<FtsHit>, PersistError> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let flags = rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY
            | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX;
        let conn = Connection::open_with_flags(db_path, flags).map_err(map_sql)?;
        let _ = conn.busy_timeout(std::time::Duration::from_millis(5000));

        let has_fts: bool = conn
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='projections_fts')",
                [],
                |row| row.get(0),
            )
            .map_err(map_sql)?;
        let has_tags = has_column(&conn, "assets", "tags_json")?;
        let tags_expr = if has_tags { "a.tags_json" } else { "'{}'" };

        let fts_query = quote_fts5_query(query);
        let mut hits = Vec::new();

        let push_row = |proj_id_i: i64,
                        asset_id_i: i64,
                        uri: String,
                        label: String,
                        coord: String,
                        tags_json: String,
                        hits: &mut Vec<FtsHit>|
         -> Result<bool, PersistError> {
            if let Some(pfx) = prefix {
                if !uri.starts_with(pfx) {
                    return Ok(true);
                }
            }
            let row_tags = decode_tags_json(&tags_json)?;
            if !tags.iter().all(|(k, v)| row_tags.get(k) == Some(v)) {
                return Ok(true);
            }
            let proj_id = u32::try_from(proj_id_i)
                .map_err(|_| PersistError::CorruptSchema("bad proj_id".into()))?;
            let asset_id = u64::try_from(asset_id_i)
                .map_err(|_| PersistError::CorruptSchema("bad asset_id".into()))?;
            hits.push(FtsHit {
                proj_id,
                asset_id,
                uri,
                label,
                coord,
                tags: row_tags,
            });
            Ok(hits.len() < limit)
        };

        if !fts_query.is_empty() && has_fts {
            let sql = format!(
                "SELECT p.proj_id, p.asset_id, a.uri, p.label, p.coord, {tags_expr}
                 FROM projections_fts f
                 JOIN projections p ON p.proj_id = f.proj_id
                 JOIN assets a ON a.asset_id = p.asset_id
                 WHERE projections_fts MATCH ?1
                 ORDER BY bm25(projections_fts), p.proj_id"
            );
            let mut stmt = conn.prepare(&sql).map_err(map_sql)?;
            let mut rows = stmt.query(params![fts_query]).map_err(map_sql)?;
            while let Some(row) = rows.next().map_err(map_sql)? {
                let keep_going = push_row(
                    row.get(0).map_err(map_sql)?,
                    row.get(1).map_err(map_sql)?,
                    row.get(2).map_err(map_sql)?,
                    row.get(3).map_err(map_sql)?,
                    row.get(4).map_err(map_sql)?,
                    row.get(5).map_err(map_sql)?,
                    &mut hits,
                )?;
                if !keep_going {
                    break;
                }
            }
        } else {
            let needle = query.trim().to_ascii_lowercase();
            let sql = format!(
                "SELECT p.proj_id, p.asset_id, a.uri, p.label, p.coord, {tags_expr}
                 FROM projections p
                 JOIN assets a ON a.asset_id = p.asset_id
                 ORDER BY p.proj_id"
            );
            let mut stmt = conn.prepare(&sql).map_err(map_sql)?;
            let mut rows = stmt.query([]).map_err(map_sql)?;
            while let Some(row) = rows.next().map_err(map_sql)? {
                let uri: String = row.get(2).map_err(map_sql)?;
                let label: String = row.get(3).map_err(map_sql)?;
                if !needle.is_empty()
                    && !label.to_ascii_lowercase().contains(&needle)
                    && !uri.to_ascii_lowercase().contains(&needle)
                {
                    continue;
                }
                let keep_going = push_row(
                    row.get(0).map_err(map_sql)?,
                    row.get(1).map_err(map_sql)?,
                    uri,
                    label,
                    row.get(4).map_err(map_sql)?,
                    row.get(5).map_err(map_sql)?,
                    &mut hits,
                )?;
                if !keep_going {
                    break;
                }
            }
        }

        Ok(hits)
    }

    #[derive(Debug, Clone, PartialEq)]
    pub struct SemanticEdge {
        pub edge_id: i64,
        pub src_kind: u8,
        pub src_id: u64,
        pub dst_kind: u8,
        pub dst_id: u64,
        pub relation: String,
        pub weight: f64,
        pub evidence: String,
        pub created_at: u64,
    }

    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct SemanticBlackboardRecord {
        pub entry_id: i64,
        pub session_id: String,
        pub entry_type: String,
        pub status: String,
        pub author: String,
        pub body: String,
        pub linked_refs: String,
        pub version: u64,
        pub created_at: u64,
    }

    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct AnnotationRecord {
        pub annotation_id: i64,
        pub target_ref: String,
        pub asset_uri: String,
        pub anchor_hash: String,
        pub author: String,
        pub severity: String,
        pub body: String,
        pub tags: std::collections::BTreeMap<String, String>,
        pub created_at: u64,
    }

    fn now_epoch_ms() -> u64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
            .unwrap_or(0)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn upsert_semantic_edge(
        path: &Path,
        src_kind: u8,
        src_id: u64,
        dst_kind: u8,
        dst_id: u64,
        relation: &str,
        weight: f64,
        evidence: &str,
    ) -> Result<i64, PersistError> {
        let conn = open_configured(path)?;
        let existing: Option<i64> = conn
            .query_row(
                "SELECT edge_id FROM semantic_edges WHERE src_kind=?1 AND src_id=?2 AND dst_kind=?3 AND dst_id=?4 AND relation=?5 LIMIT 1",
                params![src_kind as i64, src_id as i64, dst_kind as i64, dst_id as i64, relation],
                |r| r.get(0),
            )
            .ok();
        if let Some(eid) = existing {
            conn.execute(
                "UPDATE semantic_edges SET weight=?1, evidence=?2 WHERE edge_id=?3",
                params![weight, evidence, eid],
            )
            .map_err(map_sql)?;
            return Ok(eid);
        }
        let ts = now_epoch_ms() as i64;
        conn.execute(
            "INSERT INTO semantic_edges (src_kind, src_id, dst_kind, dst_id, relation, weight, evidence, created_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![src_kind as i64, src_id as i64, dst_kind as i64, dst_id as i64, relation, weight, evidence, ts],
        )
        .map_err(map_sql)?;
        Ok(conn.last_insert_rowid())
    }

    pub fn list_semantic_edges_for(
        path: &Path,
        kind: u8,
        id: u64,
        limit: usize,
    ) -> Result<Vec<SemanticEdge>, PersistError> {
        let conn = Connection::open_with_flags(
            path,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .map_err(map_sql)?;
        let mut stmt = conn
            .prepare(
                "SELECT edge_id, src_kind, src_id, dst_kind, dst_id, relation, weight, evidence, created_at
                 FROM semantic_edges
                 WHERE (src_kind=?1 AND src_id=?2) OR (dst_kind=?1 AND dst_id=?2)
                 ORDER BY weight DESC, edge_id ASC
                 LIMIT ?3",
            )
            .map_err(map_sql)?;
        let rows = stmt
            .query_map(params![kind as i64, id as i64, limit as i64], |r| {
                Ok(SemanticEdge {
                    edge_id: r.get(0)?,
                    src_kind: r.get::<_, i64>(1)? as u8,
                    src_id: r.get::<_, i64>(2)? as u64,
                    dst_kind: r.get::<_, i64>(3)? as u8,
                    dst_id: r.get::<_, i64>(4)? as u64,
                    relation: r.get(5)?,
                    weight: r.get(6)?,
                    evidence: r.get(7)?,
                    created_at: r.get::<_, i64>(8)? as u64,
                })
            })
            .map_err(map_sql)?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r.map_err(map_sql)?);
        }
        Ok(out)
    }

    pub fn insert_blackboard_record(
        path: &Path,
        session_id: &str,
        entry_type: &str,
        author: &str,
        body: &str,
        linked_refs: &str,
    ) -> Result<i64, PersistError> {
        let mut conn = open_configured(path)?;
        let tx = conn.transaction().map_err(map_sql)?;
        let ts = now_epoch_ms() as i64;
        tx.execute(
            "INSERT INTO blackboard_entries (author, concept_node_id, asset_id, summary, evidence_csv, session_id, entry_type, status, linked_refs, version, created_at)
             VALUES (?1, NULL, NULL, ?2, '', ?3, ?4, 'active', ?5, 1, ?6)",
            params![author, body, session_id, entry_type, linked_refs, ts],
        )
        .map_err(map_sql)?;
        let entry_id = tx.last_insert_rowid();
        tx.execute(
            "INSERT INTO blackboard_fts (entry_id, session_id, entry_type, status, summary, linked_refs) VALUES (?1, ?2, ?3, 'active', ?4, ?5)",
            params![entry_id, session_id, entry_type, body, linked_refs],
        )
        .map_err(map_sql)?;
        tx.commit().map_err(map_sql)?;
        Ok(entry_id)
    }

    pub fn update_blackboard_status(
        path: &Path,
        entry_id: i64,
        new_status: &str,
    ) -> Result<bool, PersistError> {
        let mut conn = open_configured(path)?;
        let tx = conn.transaction().map_err(map_sql)?;
        let changed = tx
            .execute(
                "UPDATE blackboard_entries SET status=?1, version=version+1 WHERE entry_id=?2",
                params![new_status, entry_id],
            )
            .map_err(map_sql)?;
        if changed > 0 {
            let _ = tx.execute(
                "UPDATE blackboard_fts SET status=?1 WHERE entry_id=?2",
                params![new_status, entry_id],
            );
        }
        tx.commit().map_err(map_sql)?;
        Ok(changed > 0)
    }

    pub fn query_blackboard_records(
        path: &Path,
        query: &str,
        status_filter: Option<&str>,
        session_filter: Option<&str>,
        limit: usize,
    ) -> Result<Vec<SemanticBlackboardRecord>, PersistError> {
        let conn = Connection::open_with_flags(
            path,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .map_err(map_sql)?;
        let q_lower = query.trim().to_ascii_lowercase();
        let mut stmt = conn
            .prepare(
                "SELECT entry_id, session_id, entry_type, status, author, summary, linked_refs, version, created_at
                 FROM blackboard_entries
                 ORDER BY entry_id DESC",
            )
            .map_err(map_sql)?;
        let rows = stmt
            .query_map([], |r| {
                Ok(SemanticBlackboardRecord {
                    entry_id: r.get(0)?,
                    session_id: r.get(1)?,
                    entry_type: r.get(2)?,
                    status: r.get(3)?,
                    author: r.get(4)?,
                    body: r.get(5)?,
                    linked_refs: r.get(6)?,
                    version: r.get::<_, i64>(7)? as u64,
                    created_at: r.get::<_, i64>(8)? as u64,
                })
            })
            .map_err(map_sql)?;
        let mut out = Vec::new();
        for r in rows {
            let rec = r.map_err(map_sql)?;
            if let Some(st) = status_filter {
                if rec.status != st {
                    continue;
                }
            }
            if let Some(sess) = session_filter {
                if rec.session_id != sess {
                    continue;
                }
            }
            if !q_lower.is_empty()
                && !rec.body.to_ascii_lowercase().contains(&q_lower)
                && !rec.linked_refs.to_ascii_lowercase().contains(&q_lower)
            {
                continue;
            }
            out.push(rec);
            if out.len() >= limit {
                break;
            }
        }
        Ok(out)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn insert_annotation(
        path: &Path,
        target_ref: &str,
        asset_uri: &str,
        anchor_hash: &str,
        author: &str,
        severity: &str,
        body: &str,
        tags: &std::collections::BTreeMap<String, String>,
    ) -> Result<i64, PersistError> {
        let mut conn = open_configured(path)?;
        let tx = conn.transaction().map_err(map_sql)?;
        let ts = now_epoch_ms() as i64;
        let tags_json = encode_tags_json(tags);
        tx.execute(
            "INSERT INTO annotations (target_ref, asset_uri, anchor_hash, author, severity, body, tags_json, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![target_ref, asset_uri, anchor_hash, author, severity, body, tags_json, ts],
        )
        .map_err(map_sql)?;
        let aid = tx.last_insert_rowid();
        tx.execute(
            "INSERT INTO annotations_fts (annotation_id, target_ref, body) VALUES (?1, ?2, ?3)",
            params![aid, target_ref, body],
        )
        .map_err(map_sql)?;
        tx.commit().map_err(map_sql)?;
        Ok(aid)
    }

    pub fn annotations_for_asset_uri(
        path: &Path,
        asset_uri: &str,
        severity_filter: Option<&[&str]>,
    ) -> Result<Vec<AnnotationRecord>, PersistError> {
        let conn = Connection::open_with_flags(
            path,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .map_err(map_sql)?;
        let has_table: bool = conn
            .query_row(
                "SELECT COUNT(*) > 0 FROM sqlite_master WHERE type='table' AND name='annotations'",
                [],
                |r| r.get(0),
            )
            .unwrap_or(false);
        if !has_table {
            return Ok(Vec::new());
        }
        let mut stmt = conn
            .prepare(
                "SELECT annotation_id, target_ref, asset_uri, anchor_hash, author, severity, body, tags_json, created_at
                 FROM annotations
                 WHERE asset_uri=?1 OR target_ref LIKE ?2
                 ORDER BY annotation_id DESC",
            )
            .map_err(map_sql)?;
        let like_pat = format!("%/{asset_uri}%");
        let rows = stmt
            .query_map(params![asset_uri, like_pat], |r| {
                let tags_raw: String = r.get(7)?;
                Ok(AnnotationRecord {
                    annotation_id: r.get(0)?,
                    target_ref: r.get(1)?,
                    asset_uri: r.get(2)?,
                    anchor_hash: r.get(3)?,
                    author: r.get(4)?,
                    severity: r.get(5)?,
                    body: r.get(6)?,
                    tags: decode_tags_json(&tags_raw).unwrap_or_default(),
                    created_at: r.get::<_, i64>(8)? as u64,
                })
            })
            .map_err(map_sql)?;
        let mut out = Vec::new();
        for r in rows {
            let rec = r.map_err(map_sql)?;
            if let Some(allowed) = severity_filter {
                if !allowed.contains(&rec.severity.as_str()) {
                    continue;
                }
            }
            out.push(rec);
        }
        Ok(out)
    }
}

#[cfg(feature = "sqlite")]
pub use sqlite_db::{
    annotations_for_asset_uri, insert_annotation, insert_blackboard_record,
    list_semantic_edges_for, load_asset_for_hydrate_sqlite, load_concepts_snapshot_sqlite,
    load_corpus_mean, load_depth0_clusters_for_asset, load_depth0_clusters_for_ids,
    load_depth1_proj_ids_for_clusters, load_max_cluster_id, load_partial_snapshot_for_discover,
    load_rerank_candidates_sqlite, query_blackboard_records, replace_depth0_clusters_for_asset,
    save_depth0_metadata, search_fts, update_blackboard_status, upsert_semantic_edge,
    AnnotationRecord, FtsHit, RerankCandidate, SemanticBlackboardRecord, SemanticEdge,
};

/// Saves `IndexSnapshot` to `path` (using SQLite when `sqlite` feature is active).
/// Incrementally persists only `removed_asset_ids`, `dirty_asset_ids`, and `removed_proj_ids`
/// when SQLite is enabled, falling back to full snapshot write otherwise.
pub fn save_snapshot_delta(
    path: &Path,
    snap: &IndexSnapshot,
    removed_asset_ids: &[u64],
    dirty_asset_ids: &[u64],
    removed_proj_ids: &[u32],
) -> Result<(), PersistError> {
    #[cfg(feature = "sqlite")]
    {
        sqlite_db::save_sqlite_delta(
            path,
            snap,
            removed_asset_ids,
            dirty_asset_ids,
            removed_proj_ids,
        )
    }
    #[cfg(not(feature = "sqlite"))]
    {
        let _ = (removed_asset_ids, dirty_asset_ids, removed_proj_ids);
        save_snapshot(path, snap)
    }
}

pub fn save_snapshot(path: &Path, snap: &IndexSnapshot) -> Result<(), PersistError> {
    #[cfg(feature = "sqlite")]
    {
        sqlite_db::save_sqlite(path, snap)
    }
    #[cfg(not(feature = "sqlite"))]
    {
        let mut out = String::new();
        for root in &snap.roots {
            out.push_str(&format!("R|{}\n", root.replace('\n', " ")));
        }
        for (asset, hash) in snap.assets.values() {
            let loc = asset.locator.as_deref().unwrap_or("").replace(['|', '\n'], " ");
            let imm = u8::from(asset.immutable);
            let tags = encode_tags_json(&asset.tags).replace(['|', '\n'], " ");
            out.push_str(&format!(
                "A|{}|{}|{}|{}|{:016x}|{}|{}|{}|{}\n",
                asset.asset_id,
                modality_to_str(asset.modality),
                asset.payload_len,
                asset.uri.replace('\n', " "),
                hash,
                asset.mtime_ms,
                loc,
                imm,
                tags,
            ));
        }
        for proj in snap.projections.values() {
            let layers = proj
                .layer_tokens
                .iter()
                .map(u32::to_string)
                .collect::<Vec<_>>()
                .join(",");
            out.push_str(&format!(
                "P|{}|{}|{}|{}|{}|{}|{}|{}\n",
                proj.id,
                proj.asset_id,
                modality_to_str(proj.modality),
                proj.extractor_id,
                encode_coord(proj.coord),
                layers,
                encode_kinds(&proj.kinds),
                proj.label.replace('|', " ").replace(['\n', '\r'], " ")
            ));
        }
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent).map_err(|e| PersistError::Io(e.to_string()))?;
            }
        }
        std::fs::write(path, out).map_err(|e| PersistError::Io(e.to_string()))
    }
}

/// Loads `IndexSnapshot` from `path` (using SQLite when `sqlite` feature is active).
pub fn load_snapshot(path: &Path) -> Result<IndexSnapshot, PersistError> {
    #[cfg(feature = "sqlite")]
    {
        sqlite_db::load_sqlite(path)
    }
    #[cfg(not(feature = "sqlite"))]
    {
        load_text_snapshot(path)
    }
}

/// Loads `IndexSnapshot` from `path` in read-only mode without creating or mutating tables.
pub fn load_snapshot_readonly(path: &Path) -> Result<IndexSnapshot, PersistError> {
    #[cfg(feature = "sqlite")]
    {
        sqlite_db::load_sqlite_readonly(path)
    }
    #[cfg(not(feature = "sqlite"))]
    {
        load_text_snapshot(path)
    }
}

#[cfg(not(feature = "sqlite"))]
fn load_text_snapshot(path: &Path) -> Result<IndexSnapshot, PersistError> {
    let text = std::fs::read_to_string(path).map_err(|e| PersistError::Io(e.to_string()))?;
    let mut snap = IndexSnapshot::default();
        for line in text.lines() {
            let parts: Vec<&str> = line.split('|').collect();
            match parts.as_slice() {
                ["R", root] => {
                    snap.roots.insert((*root).to_string());
                }
                ["A", id_s, mod_s, len_s, uri, hash_s]
                | ["A", id_s, mod_s, len_s, uri, hash_s, _]
                | ["A", id_s, mod_s, len_s, uri, hash_s, _, _, _, _] => {
                    let asset_id: u64 = id_s
                        .parse()
                        .map_err(|_| PersistError::CorruptSchema(line.to_string()))?;
                    let payload_len: u64 = len_s
                        .parse()
                        .map_err(|_| PersistError::CorruptSchema(line.to_string()))?;
                    let hash = u64::from_str_radix(hash_s, 16)
                        .map_err(|_| PersistError::CorruptSchema(line.to_string()))?;
                    let mtime_ms: u64 = parts.get(6).and_then(|s| s.parse().ok()).unwrap_or(0);
                    let locator = parts
                        .get(7)
                        .filter(|s| !s.is_empty())
                        .map(|s| (*s).to_string());
                    let immutable = parts.get(8).is_some_and(|s| *s == "1");
                    let tags = parts
                        .get(9)
                        .map(|s| decode_tags_json(s))
                        .transpose()?
                        .unwrap_or_default();
                    snap.assets.insert(
                        asset_id,
                        (
                            AssetRecord {
                                asset_id,
                                modality: str_to_modality(mod_s)?,
                                payload_len,
                                uri: (*uri).to_string(),
                                mtime_ms,
                                locator,
                                immutable,
                                tags,
                            },
                            hash,
                        ),
                    );
                }
                ["P", pid_s, aid_s, mod_s, ext_s, coord_s, layers_s, kinds_s]
                | ["P", pid_s, aid_s, mod_s, ext_s, coord_s, layers_s, kinds_s, _] => {
                    let id: u32 = pid_s
                        .parse()
                        .map_err(|_| PersistError::CorruptSchema(line.to_string()))?;
                    let asset_id: u64 = aid_s
                        .parse()
                        .map_err(|_| PersistError::CorruptSchema(line.to_string()))?;
                    let extractor_id: u32 = ext_s
                        .parse()
                        .map_err(|_| PersistError::CorruptSchema(line.to_string()))?;
                    let layer_tokens = if layers_s.is_empty() {
                        Vec::new()
                    } else {
                        layers_s
                            .split(',')
                            .map(|v| {
                                v.parse::<u32>()
                                    .map_err(|_| PersistError::CorruptSchema(line.to_string()))
                            })
                            .collect::<Result<Vec<_>, _>>()?
                    };
                    snap.projections.insert(
                        id,
                        FoldedProjection {
                            id,
                            asset_id,
                            modality: str_to_modality(mod_s)?,
                            extractor_id,
                            coord: decode_coord(coord_s)?,
                            layer_tokens,
                            kinds: decode_kinds(kinds_s)?,
                            label: parts.get(8).copied().unwrap_or("").to_string(),
                        },
                    );
                }
                _ => return Err(PersistError::CorruptSchema(line.to_string())),
            }
        }
        Ok(snap)
}

#[cfg(test)]
mod tests {
    use super::{content_hash_64, load_snapshot, save_snapshot, IndexSnapshot};
    use crate::store::{AssetRecord, FoldedProjection};
    use holix_core_verified::coords::{Coordinate, Modality};
    use holix_core_verified::tokens::TokenKind;

    #[test]
    fn round_trips_snapshot_and_skips_unchanged_hash() {
        let mut snap = IndexSnapshot::default();
        let bytes = b"fn main() {}\n";
        let hash = content_hash_64(bytes);
        snap.assets.insert(
            1,
            (
                AssetRecord {
                    asset_id: 1,
                    modality: Modality::Text,
                    payload_len: bytes.len() as u64,
                    uri: "src/main.rs".to_string(),
                    mtime_ms: 1234,
                    locator: None,
                    immutable: false,
                    tags: std::collections::BTreeMap::new(),
                },
                hash,
            ),
        );
        snap.projections.insert(
            10,
            FoldedProjection {
                id: 10,
                asset_id: 1,
                modality: Modality::Text,
                extractor_id: 1,
                coord: Coordinate::TextRange {
                    start_char: 0,
                    end_char: bytes.len() as u64,
                },
                layer_tokens: vec![3],
                kinds: vec![TokenKind::Semantic],
                label: "fn main() {}".to_string(),
            },
        );
        assert!(snap.is_unchanged(1, hash));
        assert!(!snap.is_unchanged(1, hash ^ 1));

        let tmp = std::env::temp_dir().join("holix_m7_persist_test.db");
        let _ = std::fs::remove_file(&tmp);
        save_snapshot(&tmp, &snap).unwrap();
        let loaded = load_snapshot(&tmp).unwrap();
        let _ = std::fs::remove_file(&tmp);

        assert_eq!(loaded.assets, snap.assets);
        assert_eq!(loaded.projections, snap.projections);
        let (store, _, _, next_id) = loaded.restore().unwrap();
        assert_eq!(next_id, 11);
        assert!(store.projection(10).is_some());
    }

    #[test]
    fn migrates_and_round_trips_locator_immutable_and_tags() {
        let mut snap = IndexSnapshot::default();
        let mut tags = std::collections::BTreeMap::new();
        tags.insert("project".to_string(), "alpha".to_string());
        tags.insert("doc_type".to_string(), "spec".to_string());

        snap.assets.insert(
            5,
            (
                AssetRecord {
                    asset_id: 5,
                    modality: Modality::Text,
                    payload_len: 128,
                    uri: "invoices/2026/inv-42.md".to_string(),
                    mtime_ms: 0,
                    locator: Some("s3://bucket/sha256-deadbeef".to_string()),
                    immutable: true,
                    tags,
                },
                0xdead_beef,
            ),
        );

        let tmp = std::env::temp_dir().join("holix_m10_persist_tags_test.db");
        let _ = std::fs::remove_file(&tmp);
        save_snapshot(&tmp, &snap).unwrap();
        let loaded = super::load_snapshot_readonly(&tmp).unwrap();
        let _ = std::fs::remove_file(&tmp);

        assert_eq!(loaded.assets, snap.assets);
    }

    #[cfg(feature = "sqlite")]
    #[test]
    fn fts5_search_queries_without_loading_full_snapshot() {
        use std::collections::BTreeMap;

        let mut snap = IndexSnapshot::default();
        let mut tags1 = BTreeMap::new();
        tags1.insert("doc_type".to_string(), "task".to_string());
        tags1.insert("project".to_string(), "core".to_string());

        let mut tags2 = BTreeMap::new();
        tags2.insert("doc_type".to_string(), "advisory".to_string());
        tags2.insert("project".to_string(), "sec".to_string());

        snap.assets.insert(
            1,
            (
                AssetRecord {
                    asset_id: 1,
                    modality: Modality::Text,
                    payload_len: 32,
                    uri: "workspace/tasks/TASK-M11-001.yml".to_string(),
                    mtime_ms: 0,
                    locator: None,
                    immutable: true,
                    tags: tags1,
                },
                1,
            ),
        );
        snap.assets.insert(
            2,
            (
                AssetRecord {
                    asset_id: 2,
                    modality: Modality::Text,
                    payload_len: 32,
                    uri: "workspace/sec/CVE-2026-1042.md".to_string(),
                    mtime_ms: 0,
                    locator: None,
                    immutable: true,
                    tags: tags2,
                },
                2,
            ),
        );
        snap.projections.insert(
            10,
            FoldedProjection {
                id: 10,
                asset_id: 1,
                modality: Modality::Text,
                extractor_id: 1,
                coord: Coordinate::TextRange {
                    start_char: 0,
                    end_char: 20,
                },
                layer_tokens: vec![4],
                kinds: vec![TokenKind::Semantic],
                label: "TASK-M11-001: SQLite FTS5 index".to_string(),
            },
        );
        snap.projections.insert(
            11,
            FoldedProjection {
                id: 11,
                asset_id: 2,
                modality: Modality::Text,
                extractor_id: 1,
                coord: Coordinate::TextRange {
                    start_char: 0,
                    end_char: 20,
                },
                layer_tokens: vec![4],
                kinds: vec![TokenKind::Semantic],
                label: "CVE-2026-1042: Bounds check".to_string(),
            },
        );

        let tmp = std::env::temp_dir().join("holix_m11_fts5_test.db");
        let _ = std::fs::remove_file(&tmp);
        save_snapshot(&tmp, &snap).unwrap();

        let hits = super::search_fts(&tmp, "TASK-M11-001", None, &BTreeMap::new(), 10).unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].proj_id, 10);

        let mut filter = BTreeMap::new();
        filter.insert("doc_type".to_string(), "advisory".to_string());
        let empty_q = super::search_fts(&tmp, "", Some("workspace/sec/"), &filter, 1).unwrap();
        assert_eq!(empty_q.len(), 1);
        assert_eq!(empty_q[0].proj_id, 11);

        let _ = std::fs::remove_file(&tmp);
    }

    #[cfg(feature = "sqlite")]
    #[test]
    fn save_sqlite_delta_updates_dirty_assets_and_cleans_orphaned_edges() {
        use std::collections::BTreeMap;
        use crate::ingest::ingest_bytes;

        let base = std::env::temp_dir().join("holix_m16_sqlite_delta_ghost_edge_test");
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        let db_path = base.join("index.db");

        let mut snap = IndexSnapshot::default();
        let a_id = ingest_bytes(
            &mut snap,
            "a.rs".to_string(),
            None,
            "rs",
            b"pub fn ghost_token_old() {}\n",
            true,
            BTreeMap::new(),
        )
        .unwrap();
        let b_id = ingest_bytes(
            &mut snap,
            "b.rs".to_string(),
            None,
            "rs",
            b"pub fn stay_token() {}\n",
            true,
            BTreeMap::new(),
        )
        .unwrap();
        let old_a_pids: Vec<u32> = snap
            .projections
            .values()
            .filter(|p| p.asset_id == a_id)
            .map(|p| p.id)
            .collect();
        let b_pid = snap
            .projections
            .values()
            .find(|p| p.asset_id == b_id)
            .map(|p| p.id)
            .unwrap();
        save_snapshot(&db_path, &snap).unwrap();

        // Seed concept_node + upward_edges + semantic_edges referencing old_a_pids[0].
        let old_pid = old_a_pids[0];
        let conn = rusqlite::Connection::open(&db_path).unwrap();
        conn.execute(
            "INSERT INTO concept_nodes (node_id, rank, label, gist) VALUES (1, 1, 'C', 'g')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO upward_edges (src_kind, src_id, src_rank, src_opaque, target_node_id, role) VALUES ('proj', ?1, 0, 0, 1, 'Evidences')",
            rusqlite::params![i64::from(old_pid)],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO semantic_edges (src_kind, src_id, dst_kind, dst_id, relation, weight, evidence) VALUES (1, ?1, 1, ?2, 'calls', 0.9, '')",
            rusqlite::params![i64::from(old_pid), i64::from(b_pid)],
        )
        .unwrap();
        drop(conn);

        // Replace a.rs via ingest_bytes and run save_snapshot_delta.
        let a_id_new = ingest_bytes(
            &mut snap,
            "a.rs".to_string(),
            None,
            "rs",
            b"pub fn fresh_token_new() {}\n",
            true,
            BTreeMap::new(),
        )
        .unwrap();
        assert_eq!(a_id_new, a_id);
        super::save_snapshot_delta(&db_path, &snap, &[], &[a_id], &old_a_pids).unwrap();

        let ghost_hits =
            super::search_fts(&db_path, "ghost_token_old", None, &BTreeMap::new(), 10).unwrap();
        assert!(ghost_hits.is_empty(), "old FTS5 rows left ghost hits");
        let fresh_hits =
            super::search_fts(&db_path, "fresh_token_new", None, &BTreeMap::new(), 10).unwrap();
        assert_eq!(fresh_hits.len(), 2);
        let stay_hits =
            super::search_fts(&db_path, "stay_token", None, &BTreeMap::new(), 10).unwrap();
        assert_eq!(stay_hits.len(), 2);

        let conn = rusqlite::Connection::open(&db_path).unwrap();
        let upward_left: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM upward_edges WHERE src_id = ?1",
                rusqlite::params![i64::from(old_pid)],
                |r| r.get(0),
            )
            .unwrap();
        let sem_left: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM semantic_edges WHERE src_id = ?1 OR dst_id = ?1",
                rusqlite::params![i64::from(old_pid)],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(upward_left, 0, "orphaned upward_edges not pruned");
        assert_eq!(sem_left, 0, "orphaned semantic_edges not pruned");
        drop(conn);

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    #[cfg(feature = "sqlite")]
    fn identifier_split_hits_fts5_while_doc_comments_route_semantically() {
        let base = std::env::temp_dir().join("holix_tdd_m15_001_split_index");
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        let db_path = base.join("index.db");

        let c_src = "/**\n * Throttle dirty page writeback across backing devices when memory pressure rises.\n */\nvoid balance_dirty_pages_ratelimited(struct address_space *mapping)\n{\n    unsigned long pages = 0;\n}\n";
        let mut store = crate::store::IndexStore::new();
        let mut next_pid = 1u32;
        let pids = crate::ingest::ingest_markdown_or_code(
            &mut store,
            1,
            "mm/page-writeback.c".to_string(),
            Modality::Text,
            1,
            c_src,
            &mut next_pid,
        )
        .unwrap();
        assert!(!pids.is_empty());

        let mut snap = IndexSnapshot::default();
        if let Some(a) = store.asset(1) {
            snap.assets.insert(a.asset_id, (a.clone(), content_hash_64(c_src.as_bytes())));
        }
        for p in store.projections() {
            snap.projections.insert(p.id, p.clone());
        }
        save_snapshot(&db_path, &snap).unwrap();

        let conn = rusqlite::Connection::open(&db_path).unwrap();
        let mut stmt = conn
            .prepare("SELECT COUNT(*) FROM projections_fts WHERE projections_fts MATCH 'balance AND ratelimited'")
            .unwrap();
        // Warm SQLite page cache once, then measure FTS5 split-identifier query latency.
        let _: i64 = stmt.query_row([], |row| row.get(0)).unwrap();
        let t0 = std::time::Instant::now();
        let fts_hits: i64 = stmt.query_row([], |row| row.get(0)).unwrap();
        let elapsed_ms = t0.elapsed().as_secs_f64() * 1000.0;
        drop(stmt);
        assert!(
            fts_hits >= 1,
            "snake_case split tokens must hit projections_fts (got {fts_hits})"
        );
        let limit_ms = if cfg!(debug_assertions) { 10.0 } else { 2.0 };
        assert!(
            elapsed_ms < limit_ms,
            "FTS5 split-identifier query must complete in < {limit_ms} ms, took {elapsed_ms:.3} ms"
        );

        #[cfg(feature = "semantic")]
        {
            use crate::semantic::{
                Embedder, FeatureHashEmbedder, OrionRouter, SemanticId, SemanticKind, VectorRouter,
            };
            let vdb_path = base.join("router.vdb");
            let embedder = FeatureHashEmbedder;
            let mut router = OrionRouter::open(&vdb_path).unwrap();
            let mut target_sid = None;
            for p in store.projections() {
                let text = format!("{} mm/page-writeback.c", p.label);
                let sid = SemanticId::new(SemanticKind::Fold, u64::from(p.id));
                router.upsert(sid, &embedder.embed(&text).unwrap()).unwrap();
                target_sid = Some(sid);
            }
            let hits = router
                .search_kinds(
                    &embedder.embed("dirty page writeback throttling").unwrap(),
                    5,
                    &[SemanticKind::Fold],
                )
                .unwrap();
            assert!(!hits.is_empty());
            assert_eq!(Some(hits[0].0), target_sid);
        }

        drop(conn);
        let _ = std::fs::remove_dir_all(&base);
    }
}
