mod parser;
mod prefilter;

use std::collections::BTreeMap;

use cerno_kernel::primitives::{Digest256, RepoRelPath, normalize_newlines_lf};
use cerno_kernel::tally::CommentTally;
use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Hard AST traversal depth cap to prevent stack overflow on hostile/deeply nested input.
pub const MAX_AST_DEPTH: usize = 256;

/// Supported MVP extraction languages (Rust and TypeScript/TSX).
#[derive(Copy, Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum Language {
    Rust,
    TypeScript,
    Tsx,
}

pub fn detect_language(path: &RepoRelPath) -> Option<Language> {
    let lower = path.as_str().to_ascii_lowercase();
    if lower.ends_with(".rs") {
        Some(Language::Rust)
    } else if lower.ends_with(".tsx") {
        Some(Language::Tsx)
    } else if lower.ends_with(".ts") || lower.ends_with(".mts") || lower.ends_with(".cts") {
        Some(Language::TypeScript)
    } else {
        None
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Error)]
pub enum ExtractError {
    #[error("input bytes are not valid UTF-8")]
    InvalidUtf8,
    #[error("AST nesting depth exceeded maximum {max_depth}")]
    TooDeep { max_depth: usize },
    #[error("grammar for {0:?} is not compiled into this binary")]
    GrammarUnavailable(Language),
    #[error("tree-sitter failed to produce a syntax tree")]
    ParseFailed,
}

/// Closed enum of extraction subject kinds (expanded at compile time in future slices).
#[derive(Copy, Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum SubjectKind {
    Comment { is_doc: bool },
}

/// Byte and 1-based line span within a LF-normalized source file.
#[derive(Copy, Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct TextSpan {
    pub start_byte: usize,
    pub end_byte: usize,
    pub start_line: u32,
    pub end_line: u32,
}

/// Extracted comment paired with its associated code anchor and declared L1 context digest.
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

    fn match_key(&self) -> (&str, Option<&str>, bool) {
        let is_doc = match self.kind {
            SubjectKind::Comment { is_doc } => is_doc,
        };
        (self.path.as_str(), self.owner_symbol.as_deref(), is_doc)
    }
}

/// Full extraction result for a single file, including closed-world `CommentTally`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileExtraction {
    pub language: Language,
    pub has_syntax_errors: bool,
    pub tally: CommentTally,
    pub subjects: Vec<CommentSubject>,
    pub unparseable_spans: Vec<TextSpan>,
}

/// Pure function extracting all comment subjects and accounting counts from source bytes.
pub fn extract_file(
    path: &RepoRelPath,
    bytes: &[u8],
    lang: Language,
) -> Result<FileExtraction, ExtractError> {
    parser::parse_and_extract(path, bytes, lang)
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
    use cerno_kernel::tally::ExcludeReason;

    #[test]
    fn rust_attribute_transparent_doc_and_string_non_comments() {
        let src = r##"// SPDX-License-Identifier: MIT
// ================
/// Retries 3 times on failure.
/// Second line of doc.
#[inline]
#[must_use]
pub fn run_job() -> i32 {
    let s = "not a // comment or /* block */";
    let r = r#"also // not a comment"#;
    let _ = (s, r);
    42
}

#[doc = "Literal doc attribute."]
pub struct Config;
"##;
        let path = RepoRelPath::try_new("src/job.rs").unwrap();
        let ext = extract_file(&path, src.as_bytes(), Language::Rust).unwrap();
        assert_eq!(ext.tally.verify_identity(), Ok(()));
        assert!(!ext.has_syntax_errors);
        assert_eq!(
            ext.tally.excluded.get(&ExcludeReason::LicenseHeader),
            Some(&1)
        );
        assert_eq!(
            ext.tally.excluded.get(&ExcludeReason::EmptyOrDivider),
            Some(&1)
        );
        assert_eq!(ext.subjects.len(), 2);

        // Closes jev-lint L3: doc comment across #[inline] #[must_use] binds to `run_job`.
        assert_eq!(ext.subjects[0].owner_symbol.as_deref(), Some("run_job"));
        assert!(
            ext.subjects[0]
                .normalized_comment
                .contains("Second line of doc.")
        );
        assert!(ext.subjects[0].normalized_anchor.contains("pub fn run_job"));

        // Literal #[doc = "..."] binds to `Config`.
        assert_eq!(ext.subjects[1].owner_symbol.as_deref(), Some("Config"));
    }

    #[test]
    fn rust_before_after_closes_l1_l2_and_ignores_line_shifts() {
        let before_src = r#"/// Retries 3 times.
#[inline]
pub fn fn_a() {
    retry(3);
}

/// Returns input unchanged.
pub fn fn_b(x: i32) -> i32 {
    x
}

/// Old description.
pub fn fn_c() {}
"#;
        let after_src = r#"/// Retries 3 times.
#[inline]
pub fn fn_a() {
}





/// Returns input unchanged.
pub fn fn_b(x: i32) -> i32 {
    x
}

/// Updated description.
pub fn fn_c() {}
"#;
        let path = RepoRelPath::try_new("src/lib.rs").unwrap();
        let before = extract_file(&path, before_src.as_bytes(), Language::Rust).unwrap();
        let after = extract_file(&path, after_src.as_bytes(), Language::Rust).unwrap();

        let diff = select_changed_subjects(&before.subjects, &after.subjects);
        assert_eq!(diff.unchanged.len(), 1);
        assert_eq!(diff.unchanged[0].owner_symbol.as_deref(), Some("fn_b"));
        assert_eq!(diff.selected.len(), 2);
        assert_eq!(diff.selected[0].owner_symbol.as_deref(), Some("fn_a"));
        assert_eq!(diff.selected[1].owner_symbol.as_deref(), Some("fn_c"));
    }

    #[test]
    fn typescript_export_jsdoc_jsx_and_directives() {
        let directive = format!("// {}-disable-next-line no-console", "eslint");
        let src = format!(
            "{directive}\n\
             console.log(\"http://example.com // not comment\");\n\
             const re = /\\/\\/not-a-comment/;\n\
             \n\
             /**\n\
              * Formats user display name.\n\
              */\n\
             export function formatName(name: string): string {{\n\
                 return <div>{{/* renders name */}}{{name}}</div>;\n\
             }}\n"
        );
        let path = RepoRelPath::try_new("src/view.tsx").unwrap();
        let ext = extract_file(&path, src.as_bytes(), Language::Tsx).unwrap();
        assert_eq!(ext.tally.verify_identity(), Ok(()));
        assert_eq!(ext.tally.excluded.get(&ExcludeReason::Directive), Some(&1));
        assert_eq!(ext.subjects[0].owner_symbol.as_deref(), Some("formatName"));
        assert_eq!(ext.subjects[0].kind, SubjectKind::Comment { is_doc: true });
    }

    #[test]
    fn directive_line_does_not_swallow_adjacent_semantic_comment() {
        let directive = format!("// {}-disable-next-line no-console", "eslint");
        let src = format!(
            "{directive}\n\
             // Retries 3 times before throwing.\n\
             export function fetchData() {{\n\
                 return 1;\n\
             }}\n"
        );
        let path = RepoRelPath::try_new("src/fetch.ts").unwrap();
        let ext = extract_file(&path, src.as_bytes(), Language::TypeScript).unwrap();
        assert_eq!(ext.tally.verify_identity(), Ok(()));
        assert_eq!(ext.tally.excluded.get(&ExcludeReason::Directive), Some(&1));
        assert_eq!(ext.subjects.len(), 1);
        assert_eq!(ext.subjects[0].owner_symbol.as_deref(), Some("fetchData"));
        assert!(
            ext.subjects[0]
                .normalized_comment
                .contains("Retries 3 times")
        );
    }

    #[test]
    fn syntax_error_marks_affected_comment_unparseable_and_preserves_healthy_siblings() {
        let src = r#"/// Broken function doc
fn broken(x: ) {}

/// Healthy function doc
pub fn healthy() -> i32 { 1 }
"#;
        let path = RepoRelPath::try_new("src/broken.rs").unwrap();
        let ext = extract_file(&path, src.as_bytes(), Language::Rust).unwrap();
        assert!(ext.has_syntax_errors);
        assert_eq!(ext.tally.verify_identity(), Ok(()));
        assert_eq!(ext.unparseable_spans.len(), 1);
        assert!(
            ext.subjects
                .iter()
                .any(|s| s.owner_symbol.as_deref() == Some("healthy"))
        );
    }

    #[test]
    fn unclosed_brace_syntax_error_keeps_accounting_identity() {
        let src = r#"/// Broken function doc
fn broken( {

/// Tail function doc
pub fn tail() -> i32 { 1 }
"#;
        let path = RepoRelPath::try_new("src/unclosed.rs").unwrap();
        let ext = extract_file(&path, src.as_bytes(), Language::Rust).unwrap();
        assert!(ext.has_syntax_errors);
        assert_eq!(ext.tally.verify_identity(), Ok(()));
        assert!(!ext.unparseable_spans.is_empty());
    }

    #[test]
    fn line_one_rust_inner_doc_attribute_is_not_excluded_as_shebang() {
        let before_src = "#![doc = \"Old crate doc\"]\npub fn keep() {}\n";
        let after_src = "#![doc = \"New crate doc\"]\npub fn keep() {}\n";
        let path = RepoRelPath::try_new("src/lib.rs").unwrap();

        let before = extract_file(&path, before_src.as_bytes(), Language::Rust).unwrap();
        let after = extract_file(&path, after_src.as_bytes(), Language::Rust).unwrap();
        assert_eq!(before.tally.verify_identity(), Ok(()));
        assert_eq!(after.tally.verify_identity(), Ok(()));
        assert_eq!(after.tally.excluded.get(&ExcludeReason::Directive), None);
        assert_eq!(after.subjects.len(), 1);

        let diff = select_changed_subjects(&before.subjects, &after.subjects);
        assert_eq!(diff.selected.len(), 1);
    }

    #[test]
    fn deleting_intervening_or_preceding_attribute_invalidates_unchanged_and_digest() {
        let before_intervening = "/// Packed layout.\n#[repr(packed)]\npub struct S(u8, u32);\n";
        let after_intervening = "/// Packed layout.\npub struct S(u8, u32);\n";
        let path = RepoRelPath::try_new("src/layout.rs").unwrap();

        let b1 = extract_file(&path, before_intervening.as_bytes(), Language::Rust).unwrap();
        let a1 = extract_file(&path, after_intervening.as_bytes(), Language::Rust).unwrap();
        assert!(b1.subjects[0].normalized_anchor.contains("#[repr(packed)]"));
        assert_ne!(
            b1.subjects[0].content_digest(),
            a1.subjects[0].content_digest()
        );
        let diff1 = select_changed_subjects(&b1.subjects, &a1.subjects);
        assert_eq!(diff1.selected.len(), 1);
        assert_eq!(diff1.unchanged.len(), 0);

        let before_above = "#[repr(packed)]\n/// Packed layout.\npub struct T(u8, u32);\n";
        let after_above = "/// Packed layout.\npub struct T(u8, u32);\n";
        let b2 = extract_file(&path, before_above.as_bytes(), Language::Rust).unwrap();
        let a2 = extract_file(&path, after_above.as_bytes(), Language::Rust).unwrap();
        assert_ne!(
            b2.subjects[0].content_digest(),
            a2.subjects[0].content_digest()
        );
        let diff2 = select_changed_subjects(&b2.subjects, &a2.subjects);
        assert_eq!(diff2.selected.len(), 1);
    }

    #[test]
    fn deeply_nested_input_returns_too_deep_without_stack_overflow() {
        let mut src = String::from("fn f() { ");
        for _ in 0..300 {
            src.push('(');
        }
        src.push('1');
        for _ in 0..300 {
            src.push(')');
        }
        src.push_str(" }");
        let path = RepoRelPath::try_new("src/deep.rs").unwrap();
        let err = extract_file(&path, src.as_bytes(), Language::Rust).unwrap_err();
        assert_eq!(
            err,
            ExtractError::TooDeep {
                max_depth: MAX_AST_DEPTH
            }
        );
    }
}
