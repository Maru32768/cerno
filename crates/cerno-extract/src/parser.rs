use cerno_kernel::primitives::{Digest256, RepoRelPath, normalize_newlines_lf};
use cerno_kernel::tally::CommentTally;
use tree_sitter::{Node, Parser, TreeCursor};

use crate::prefilter::classify_deterministic_exclude;
use crate::{
    CommentSubject, ExtractError, FileExtraction, Language, MAX_AST_DEPTH, SubjectKind, TextSpan,
};

#[derive(Clone, Debug)]
struct RawComment<'tree> {
    start_byte: usize,
    end_byte: usize,
    start_line: u32,
    end_line: u32,
    is_doc: bool,
    is_inner_doc: bool,
    line_prefix: Option<&'static str>,
    is_dynamic_doc: bool,
    parent_id: usize,
    node: Node<'tree>,
}

#[derive(Copy, Clone, Debug)]
struct ByteRange {
    start: usize,
    end: usize,
}

fn overlaps_any(start: usize, end: usize, ranges: &[ByteRange]) -> bool {
    ranges.iter().any(|r| start < r.end && r.start < end)
}

fn span_from_bytes(bytes: &[u8], start_byte: usize, end_byte: usize, start_line: u32) -> TextSpan {
    let clamped_end = end_byte.max(start_byte);
    let end_line = compute_end_line(bytes, start_byte, clamped_end, start_line);
    TextSpan {
        start_byte,
        end_byte: clamped_end,
        start_line,
        end_line,
    }
}

fn node_span(node: Node<'_>, trimmed_end_byte: usize, bytes: &[u8]) -> TextSpan {
    let start_line = u32::try_from(node.start_position().row).unwrap_or(u32::MAX) + 1;
    span_from_bytes(bytes, node.start_byte(), trimmed_end_byte, start_line)
}

fn compute_end_line(bytes: &[u8], start_byte: usize, end_byte: usize, start_line: u32) -> u32 {
    let slice = bytes.get(start_byte..end_byte).unwrap_or(&[]);
    let newlines = slice.iter().filter(|&&b| b == b'\n').count();
    start_line.saturating_add(u32::try_from(newlines).unwrap_or(u32::MAX))
}

/// Strips trailing `\r`/`\n` that `tree-sitter-rust` includes inside `line_comment` nodes.
fn trim_trailing_newline_end(bytes: &[u8], start: usize, mut end: usize) -> usize {
    while end > start {
        match bytes.get(end - 1) {
            Some(b'\n' | b'\r') => end -= 1,
            _ => break,
        }
    }
    end
}

fn classify_rust_line_prefix(text: &str) -> (&'static str, bool, bool) {
    if text.starts_with("////") {
        // `////` is a regular line comment in Rust, not a doc comment.
        ("//", false, false)
    } else if text.starts_with("///") {
        ("///", true, false)
    } else if text.starts_with("//!") {
        ("//!", true, true)
    } else {
        ("//", false, false)
    }
}

fn classify_rust_block_doc(text: &str) -> (bool, bool) {
    if text.starts_with("/***") || text == "/**/" {
        (false, false)
    } else if text.starts_with("/**") {
        (true, false)
    } else if text.starts_with("/*!") {
        (true, true)
    } else {
        (false, false)
    }
}

/// Detects Rust `#[doc = "..."]` / `#![doc = "..."]` literal doc attributes vs dynamic `#[doc = include_str!(...)]`.
fn inspect_rust_doc_attribute(node: Node<'_>, bytes: &[u8]) -> Option<(bool, bool)> {
    let kind = node.kind();
    let is_inner = match kind {
        "attribute_item" => false,
        "inner_attribute_item" => true,
        _ => return None,
    };
    let text = node.utf8_text(bytes).ok()?.trim();
    let inner = text
        .strip_prefix("#![")
        .or_else(|| text.strip_prefix("#["))?
        .strip_suffix(']')?
        .trim();
    let rest = inner.strip_prefix("doc")?.trim();
    let rhs = rest.strip_prefix('=')?.trim();
    let is_literal = rhs.starts_with('"') || rhs.starts_with("r\"") || rhs.starts_with("r#");
    Some((is_inner, !is_literal))
}

/// Iterative CST walk using `TreeCursor` with explicit depth cap (zero recursion stack overflow).
/// Retains `Node<'tree>` handles directly so anchor association runs in O(N) total time.
fn collect_raw_comments_and_errors<'tree>(
    root: Node<'tree>,
    bytes: &[u8],
    lang: Language,
) -> Result<(Vec<RawComment<'tree>>, Vec<ByteRange>), ExtractError> {
    let mut comments = Vec::new();
    let mut errors = Vec::new();
    let mut cursor: TreeCursor<'tree> = root.walk();
    let mut depth: usize = 0;

    loop {
        let node = cursor.node();
        if depth > MAX_AST_DEPTH {
            return Err(ExtractError::TooDeep {
                max_depth: MAX_AST_DEPTH,
            });
        }

        if node.is_error() || node.is_missing() {
            errors.push(ByteRange {
                start: node.start_byte(),
                end: node.end_byte().max(node.start_byte() + 1),
            });
        }

        match lang {
            Language::Rust => {
                let kind = node.kind();
                if kind == "line_comment" {
                    let end = trim_trailing_newline_end(bytes, node.start_byte(), node.end_byte());
                    let text =
                        std::str::from_utf8(bytes.get(node.start_byte()..end).unwrap_or(&[]))
                            .unwrap_or("");
                    let (prefix, is_doc, is_inner_doc) = classify_rust_line_prefix(text);
                    let span = node_span(node, end, bytes);
                    comments.push(RawComment {
                        start_byte: span.start_byte,
                        end_byte: span.end_byte,
                        start_line: span.start_line,
                        end_line: span.end_line,
                        is_doc,
                        is_inner_doc,
                        line_prefix: Some(prefix),
                        is_dynamic_doc: false,
                        parent_id: node.parent().map_or(0, |p| p.id()),
                        node,
                    });
                } else if kind == "block_comment" {
                    let text = node.utf8_text(bytes).unwrap_or("");
                    let (is_doc, is_inner_doc) = classify_rust_block_doc(text);
                    let span = node_span(node, node.end_byte(), bytes);
                    comments.push(RawComment {
                        start_byte: span.start_byte,
                        end_byte: span.end_byte,
                        start_line: span.start_line,
                        end_line: span.end_line,
                        is_doc,
                        is_inner_doc,
                        line_prefix: None,
                        is_dynamic_doc: false,
                        parent_id: node.parent().map_or(0, |p| p.id()),
                        node,
                    });
                } else if let Some((is_inner_doc, is_dynamic_doc)) =
                    inspect_rust_doc_attribute(node, bytes)
                {
                    let span = node_span(node, node.end_byte(), bytes);
                    comments.push(RawComment {
                        start_byte: span.start_byte,
                        end_byte: span.end_byte,
                        start_line: span.start_line,
                        end_line: span.end_line,
                        is_doc: true,
                        is_inner_doc,
                        line_prefix: None,
                        is_dynamic_doc,
                        parent_id: node.parent().map_or(0, |p| p.id()),
                        node,
                    });
                }
            }
            Language::TypeScript | Language::Tsx => {
                if node.kind() == "comment" {
                    let end = trim_trailing_newline_end(bytes, node.start_byte(), node.end_byte());
                    let text =
                        std::str::from_utf8(bytes.get(node.start_byte()..end).unwrap_or(&[]))
                            .unwrap_or("");
                    let is_line = text.starts_with("//");
                    let is_doc = !is_line && text.starts_with("/**") && text != "/**/";
                    let span = node_span(node, end, bytes);
                    comments.push(RawComment {
                        start_byte: span.start_byte,
                        end_byte: span.end_byte,
                        start_line: span.start_line,
                        end_line: span.end_line,
                        is_doc,
                        is_inner_doc: false,
                        line_prefix: is_line.then_some("//"),
                        is_dynamic_doc: false,
                        parent_id: node.parent().map_or(0, |p| p.id()),
                        node,
                    });
                }
            }
        }

        if cursor.goto_first_child() {
            depth += 1;
            continue;
        }
        while !cursor.goto_next_sibling() {
            if !cursor.goto_parent() {
                return Ok((comments, errors));
            }
            depth = depth.saturating_sub(1);
        }
    }
}

#[derive(Clone, Debug)]
struct MergedComment<'tree> {
    span: TextSpan,
    is_doc: bool,
    is_inner_doc: bool,
    is_dynamic_doc: bool,
    first_node: Node<'tree>,
    last_node: Node<'tree>,
}

/// Merges consecutive same-prefix line comments on adjacent lines within the same CST parent.
/// Deterministic excluded lines (license headers, directives, dividers) are never merged with
/// adjacent comments so a directive line cannot swallow a real semantic comment on the next line.
fn merge_adjacent_line_comments<'tree>(
    raws: &[RawComment<'tree>],
    bytes: &[u8],
) -> Vec<MergedComment<'tree>> {
    let mut merged: Vec<MergedComment<'tree>> = Vec::new();
    let mut last_prefix: Option<&'static str> = None;
    let mut last_parent: usize = 0;
    let mut last_excluded = false;

    for r in raws {
        let cur_text =
            std::str::from_utf8(bytes.get(r.start_byte..r.end_byte).unwrap_or(&[])).unwrap_or("");
        let cur_excluded = classify_deterministic_exclude(cur_text, r.start_line).is_some();

        let can_merge = if let (Some(prev), Some(p_pref), Some(cur_pref)) =
            (merged.last(), last_prefix, r.line_prefix)
        {
            !last_excluded
                && !cur_excluded
                && p_pref == cur_pref
                && last_parent == r.parent_id
                && r.start_line == prev.span.end_line.saturating_add(1)
                && bytes
                    .get(prev.span.end_byte..r.start_byte)
                    .is_some_and(|gap| gap.iter().all(|b| b.is_ascii_whitespace()))
        } else {
            false
        };

        if can_merge {
            if let Some(prev) = merged.last_mut() {
                prev.span.end_byte = r.end_byte;
                prev.span.end_line = r.end_line;
                prev.last_node = r.node;
            }
        } else {
            merged.push(MergedComment {
                span: TextSpan {
                    start_byte: r.start_byte,
                    end_byte: r.end_byte,
                    start_line: r.start_line,
                    end_line: r.end_line,
                },
                is_doc: r.is_doc,
                is_inner_doc: r.is_inner_doc,
                is_dynamic_doc: r.is_dynamic_doc,
                first_node: r.node,
                last_node: r.node,
            });
            last_prefix = r.line_prefix;
            last_parent = r.parent_id;
            last_excluded = cur_excluded;
        }
    }

    merged
}

fn is_attribute_or_decorator(node: Node<'_>, lang: Language) -> bool {
    match lang {
        Language::Rust => node.kind() == "attribute_item",
        Language::TypeScript | Language::Tsx => node.kind() == "decorator",
    }
}

fn is_skippable_between_comment_and_anchor(node: Node<'_>, lang: Language) -> bool {
    let kind = node.kind();
    match lang {
        Language::Rust => {
            matches!(kind, "attribute_item" | "line_comment" | "block_comment")
        }
        Language::TypeScript | Language::Tsx => {
            matches!(kind, "decorator" | "comment")
        }
    }
}

fn has_blank_line_between(bytes: &[u8], from: usize, to: usize) -> bool {
    let Some(gap) = bytes.get(from..to) else {
        return false;
    };
    let newline_count = gap.iter().filter(|&&b| b == b'\n').count();
    newline_count >= 2
}

struct AnchorMatch<'tree> {
    node: Node<'tree>,
    /// Earliest byte of intervening attributes/decorators attached after the comment (or `node.start_byte()`).
    span_start_byte: usize,
    span_start_line: u32,
}

/// Finds the code node a comment describes:
/// 1. Inner doc comments (`//!` / `/*!` / `#![doc = "..."]`) anchor to their enclosing parent block/module.
/// 2. Trailing same-line comments anchor to the preceding sibling on that line.
/// 3. Leading comments walk transparently across attributes/decorators/intervening doc comments
///    to attach to the following declaration/statement, retaining intervening attributes in the anchor span.
fn find_anchor_node<'tree>(
    merged: &MergedComment<'tree>,
    bytes: &[u8],
    lang: Language,
) -> Option<AnchorMatch<'tree>> {
    if merged.is_inner_doc {
        let parent = merged.first_node.parent()?;
        let start_line = u32::try_from(parent.start_position().row).unwrap_or(u32::MAX) + 1;
        return Some(AnchorMatch {
            node: parent,
            span_start_byte: parent.start_byte(),
            span_start_line: start_line,
        });
    }

    // Check trailing same-line comment (non-doc comment on the same line as a preceding sibling).
    if !merged.is_doc
        && let Some(prev) = merged.first_node.prev_sibling()
    {
        let prev_end_line = u32::try_from(prev.end_position().row).unwrap_or(u32::MAX) + 1;
        if prev_end_line == merged.span.start_line
            && !is_skippable_between_comment_and_anchor(prev, lang)
        {
            let start_line = u32::try_from(prev.start_position().row).unwrap_or(u32::MAX) + 1;
            return Some(AnchorMatch {
                node: prev,
                span_start_byte: prev.start_byte(),
                span_start_line: start_line,
            });
        }
    }

    // Walk forward transparently across intervening attributes/decorators/comments.
    let mut cur = merged.last_node.next_sibling();
    let mut prev_end_byte = merged.span.end_byte;
    let mut first_attr: Option<(usize, u32)> = None;
    while let Some(sib) = cur {
        if !merged.is_doc && has_blank_line_between(bytes, prev_end_byte, sib.start_byte()) {
            return None;
        }
        if is_skippable_between_comment_and_anchor(sib, lang) {
            if is_attribute_or_decorator(sib, lang) && first_attr.is_none() {
                let line = u32::try_from(sib.start_position().row).unwrap_or(u32::MAX) + 1;
                first_attr = Some((sib.start_byte(), line));
            }
            prev_end_byte = sib.end_byte();
            cur = sib.next_sibling();
            continue;
        }
        let (span_start_byte, span_start_line) = first_attr.unwrap_or_else(|| {
            let line = u32::try_from(sib.start_position().row).unwrap_or(u32::MAX) + 1;
            (sib.start_byte(), line)
        });
        return Some(AnchorMatch {
            node: sib,
            span_start_byte,
            span_start_line,
        });
    }

    None
}

/// Collects leading attributes/decorators attached directly before the anchor's sibling chain
/// (including attributes placed above the comment itself, e.g. `#[repr(packed)]\n/// doc\nstruct S;`).
fn preceding_attached_attributes<'a>(
    first_comment_node: Node<'_>,
    bytes: &'a [u8],
    lang: Language,
) -> Vec<&'a [u8]> {
    let mut attrs = Vec::new();
    let mut cur = first_comment_node.prev_sibling();
    let mut next_start = first_comment_node.start_byte();
    while let Some(sib) = cur {
        if has_blank_line_between(bytes, sib.end_byte(), next_start) {
            break;
        }
        if is_attribute_or_decorator(sib, lang) {
            if let Some(slice) = bytes.get(sib.start_byte()..sib.end_byte()) {
                attrs.push(slice);
            }
            next_start = sib.start_byte();
            cur = sib.prev_sibling();
            continue;
        }
        if is_skippable_between_comment_and_anchor(sib, lang) {
            next_start = sib.start_byte();
            cur = sib.prev_sibling();
            continue;
        }
        break;
    }
    attrs.reverse();
    attrs
}

/// Extracts a stable symbol name (including enclosing `impl`/class/function qualification when present)
/// for unambiguous before/after pairing. Statement-level anchors inherit their enclosing item name.
fn extract_symbol_name(node: Node<'_>, bytes: &[u8], lang: Language) -> Option<String> {
    let target = unwrap_ts_export(node, lang);
    if let Some(own_name) = direct_declaration_name(target, bytes, lang) {
        return if let Some(container) = find_enclosing_container_name(node, bytes, lang) {
            Some(format!("{container}::{own_name}"))
        } else {
            Some(own_name)
        };
    }
    find_enclosing_container_name(node, bytes, lang)
}

fn unwrap_ts_export<'a>(node: Node<'a>, lang: Language) -> Node<'a> {
    if matches!(lang, Language::TypeScript | Language::Tsx) && node.kind() == "export_statement" {
        if let Some(decl) = node.child_by_field_name("declaration") {
            return decl;
        }
        if let Some(val) = node.child_by_field_name("value") {
            return val;
        }
    }
    node
}

fn direct_declaration_name(node: Node<'_>, bytes: &[u8], lang: Language) -> Option<String> {
    if let Some(name_node) = node.child_by_field_name("name") {
        let name = name_node.utf8_text(bytes).ok()?.trim();
        if !name.is_empty() {
            return Some(name.to_string());
        }
    }
    match lang {
        Language::Rust => {
            if node.kind() == "impl_item" {
                let ty = node
                    .child_by_field_name("type")?
                    .utf8_text(bytes)
                    .ok()?
                    .trim();
                if !ty.is_empty() {
                    return Some(format!("impl<{ty}>"));
                }
            }
            None
        }
        Language::TypeScript | Language::Tsx => {
            if matches!(node.kind(), "lexical_declaration" | "variable_declaration") {
                let mut cursor = node.walk();
                for child in node.named_children(&mut cursor) {
                    if child.kind() == "variable_declarator"
                        && let Some(n) = child.child_by_field_name("name")
                        && let Ok(t) = n.utf8_text(bytes)
                    {
                        return Some(t.trim().to_string());
                    }
                }
            }
            None
        }
    }
}

fn find_enclosing_container_name(node: Node<'_>, bytes: &[u8], lang: Language) -> Option<String> {
    let mut cur = node.parent();
    while let Some(parent) = cur {
        match lang {
            Language::Rust => {
                if parent.kind() == "impl_item"
                    && let Some(ty) = parent.child_by_field_name("type")
                    && let Ok(t) = ty.utf8_text(bytes)
                {
                    return Some(t.trim().to_string());
                }
                if matches!(parent.kind(), "function_item" | "trait_item" | "mod_item")
                    && let Some(n) = parent.child_by_field_name("name")
                    && let Ok(t) = n.utf8_text(bytes)
                {
                    return Some(t.trim().to_string());
                }
            }
            Language::TypeScript | Language::Tsx => {
                if matches!(
                    parent.kind(),
                    "function_declaration"
                        | "method_definition"
                        | "class_declaration"
                        | "abstract_class_declaration"
                        | "interface_declaration"
                ) && let Some(n) = parent.child_by_field_name("name")
                    && let Ok(t) = n.utf8_text(bytes)
                {
                    return Some(t.trim().to_string());
                }
            }
        }
        cur = parent.parent();
    }
    None
}

/// Finds the enclosing function/class/impl item for L1Enclosing context digest, including any
/// leading sibling attributes/decorators directly attached to that item.
fn enclosing_context_bytes<'a>(
    anchor: Node<'a>,
    anchor_span_start: usize,
    bytes: &'a [u8],
    lang: Language,
) -> &'a [u8] {
    let mut cur = Some(anchor);
    while let Some(n) = cur {
        let is_enclosing = match lang {
            Language::Rust => matches!(
                n.kind(),
                "function_item"
                    | "struct_item"
                    | "enum_item"
                    | "trait_item"
                    | "impl_item"
                    | "mod_item"
            ),
            Language::TypeScript | Language::Tsx => matches!(
                n.kind(),
                "function_declaration"
                    | "method_definition"
                    | "class_declaration"
                    | "interface_declaration"
                    | "export_statement"
            ),
        };
        if is_enclosing {
            let start = if n.id() == anchor.id() {
                anchor_span_start.min(n.start_byte())
            } else {
                n.start_byte()
            };
            return bytes.get(start..n.end_byte()).unwrap_or(&[]);
        }
        cur = n.parent();
    }
    bytes
        .get(anchor_span_start.min(anchor.start_byte())..anchor.end_byte())
        .unwrap_or(&[])
}

pub fn parse_and_extract(
    path: &RepoRelPath,
    bytes: &[u8],
    lang: Language,
) -> Result<FileExtraction, ExtractError> {
    let source = std::str::from_utf8(bytes).map_err(|_| ExtractError::InvalidUtf8)?;
    let normalized = normalize_newlines_lf(source);
    let norm_bytes = normalized.as_bytes();

    let mut parser = Parser::new();
    match lang {
        Language::Rust => {
            #[cfg(feature = "lang-rust")]
            parser
                .set_language(&tree_sitter_rust::LANGUAGE.into())
                .map_err(|_| ExtractError::GrammarUnavailable(lang))?;
            #[cfg(not(feature = "lang-rust"))]
            return Err(ExtractError::GrammarUnavailable(lang));
        }
        Language::TypeScript => {
            #[cfg(feature = "lang-typescript")]
            parser
                .set_language(&tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into())
                .map_err(|_| ExtractError::GrammarUnavailable(lang))?;
            #[cfg(not(feature = "lang-typescript"))]
            return Err(ExtractError::GrammarUnavailable(lang));
        }
        Language::Tsx => {
            #[cfg(feature = "lang-typescript")]
            parser
                .set_language(&tree_sitter_typescript::LANGUAGE_TSX.into())
                .map_err(|_| ExtractError::GrammarUnavailable(lang))?;
            #[cfg(not(feature = "lang-typescript"))]
            return Err(ExtractError::GrammarUnavailable(lang));
        }
    }

    // Use `parse(&[u8], None)` strictly without Rust callbacks across FFI (avoids abort on panic).
    let tree = parser
        .parse(norm_bytes, None)
        .ok_or(ExtractError::ParseFailed)?;
    let root = tree.root_node();
    let has_syntax_errors = root.has_error();

    let (raw_comments, error_ranges) = collect_raw_comments_and_errors(root, norm_bytes, lang)?;
    let merged = merge_adjacent_line_comments(&raw_comments, norm_bytes);

    let mut tally = CommentTally::empty();
    let mut subjects = Vec::new();
    let mut unparseable_spans = Vec::new();

    for m in &merged {
        tally.enumerated += 1;
        let comment_text = normalized
            .get(m.span.start_byte..m.span.end_byte)
            .unwrap_or("")
            .to_string();

        if let Some(reason) = classify_deterministic_exclude(&comment_text, m.span.start_line) {
            *tally.excluded.entry(reason).or_insert(0) += 1;
            continue;
        }

        if m.is_dynamic_doc || overlaps_any(m.span.start_byte, m.span.end_byte, &error_ranges) {
            tally.unbound += 1;
            unparseable_spans.push(m.span);
            continue;
        }

        let Some(anchor_match) = find_anchor_node(m, norm_bytes, lang) else {
            tally.unbound += 1;
            continue;
        };

        let anchor = anchor_match.node;
        if overlaps_any(
            anchor_match.span_start_byte,
            anchor.end_byte(),
            &error_ranges,
        ) {
            tally.unbound += 1;
            unparseable_spans.push(m.span);
            continue;
        }

        let anchor_span = span_from_bytes(
            norm_bytes,
            anchor_match.span_start_byte,
            anchor.end_byte(),
            anchor_match.span_start_line,
        );
        let anchor_text = normalized
            .get(anchor_span.start_byte..anchor_span.end_byte)
            .unwrap_or("")
            .to_string();
        let owner_symbol = extract_symbol_name(anchor, norm_bytes, lang);
        let ctx_bytes =
            enclosing_context_bytes(anchor, anchor_match.span_start_byte, norm_bytes, lang);
        let leading_attrs = if m.is_inner_doc {
            Vec::new()
        } else {
            preceding_attached_attributes(m.first_node, norm_bytes, lang)
        };
        let mut ctx_parts: Vec<&[u8]> = Vec::with_capacity(leading_attrs.len() + 1);
        ctx_parts.extend(leading_attrs);
        ctx_parts.push(ctx_bytes);
        let context_digest = Digest256::from_parts("cerno.ctx.l1.v1", &ctx_parts);

        tally.selected += 1;
        subjects.push(CommentSubject {
            kind: SubjectKind::Comment { is_doc: m.is_doc },
            path: path.clone(),
            owner_symbol,
            comment_span: m.span,
            anchor_span: Some(anchor_span),
            normalized_comment: comment_text,
            normalized_anchor: anchor_text,
            context_digest,
        });
    }

    Ok(FileExtraction {
        language: lang,
        has_syntax_errors,
        tally,
        subjects,
        unparseable_spans,
    })
}
