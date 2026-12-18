const TOKEN: &str = "${CLAUDE_PLUGIN_ROOT}";
const REPLACEMENT: &str = "<plugin-root>";

/// Rewrites `${CLAUDE_PLUGIN_ROOT}` to `<plugin-root>` and, when at least one
/// replacement happened, inserts a one-line preamble directly after the YAML
/// frontmatter. `depth` is the number of levels from the file up to the plugin root.
/// Text without the token is returned unchanged.
pub fn rewrite(markdown: &str, depth: usize) -> String {
    if !markdown.contains(TOKEN) {
        return markdown.to_string();
    }
    let replaced = markdown.replace(TOKEN, REPLACEMENT);
    let insert_at = frontmatter_end(&replaced).unwrap_or(0);
    let mut out = String::with_capacity(replaced.len() + 128);
    out.push_str(&replaced[..insert_at]);
    out.push_str(&preamble(depth));
    out.push('\n');
    out.push_str(&replaced[insert_at..]);
    out
}

/// Like [`rewrite`] for an agent body (no frontmatter): the preamble goes first
/// and explains how to resolve the plugin root from the installed agent file.
pub fn rewrite_agent(body: &str) -> String {
    if !body.contains(TOKEN) {
        return body.to_string();
    }
    format!(
        "{REPLACEMENT} is the plugin directory that contains the agents/ folder this agent file is installed from (resolve ~/.codex/agents/<name>.toml's symlink).\n{}",
        body.replace(TOKEN, REPLACEMENT)
    )
}

/// Byte offset just past the closing `---` line of a leading YAML frontmatter block.
fn frontmatter_end(markdown: &str) -> Option<usize> {
    let mut lines = markdown.split_inclusive('\n');
    let first = lines.next()?;
    if first.trim_end_matches(['\r', '\n']) != "---" {
        return None;
    }
    let mut offset = first.len();
    for line in lines {
        offset += line.len();
        if line.trim_end_matches(['\r', '\n']) == "---" {
            return Some(offset);
        }
    }
    None
}

fn preamble(depth: usize) -> String {
    let levels = match depth {
        0 => "zero".to_string(),
        1 => "one".to_string(),
        2 => "two".to_string(),
        3 => "three".to_string(),
        4 => "four".to_string(),
        5 => "five".to_string(),
        n => n.to_string(),
    };
    format!("{REPLACEMENT} is the directory {levels} levels above this SKILL.md.")
}

#[cfg(test)]
mod tests {
    use super::rewrite;

    const SKILL: &str = "---\nname: demo\ndescription: x\n---\n\nRun ${CLAUDE_PLUGIN_ROOT}/scripts/a.sh and ${CLAUDE_PLUGIN_ROOT}/scripts/b.sh.\n";

    #[test]
    fn two_occurrences_are_rewritten_with_one_preamble_after_frontmatter() {
        let out = rewrite(SKILL, 2);
        assert_eq!(
            out,
            "---\nname: demo\ndescription: x\n---\n<plugin-root> is the directory two levels above this SKILL.md.\n\nRun <plugin-root>/scripts/a.sh and <plugin-root>/scripts/b.sh.\n"
        );
        assert_eq!(out.matches("is the directory").count(), 1);
        assert!(!out.contains("${CLAUDE_PLUGIN_ROOT}"));
    }

    #[test]
    fn text_without_occurrences_is_byte_identical() {
        let plain = "---\nname: demo\n---\n\nNo plugin root here.\r\n";
        assert_eq!(rewrite(plain, 2), plain);
        assert_eq!(rewrite("", 2), "");
    }

    #[test]
    fn preamble_reflects_depth() {
        let out = rewrite("---\nname: a\n---\n${CLAUDE_PLUGIN_ROOT}/x\n", 3);
        assert!(out.contains("<plugin-root> is the directory three levels above this SKILL.md.\n"));
    }

    #[test]
    fn missing_frontmatter_puts_preamble_first() {
        let out = rewrite("Use ${CLAUDE_PLUGIN_ROOT}/x\n", 2);
        assert_eq!(
            out,
            "<plugin-root> is the directory two levels above this SKILL.md.\nUse <plugin-root>/x\n"
        );
    }
}
