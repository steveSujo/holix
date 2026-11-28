/// Renders the version-stamped `SKILL.md` for `singular skill`.
pub fn render_skill() -> String {
    format!(
        include_str!("skill_template.md"),
        version = env!("CARGO_PKG_VERSION")
    )
}

#[cfg(test)]
mod tests {
    use super::render_skill;

    #[test]
    fn skill_contains_version_and_all_mcp_tools() {
        let rendered = render_skill();
        assert!(rendered.contains(env!("CARGO_PKG_VERSION")));
        for tool in [
            "singular_ingest",
            "singular_discover",
            "singular_unfold",
            "singular_hydrate",
            "singular_annotate",
            "singular_concepts",
            "singular_report",
            "singular://",
        ] {
            assert!(rendered.contains(tool), "missing tool {tool} in SKILL.md");
        }
    }
}
