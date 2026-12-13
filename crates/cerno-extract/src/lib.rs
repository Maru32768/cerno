use std::collections::BTreeMap;

use cerno_kernel::primitives::{Digest256, RepoRelPath, normalize_newlines_lf};
use serde::{Deserialize, Serialize};

/// Closed enum of extraction subject kinds (expanded at compile time in future slices).
#[derive(Copy, Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum SubjectKind {
    Comment { is_doc: bool },
}

/// Byte and line span within a normalized source file (used for reporting, never for cache identity).
#[derive(Copy, Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct TextSpan {
    pub start_byte: usize,
    pub end_byte: usize,
    pub start_line: u32,
    pub end_line: u32,
}

/// Extracted comment paired with its associated code anchor and declared context digest.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommentSubject {
    pub kind: SubjectKind,
    pub path: RepoRelPath,
    pub owner_symbol: Option<String>,
    pub comment_span: TextSpan,
    pub anchor_span: Option<TextSpan>,
    pub normalized_comment: String,
    pub normalized_anchor: String,
    pub context_digest: Digest256,
}

impl CommentSubject {
    /// Content-based identity independent of line numbers so pure line shifts do not trigger re-evaluation.
    pub fn content_digest(&self) -> Digest256 {
        let comment = normalize_newlines_lf(&self.normalized_comment);
        let anchor = normalize_newlines_lf(&self.normalized_anchor);
        Digest256::from_parts(
            "cerno.subject.v1",
            &[
                comment.as_bytes(),
                anchor.as_bytes(),
                self.context_digest.as_bytes(),
            ],
        )
    }

    /// Matching key for unambiguous before/after pairing within the same file.
    fn match_key(&self) -> (&str, Option<&str>, bool) {
        let is_doc = match self.kind {
            SubjectKind::Comment { is_doc } => is_doc,
        };
        (self.path.as_str(), self.owner_symbol.as_deref(), is_doc)
    }
}

/// Result of before/after AST subject comparison.
/// Only unambiguous 1-to-1 pairs with identical comment, anchor, and context digests are excluded;
/// any edit, pure deletion under a comment, addition, or ambiguity is conservatively selected.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiffSelection {
    pub unchanged: Vec<CommentSubject>,
    pub selected: Vec<CommentSubject>,
}

pub fn select_changed_subjects(
    before: &[CommentSubject],
    after: &[CommentSubject],
) -> DiffSelection {
    let mut before_by_key: BTreeMap<(&str, Option<&str>, bool), Vec<Digest256>> = BTreeMap::new();
    for s in before {
        before_by_key
            .entry(s.match_key())
            .or_default()
            .push(s.content_digest());
    }

    let mut after_counts: BTreeMap<(&str, Option<&str>, bool), usize> = BTreeMap::new();
    for s in after {
        *after_counts.entry(s.match_key()).or_insert(0) += 1;
    }

    let mut unchanged = Vec::new();
    let mut selected = Vec::new();

    for s in after {
        let key = s.match_key();
        let after_unique = after_counts.get(&key).copied().unwrap_or(0) == 1;
        let is_exact_unchanged = if after_unique && s.owner_symbol.is_some() {
            before_by_key
                .get(&key)
                .is_some_and(|digests| digests.len() == 1 && digests[0] == s.content_digest())
        } else {
            false
        };

        if is_exact_unchanged {
            unchanged.push(s.clone());
        } else {
            selected.push(s.clone());
        }
    }

    DiffSelection {
        unchanged,
        selected,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_subject(sym: &str, comment: &str, anchor: &str, line: u32) -> CommentSubject {
        let ctx = Digest256::from_parts("ctx", &[anchor.as_bytes()]);
        CommentSubject {
            kind: SubjectKind::Comment { is_doc: true },
            path: RepoRelPath::try_new("src/lib.rs").unwrap(),
            owner_symbol: Some(sym.into()),
            comment_span: TextSpan {
                start_byte: 0,
                end_byte: comment.len(),
                start_line: line,
                end_line: line,
            },
            anchor_span: Some(TextSpan {
                start_byte: comment.len(),
                end_byte: comment.len() + anchor.len(),
                start_line: line + 1,
                end_line: line + 3,
            }),
            normalized_comment: comment.into(),
            normalized_anchor: anchor.into(),
            context_digest: ctx,
        }
    }

    #[test]
    fn line_shift_only_is_excluded_while_comment_edit_and_pure_code_deletion_are_selected() {
        let before = vec![
            mk_subject("fn_a", "/// retries 3 times", "fn fn_a() { retry(3); }", 10),
            mk_subject(
                "fn_b",
                "/// returns sum",
                "fn fn_b(x: i32) -> i32 { x }",
                20,
            ),
            mk_subject("fn_c", "/// old doc", "fn fn_c() {}", 30),
        ];
        let after = vec![
            // Pure deletion inside fn_a (retry removed) -> selected (closes jev-lint L2)
            mk_subject("fn_a", "/// retries 3 times", "fn fn_a() {}", 10),
            // Shifted down 50 lines with identical content -> excluded
            mk_subject(
                "fn_b",
                "/// returns sum",
                "fn fn_b(x: i32) -> i32 { x }",
                70,
            ),
            // Comment-only edit -> selected (closes jev-lint L1)
            mk_subject("fn_c", "/// new doc", "fn fn_c() {}", 80),
        ];

        let diff = select_changed_subjects(&before, &after);
        assert_eq!(diff.unchanged.len(), 1);
        assert_eq!(diff.unchanged[0].owner_symbol.as_deref(), Some("fn_b"));
        assert_eq!(diff.selected.len(), 2);
        assert_eq!(diff.selected[0].owner_symbol.as_deref(), Some("fn_a"));
        assert_eq!(diff.selected[1].owner_symbol.as_deref(), Some("fn_c"));
    }
}
