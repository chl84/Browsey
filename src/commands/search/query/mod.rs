mod ast;
mod error;
mod eval;
mod lexer;
mod parser;

use self::ast::{Predicate, TextField, TextMatchMode};
pub use ast::Expr;
pub use error::QueryError;
use icu_normalizer::ComposingNormalizerBorrowed;
use std::borrow::Cow;

/// The form in which names and search words are compared: without case, and with
/// accents that are stored as characters of their own joined to their letters.
pub fn comparable(text: &str) -> String {
    composed(text).to_lowercase()
}

/// Joins accents that are stored as characters of their own to their letters.
pub fn composed(text: &str) -> Cow<'_, str> {
    ComposingNormalizerBorrowed::new_nfc().normalize(text)
}

pub fn parse_query(input: &str) -> Result<Expr, QueryError> {
    parser::parse(input)
}

pub fn matches_query(entry: &crate::entry::FsEntry, expr: &Expr) -> bool {
    eval::matches(entry, expr)
}

/// Returns a comparable needle when the query is exactly a simple `name contains` search.
/// This lets callers reintroduce cheap prefiltering before metadata-heavy evaluation.
pub fn simple_name_contains_needle(expr: &Expr) -> Option<String> {
    match expr {
        Expr::Predicate(Predicate::Text {
            field: TextField::Name,
            matcher,
        }) if matches!(matcher.mode, TextMatchMode::Contains) => Some(comparable(&matcher.raw)),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::{comparable, parse_query, simple_name_contains_needle};

    #[test]
    fn detects_simple_name_contains_query() {
        let expr = parse_query("photo").expect("parse");
        assert_eq!(simple_name_contains_needle(&expr).as_deref(), Some("photo"));
    }

    #[test]
    fn composed_and_combining_accents_compare_as_equal() {
        for (composed, combining) in [
            ("Årsrapport", "A\u{30a}rsrapport"),
            ("CAFÉ", "cafe\u{301}"),
            ("한글", "\u{1112}\u{1161}\u{11ab}\u{1100}\u{1173}\u{11af}"),
        ] {
            assert_eq!(comparable(composed), comparable(combining));
        }
        assert_ne!(comparable("arsrapport"), comparable("årsrapport"));
    }

    #[test]
    fn rejects_scoped_query_for_fast_path() {
        let expr = parse_query("name:photo hidden:false").expect("parse");
        assert_eq!(simple_name_contains_needle(&expr), None);
    }
}
