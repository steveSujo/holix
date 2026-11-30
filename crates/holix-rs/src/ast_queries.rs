use std::collections::HashMap;
use std::path::{Path, PathBuf};

/// Supported modular AST grammar languages backed by `arborium-*`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AstLang {
    C,
    Rust,
    Python,
    TypeScript,
}

impl AstLang {
    /// Maps a lowercase file extension to an `AstLang`.
    pub fn from_extension(ext: &str) -> Option<Self> {
        match ext.to_ascii_lowercase().as_str() {
            "c" | "h" => Some(Self::C),
            "rs" => Some(Self::Rust),
            "py" => Some(Self::Python),
            "ts" | "tsx" | "js" | "jsx" => Some(Self::TypeScript),
            _ => None,
        }
    }

    /// Returns canonical `.scm` filename stem.
    pub const fn slug(self) -> &'static str {
        match self {
            Self::C => "c",
            Self::Rust => "rust",
            Self::Python => "python",
            Self::TypeScript => "typescript",
        }
    }

    /// Returns built-in embedded `.scm` query source.
    pub const fn embedded_scm(self) -> &'static str {
        match self {
            Self::C => include_str!("../queries/c.scm"),
            Self::Rust => include_str!("../queries/rust.scm"),
            Self::Python => include_str!("../queries/python.scm"),
            Self::TypeScript => include_str!("../queries/typescript.scm"),
        }
    }
}

/// Resolves `.scm` query text in strict priority:
/// `<repo_root>/.holix/queries/<lang>.scm` -> `~/.holix/queries/<lang>.scm` -> embedded default.
pub fn resolve_scm_source(repo_root: Option<&Path>, lang: AstLang) -> (String, &'static str) {
    let filename = format!("{}.scm", lang.slug());
    if let Some(root) = repo_root {
        let repo_override = root.join(".holix").join("queries").join(&filename);
        if let Ok(raw) = std::fs::read_to_string(&repo_override) {
            return (raw, "repo");
        }
    }
    if let Some(home) = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")) {
        let user_override = PathBuf::from(home)
            .join(".holix")
            .join("queries")
            .join(&filename);
        if let Ok(raw) = std::fs::read_to_string(&user_override) {
            return (raw, "user");
        }
    }
    (lang.embedded_scm().to_string(), "embedded")
}

/// Captured structural symbol extracted via `@fold.*` `.scm` queries.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CapturedSymbol {
    pub name: String,
    pub doc: Option<String>,
    pub start_byte: usize,
    pub end_byte: usize,
    pub is_export: bool,
    pub calls: Vec<String>,
}

/// Result of running lazy per-extension `.scm` capture extraction.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct AstCaptureResult {
    pub symbols: Vec<CapturedSymbol>,
    pub diagnostics: Vec<String>,
}

/// Synthesizes Depth-2 control-flow summary lines (branch guards, lock pairs, error paths)
/// on demand from a byte span without storing raw bodies inside `index.db`.
pub fn extract_depth2_control_flow(text: &str, start_byte: usize, end_byte: usize) -> Vec<String> {
    let Some(slice) = text.get(start_byte..end_byte.min(text.len())) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for line in slice.lines() {
        let t = line.trim();
        let lower = t.to_ascii_lowercase();
        let is_lock = lower.contains("spin_lock")
            || lower.contains("spin_unlock")
            || lower.contains("mutex_lock")
            || lower.contains("mutex_unlock")
            || lower.contains(".lock(")
            || lower.contains(".unlock(");
        let is_guard = t.starts_with("if ") || t.starts_with("if(") || t.contains("else if");
        let is_err_path = lower.contains("goto err")
            || lower.contains("return -")
            || lower.contains("return err(")
            || (t.ends_with(':') && lower.starts_with("err"));
        if is_lock || is_guard || is_err_path {
            out.push(t.to_string());
        }
    }
    out
}

#[cfg(feature = "ast-core")]
fn language_for(lang: AstLang) -> Option<tree_sitter::Language> {
    match lang {
        AstLang::C => {
            #[cfg(feature = "lang-c")]
            {
                Some(arborium_c::language().into())
            }
            #[cfg(not(feature = "lang-c"))]
            {
                None
            }
        }
        AstLang::Rust => {
            #[cfg(feature = "lang-rust")]
            {
                Some(arborium_rust::language().into())
            }
            #[cfg(not(feature = "lang-rust"))]
            {
                None
            }
        }
        AstLang::Python => {
            #[cfg(feature = "lang-python")]
            {
                Some(arborium_python::language().into())
            }
            #[cfg(not(feature = "lang-python"))]
            {
                None
            }
        }
        AstLang::TypeScript => {
            #[cfg(feature = "lang-typescript")]
            {
                Some(arborium_typescript::language().into())
            }
            #[cfg(not(feature = "lang-typescript"))]
            {
                None
            }
        }
    }
}

#[cfg(feature = "ast-core")]
struct CachedLangEngine {
    parser: tree_sitter::Parser,
    query: tree_sitter::Query,
    diagnostic: Option<String>,
}

/// Lazy per-extension `Parser` + compiled `Query` cache.
#[derive(Default)]
pub struct AstParserCache {
    #[cfg(feature = "ast-core")]
    engines: HashMap<AstLang, CachedLangEngine>,
    #[cfg(not(feature = "ast-core"))]
    _unused: HashMap<AstLang, ()>,
}

impl AstParserCache {
    pub fn new() -> Self {
        Self::default()
    }

    #[cfg(feature = "ast-core")]
    pub fn extract_captures(
        &mut self,
        repo_root: Option<&Path>,
        lang: AstLang,
        source: &str,
    ) -> AstCaptureResult {
        use tree_sitter::StreamingIterator;

        if let std::collections::hash_map::Entry::Vacant(e) = self.engines.entry(lang) {
            let Some(ts_lang) = language_for(lang) else {
                return AstCaptureResult::default();
            };
            let mut parser = tree_sitter::Parser::new();
            if parser.set_language(&ts_lang).is_err() {
                return AstCaptureResult::default();
            }
            let (scm_src, origin) = resolve_scm_source(repo_root, lang);
            let (query, diagnostic) = match tree_sitter::Query::new(&ts_lang, &scm_src) {
                Ok(q) => (q, None),
                Err(err) => {
                    let diag = format!(
                        "holix: invalid {origin} query {}.scm ({}); falling back to embedded default",
                        lang.slug(),
                        err.message
                    );
                    match tree_sitter::Query::new(&ts_lang, lang.embedded_scm()) {
                        Ok(q) => (q, Some(diag)),
                        Err(_) => {
                            return AstCaptureResult {
                                symbols: Vec::new(),
                                diagnostics: vec![diag],
                            };
                        }
                    }
                }
            };
            e.insert(CachedLangEngine {
                parser,
                query,
                diagnostic,
            });
        }

        let Some(engine) = self.engines.get_mut(&lang) else {
            return AstCaptureResult::default();
        };
        let mut result = AstCaptureResult::default();
        if let Some(diag) = &engine.diagnostic {
            result.diagnostics.push(diag.clone());
        }
        let Some(tree) = engine.parser.parse(source, None) else {
            return result;
        };

        let capture_names = engine.query.capture_names();
        let idx_symbol = capture_names.iter().position(|n| *n == "fold.symbol");
        let idx_name = capture_names.iter().position(|n| *n == "fold.name");
        let idx_doc = capture_names.iter().position(|n| *n == "fold.doc");
        let idx_call = capture_names.iter().position(|n| *n == "fold.call");
        let idx_export = capture_names.iter().position(|n| *n == "fold.export");

        let mut docs: Vec<(usize, String)> = Vec::new();
        let mut calls: Vec<(usize, String)> = Vec::new();
        let mut raw_symbols: Vec<(usize, usize, String, bool)> = Vec::new();

        let mut cursor = tree_sitter::QueryCursor::new();
        let mut matches = cursor.matches(&engine.query, tree.root_node(), source.as_bytes());
        while let Some(m) = matches.next() {
            let mut sym_span: Option<(usize, usize)> = None;
            let mut sym_name: Option<String> = None;
            let mut is_export = false;
            for cap in m.captures() {
                let ci = cap.index as usize;
                let text = cap
                    .node
                    .utf8_text(source.as_bytes())
                    .unwrap_or("")
                    .trim()
                    .to_string();
                if Some(ci) == idx_symbol {
                    sym_span = Some((cap.node.start_byte(), cap.node.end_byte()));
                } else if Some(ci) == idx_name && !text.is_empty() {
                    sym_name = Some(text);
                } else if Some(ci) == idx_doc && !text.is_empty() {
                    docs.push((cap.node.end_byte(), text));
                } else if Some(ci) == idx_call && !text.is_empty() {
                    calls.push((cap.node.start_byte(), text));
                } else if Some(ci) == idx_export {
                    is_export = true;
                    if sym_span.is_none() {
                        sym_span = Some((cap.node.start_byte(), cap.node.end_byte()));
                    }
                }
            }
            if let Some((sb, eb)) = sym_span {
                let fallback_name = source
                    .get(sb..eb.min(source.len()))
                    .and_then(|s| s.lines().next())
                    .unwrap_or("")
                    .trim()
                    .to_string();
                let name = sym_name.unwrap_or(fallback_name);
                if !name.is_empty() {
                    raw_symbols.push((sb, eb, name, is_export));
                }
            }
        }

        raw_symbols.sort_by_key(|(sb, eb, _, _)| (*sb, *eb));
        for (sb, eb, name, is_export) in raw_symbols {
            let doc = docs
                .iter()
                .rev()
                .find(|(end_b, _)| *end_b <= sb && sb.saturating_sub(*end_b) <= 8)
                .map(|(_, d)| d.clone());
            let sym_calls: Vec<String> = calls
                .iter()
                .filter(|(pos, _)| *pos >= sb && *pos <= eb)
                .map(|(_, c)| c.clone())
                .collect();
            result.symbols.push(CapturedSymbol {
                name,
                doc,
                start_byte: sb,
                end_byte: eb,
                is_export,
                calls: sym_calls,
            });
        }
        result
    }

    #[cfg(not(feature = "ast-core"))]
    pub fn extract_captures(
        &mut self,
        _repo_root: Option<&Path>,
        _lang: AstLang,
        _source: &str,
    ) -> AstCaptureResult {
        AstCaptureResult::default()
    }
}
