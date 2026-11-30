use holix_core_verified::store_compat::subspan_within_parent;

use crate::hydrate::DEFAULT_MAX_HYDRATE_BYTES;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LeanDecl {
    pub kind: String,
    pub name: String,
    pub qualified_name: String,
    pub namespace: String,
    pub head_symbol: String,
    pub has_sorry: bool,
    pub sig_start: usize,
    pub sig_end: usize,
    pub decl_start: usize,
    pub decl_end: usize,
    pub signature_text: String,
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct LeanSliceResult {
    pub decls: Vec<LeanDecl>,
    pub imports: Vec<String>,
    pub file_has_sorry: bool,
}

/// Replaces nested `/- ... -/` block comments, `--` line comments, and `"..."` string literals
/// with ASCII spaces while preserving exact byte length and `\n` newlines.
pub fn strip_lean_comments_and_strings(src: &str) -> String {
    let bytes = src.as_bytes();
    let mut out = vec![b' '; bytes.len()];
    let mut i = 0usize;
    let mut block_depth = 0usize;
    let mut in_line_comment = false;
    let mut in_string = false;

    while i < bytes.len() {
        let b = bytes[i];
        if in_line_comment {
            if b == b'\n' {
                out[i] = b'\n';
                in_line_comment = false;
            }
            i += 1;
            continue;
        }
        if block_depth > 0 {
            if b == b'\n' {
                out[i] = b'\n';
                i += 1;
            } else if b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'-' {
                block_depth += 1;
                i += 2;
            } else if b == b'-' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
                block_depth -= 1;
                i += 2;
            } else {
                i += 1;
            }
            continue;
        }
        if in_string {
            if b == b'\n' {
                out[i] = b'\n';
            } else if b == b'\\' && i + 1 < bytes.len() {
                if bytes[i + 1] == b'\n' {
                    out[i + 1] = b'\n';
                }
                i += 2;
                continue;
            } else if b == b'"' {
                in_string = false;
            }
            i += 1;
            continue;
        }

        if b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'-' {
            block_depth = 1;
            i += 2;
            continue;
        }
        if b == b'-' && i + 1 < bytes.len() && bytes[i + 1] == b'-' {
            in_line_comment = true;
            i += 2;
            continue;
        }
        if b == b'"' {
            in_string = true;
            i += 1;
            continue;
        }
        out[i] = b;
        i += 1;
    }

    // Input was valid UTF-8 and we only replaced ASCII comment/string bytes with ASCII spaces/newlines,
    // except multi-byte UTF-8 inside comments/strings which were replaced byte-for-byte with ASCII spaces.
    String::from_utf8(out).unwrap_or_else(|_| " ".repeat(bytes.len()))
}

fn is_ident_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_' || c == '\'' || c == '.'
}

fn contains_standalone_sorry(stripped: &str) -> bool {
    let mut start = None;
    for (idx, ch) in stripped.char_indices() {
        let is_word = ch.is_alphanumeric() || ch == '_';
        match (start, is_word) {
            (None, true) => start = Some(idx),
            (Some(s), false) => {
                if &stripped[s..idx] == "sorry" {
                    return true;
                }
                start = None;
            }
            _ => {}
        }
    }
    if let Some(s) = start {
        if &stripped[s..] == "sorry" {
            return true;
        }
    }
    false
}

#[derive(Debug, Clone)]
enum Scope {
    Namespace(Vec<String>),
    Section,
    Mutual,
}

const DECL_KINDS: &[&str] = &[
    "theorem",
    "lemma",
    "def",
    "structure",
    "inductive",
    "instance",
    "axiom",
    "abbrev",
];

const MODIFIERS: &[&str] = &["private", "protected", "noncomputable", "unsafe", "partial"];

fn line_starts(s: &str) -> Vec<usize> {
    let mut starts = vec![0usize];
    for (idx, b) in s.bytes().enumerate() {
        if b == b'\n' && idx + 1 < s.len() {
            starts.push(idx + 1);
        }
    }
    starts
}

fn parse_decl_header(trimmed: &str) -> Option<(&'static str, String)> {
    let mut rest = trimmed.trim_start();
    while rest.starts_with("@[") {
        let close = rest.find(']')?;
        rest = rest[close + 1..].trim_start();
    }
    loop {
        let mut matched_mod = false;
        for &m in MODIFIERS {
            if let Some(after) = rest.strip_prefix(m) {
                if after.starts_with(char::is_whitespace) {
                    rest = after.trim_start();
                    matched_mod = true;
                    break;
                }
            }
        }
        if !matched_mod {
            break;
        }
    }
    for &kind in DECL_KINDS {
        if let Some(after) = rest.strip_prefix(kind) {
            if after.starts_with(char::is_whitespace) {
                let after = after.trim_start();
                let name: String = after.chars().take_while(|&c| is_ident_char(c)).collect();
                if !name.is_empty() {
                    return Some((kind, name));
                }
                if kind == "instance" {
                    return Some((kind, "instance".to_string()));
                }
            }
        }
    }
    None
}

fn find_top_level_colon(sig_text: &str) -> Option<usize> {
    let mut depth = 0usize;
    for (idx, ch) in sig_text.char_indices() {
        match ch {
            '(' | '{' | '[' => depth += 1,
            ')' | '}' | ']' => depth = depth.saturating_sub(1),
            ':' if depth == 0 => {
                // Skip `:=` just in case
                if !sig_text[idx..].starts_with(":=") {
                    return Some(idx);
                }
            }
            _ => {}
        }
    }
    None
}

fn extract_head_symbol(sig_text: &str) -> String {
    let Some(colon_idx) = find_top_level_colon(sig_text) else {
        return String::new();
    };
    let mut s = sig_text[colon_idx + 1..].trim_start();
    loop {
        if s.starts_with("forall") || s.starts_with('∀') {
            if let Some((_, rhs)) = s.split_once(',') {
                s = rhs.trim_start();
                continue;
            }
        }
        if s.starts_with('(') || s.starts_with('{') || s.starts_with('[') {
            let open = s.chars().next().unwrap();
            let close = match open {
                '(' => ')',
                '{' => '}',
                '[' => ']',
                _ => break,
            };
            if let Some(pos) = s.find(close) {
                let rest = s[pos + 1..].trim_start();
                if rest.starts_with("→") || rest.starts_with("->") {
                    s = rest
                        .trim_start_matches('→')
                        .trim_start_matches("->")
                        .trim_start();
                    continue;
                }
                if !rest.is_empty() {
                    s = rest;
                    continue;
                }
            }
        }
        break;
    }
    // Check top-level infix goal relations before falling back to leading identifier.
    let mut depth = 0usize;
    let mut prev_ws = true;
    for (idx, ch) in s.char_indices() {
        match ch {
            '(' | '{' | '[' => depth += 1,
            ')' | '}' | ']' => depth = depth.saturating_sub(1),
            '=' if depth == 0 && prev_ws => return "Eq".to_string(),
            '<' if depth == 0 && prev_ws => {
                if s[idx..].starts_with("<=") {
                    return "LE.le".to_string();
                }
                return "LT.lt".to_string();
            }
            '≤' if depth == 0 => return "LE.le".to_string(),
            _ => {}
        }
        prev_ws = ch.is_whitespace();
    }
    let tok: String = s
        .chars()
        .take_while(|c| !c.is_whitespace() && *c != '(' && *c != '{' && *c != ',')
        .collect();
    if tok == "∃" {
        "Exists".to_string()
    } else {
        tok
    }
}

fn current_ns(scopes: &[Scope]) -> String {
    let mut parts = Vec::new();
    for s in scopes {
        if let Scope::Namespace(segs) = s {
            parts.extend(segs.iter().cloned());
        }
    }
    parts.join(".")
}

/// Deterministically slices a Lean 4 source file into signature-only declaration folds,
/// qualified namespaces, faceted tags, and top-level `import` edges.
pub fn slice_lean_source(src: &str) -> LeanSliceResult {
    let stripped = strip_lean_comments_and_strings(src);
    let starts = line_starts(&stripped);
    let mut scopes: Vec<Scope> = Vec::new();
    let mut imports = Vec::new();
    let mut decls = Vec::new();

    struct PendingDecl {
        kind: String,
        name: String,
        qualified_name: String,
        namespace: String,
        decl_start: usize,
        sig_end: Option<usize>,
    }
    let mut pending: Option<PendingDecl> = None;

    for (idx, &start) in starts.iter().enumerate() {
        let end = starts.get(idx + 1).copied().unwrap_or(stripped.len());
        let line = &stripped[start..end];
        let trimmed = line.trim();
        let is_top_level = !line.starts_with(char::is_whitespace);

        if is_top_level && !trimmed.is_empty() {
            let is_scope_or_decl = trimmed.starts_with("namespace ")
                || trimmed.starts_with("section")
                || trimmed == "mutual"
                || trimmed == "end"
                || trimmed.starts_with("end ")
                || trimmed.starts_with("import ")
                || parse_decl_header(trimmed).is_some();
            if is_scope_or_decl {
                if let Some(p) = pending.take() {
                    let decl_end = start;
                    let sig_end = p.sig_end.unwrap_or(decl_end).min(decl_end);
                    if subspan_within_parent(
                        p.decl_start as u64,
                        sig_end as u64,
                        p.decl_start as u64,
                        decl_end as u64,
                        DEFAULT_MAX_HYDRATE_BYTES,
                    ) {
                        let body_slice = &stripped[p.decl_start..decl_end];
                        let sig_text = src[p.decl_start..sig_end].trim().to_string();
                        let head_symbol = extract_head_symbol(&sig_text);
                        decls.push(LeanDecl {
                            kind: p.kind,
                            name: p.name,
                            qualified_name: p.qualified_name,
                            namespace: p.namespace,
                            head_symbol,
                            has_sorry: contains_standalone_sorry(body_slice),
                            sig_start: p.decl_start,
                            sig_end,
                            decl_start: p.decl_start,
                            decl_end,
                            signature_text: sig_text,
                        });
                    }
                }
            }
        }

        if let Some(rest) = trimmed.strip_prefix("import ") {
            if is_top_level {
                let mod_path = rest.trim().to_string();
                if !mod_path.is_empty() {
                    imports.push(mod_path);
                }
                continue;
            }
        }

        if is_top_level {
            if let Some(rest) = trimmed.strip_prefix("namespace ") {
                let segs: Vec<String> = rest
                    .trim()
                    .split('.')
                    .filter(|s| !s.is_empty())
                    .map(ToString::to_string)
                    .collect();
                if !segs.is_empty() {
                    scopes.push(Scope::Namespace(segs));
                }
                continue;
            }
            if trimmed == "section" || trimmed.starts_with("section ") {
                scopes.push(Scope::Section);
                continue;
            }
            if trimmed == "mutual" {
                scopes.push(Scope::Mutual);
                continue;
            }
            if trimmed == "end" || trimmed.starts_with("end ") {
                let end_arg = trimmed
                    .strip_prefix("end")
                    .map(str::trim)
                    .filter(|s| !s.is_empty());
                match end_arg {
                    None => {
                        scopes.pop();
                    }
                    Some(arg) => {
                        let end_segs: Vec<&str> = arg.split('.').filter(|s| !s.is_empty()).collect();
                        if let Some(last) = scopes.last_mut() {
                            match last {
                                Scope::Namespace(segs) => {
                                    if segs.len() > end_segs.len() {
                                        let new_len = segs.len() - end_segs.len();
                                        segs.truncate(new_len);
                                    } else {
                                        scopes.pop();
                                    }
                                }
                                Scope::Section | Scope::Mutual => {
                                    scopes.pop();
                                }
                            }
                        }
                    }
                }
                continue;
            }
            if let Some((kind, name)) = parse_decl_header(trimmed) {
                let ns = current_ns(&scopes);
                let qualified_name = if ns.is_empty() {
                    name.clone()
                } else {
                    format!("{ns}.{name}")
                };
                let sig_end = line.find(":=").map(|off| start + off);
                pending = Some(PendingDecl {
                    kind: kind.to_string(),
                    name,
                    qualified_name,
                    namespace: ns,
                    decl_start: start,
                    sig_end,
                });
                continue;
            }
        }

        if let Some(p) = pending.as_mut() {
            if p.sig_end.is_none() {
                if let Some(off) = line.find(":=") {
                    p.sig_end = Some(start + off);
                }
            }
        }
    }

    if let Some(p) = pending.take() {
        let decl_end = src.len();
        let sig_end = p.sig_end.unwrap_or(decl_end).min(decl_end);
        if subspan_within_parent(
            p.decl_start as u64,
            sig_end as u64,
            p.decl_start as u64,
            decl_end as u64,
            DEFAULT_MAX_HYDRATE_BYTES,
        ) {
            let body_slice = &stripped[p.decl_start..decl_end];
            let sig_text = src[p.decl_start..sig_end].trim().to_string();
            let head_symbol = extract_head_symbol(&sig_text);
            decls.push(LeanDecl {
                kind: p.kind,
                name: p.name,
                qualified_name: p.qualified_name,
                namespace: p.namespace,
                head_symbol,
                has_sorry: contains_standalone_sorry(body_slice),
                sig_start: p.decl_start,
                sig_end,
                decl_start: p.decl_start,
                decl_end,
                signature_text: sig_text,
            });
        }
    }

    let file_has_sorry = contains_standalone_sorry(&stripped);
    LeanSliceResult {
        decls,
        imports,
        file_has_sorry,
    }
}

#[cfg(kani)]
mod kani_proofs {
    use super::*;

    #[kani::proof]
    fn verify_lean_slicer_bounds_no_panic() {
        let sample = "namespace A.B\ntheorem t (x : Nat) : x = x := by\n  rfl\nend B\n";
        let res = slice_lean_source(sample);
        for d in &res.decls {
            assert!(subspan_within_parent(
                d.sig_start as u64,
                d.sig_end as u64,
                d.decl_start as u64,
                d.decl_end as u64,
                DEFAULT_MAX_HYDRATE_BYTES,
            ));
            assert!(sample.is_char_boundary(d.sig_start));
            assert!(sample.is_char_boundary(d.sig_end));
            assert!(sample.is_char_boundary(d.decl_start));
            assert!(sample.is_char_boundary(d.decl_end));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lean_slicer_handles_nested_comments_dotted_ns_abbrev_and_imports() {
        let src = r#"import Mathlib.Data.Nat.Basic
import LittleBit.Core

/- outer comment
  /- nested comment with sorry and theorem fake : True := by sorry -/
  still in outer comment
-/
namespace Foo.Bar
section Helper

def no_sorry (n : Nat) : Nat := n + 1

abbrev AliasNat (n : Nat) : Nat := n

end Helper

section
def anon_helper (n : Nat) : Nat := n
end

theorem binder_eq (x : Nat) {y : Nat} : x = y := by
  sorry

theorem rank_padding_invariance (n : Nat) : n < n + 1 := by
  -- sorry inside line comment
  let s := "sorry inside string"
  omega

theorem incomplete_lemma (a b : Nat) : a = b := by
  sorry

end Bar
theorem top_after_bar (x : Nat) : x = x := by
  rfl
end Foo
"#;

        let res = slice_lean_source(src);
        assert_eq!(
            res.imports,
            vec![
                "Mathlib.Data.Nat.Basic".to_string(),
                "LittleBit.Core".to_string()
            ]
        );
        assert!(res.file_has_sorry);
        assert_eq!(res.decls.len(), 7);

        assert_eq!(res.decls[0].qualified_name, "Foo.Bar.no_sorry");
        assert_eq!(res.decls[0].kind, "def");
        assert!(!res.decls[0].has_sorry);

        assert_eq!(res.decls[1].qualified_name, "Foo.Bar.AliasNat");
        assert_eq!(res.decls[1].kind, "abbrev");

        assert_eq!(res.decls[2].qualified_name, "Foo.Bar.anon_helper");
        assert_eq!(res.decls[3].qualified_name, "Foo.Bar.binder_eq");
        assert_eq!(res.decls[3].head_symbol, "Eq");
        assert!(res.decls[3].has_sorry);

        assert_eq!(
            res.decls[4].qualified_name,
            "Foo.Bar.rank_padding_invariance"
        );
        assert!(!res.decls[4].has_sorry);
        assert!(!res.decls[4].signature_text.contains("omega"));

        assert_eq!(res.decls[5].qualified_name, "Foo.Bar.incomplete_lemma");
        assert!(res.decls[5].has_sorry);

        assert_eq!(res.decls[6].qualified_name, "Foo.top_after_bar");
    }
}
