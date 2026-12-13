use std::fs;
use std::path::Path;

#[derive(Debug, PartialEq, Eq)]
struct DocShape {
    heading_levels: Vec<usize>,
    fence_langs: Vec<String>,
    table_cols: Vec<usize>,
    link_targets: Vec<String>,
}

fn parse_shape(markdown: &str) -> DocShape {
    let mut heading_levels = Vec::new();
    let mut fence_langs = Vec::new();
    let mut table_cols = Vec::new();
    let mut link_targets = Vec::new();

    let mut in_fence = false;
    let mut in_table = false;

    for raw_line in markdown.lines() {
        let line = raw_line.trim();
        if let Some(rest) = line.strip_prefix("```") {
            if !in_fence {
                fence_langs.push(rest.trim().to_string());
                in_fence = true;
            } else {
                in_fence = false;
            }
            in_table = false;
            continue;
        }
        if in_fence {
            continue;
        }

        if line.starts_with('#') {
            let level = line.bytes().take_while(|&b| b == b'#').count();
            if line.as_bytes().get(level) == Some(&b' ') {
                heading_levels.push(level);
            }
        }

        if line.starts_with('|') && line.ends_with('|') {
            if !in_table {
                let cols = line.split('|').count().saturating_sub(2);
                table_cols.push(cols);
                in_table = true;
            }
        } else {
            in_table = false;
        }

        // Extract Markdown link targets `[label](target)`.
        let mut cursor = line;
        while let Some(open) = cursor.find("](") {
            let after = &cursor[open + 2..];
            if let Some(close) = after.find(')') {
                let target = after[..close].trim();
                let normalized = match target {
                    "README.md" | "README.ja.md" => "<PEER_README>",
                    other => other,
                };
                link_targets.push(normalized.to_string());
                cursor = &after[close + 1..];
            } else {
                break;
            }
        }
    }

    DocShape {
        heading_levels,
        fence_langs,
        table_cols,
        link_targets,
    }
}

#[test]
fn readme_en_and_ja_preserve_exact_structural_parity_and_avoid_glossary_banned_terms() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join("..");
    let en = fs::read_to_string(root.join("README.md")).expect("read README.md");
    let ja = fs::read_to_string(root.join("README.ja.md")).expect("read README.ja.md");

    let en_shape = parse_shape(&en);
    let ja_shape = parse_shape(&ja);

    assert_eq!(
        en_shape.heading_levels, ja_shape.heading_levels,
        "README.md and README.ja.md heading structure diverged"
    );
    assert_eq!(
        en_shape.fence_langs, ja_shape.fence_langs,
        "README.md and README.ja.md code block structure diverged"
    );
    assert_eq!(
        en_shape.table_cols, ja_shape.table_cols,
        "README.md and README.ja.md table structure diverged"
    );
    assert_eq!(
        en_shape.link_targets, ja_shape.link_targets,
        "README.md and README.ja.md link targets diverged"
    );

    // Enforce GLOSSARY.md `_Avoid_` vocabulary on both user-facing READMEs.
    for (name, body) in [("README.md", &en), ("README.ja.md", &ja)] {
        assert!(
            !body.contains("cerno-core"),
            "{name} must not mention avoided crate name 'cerno-core'"
        );
        assert!(
            !body.contains("Verdict"),
            "{name} must not use avoided term 'Verdict'"
        );
        for token in body.split(|c: char| !c.is_ascii_alphanumeric() && c != '_') {
            assert!(
                token != "KILL" && token != "KEEP",
                "{name} must not use avoided judgment label '{token}'"
            );
        }
    }
}
