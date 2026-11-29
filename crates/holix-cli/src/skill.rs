/// Renders the version-stamped `SKILL.md` for `holix skill`.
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
            "holix_ingest",
            "holix_discover",
            "holix_unfold",
            "holix_hydrate",
            "holix_annotate",
            "holix_concepts",
            "holix_report",
            "holix://",
        ] {
            assert!(rendered.contains(tool), "missing tool {tool} in SKILL.md");
        }
    }
}
