//! Stable identities for findings: the rule id and the fingerprint (ADR 0087).
//!
//! The runner stamps both onto every [`Diagnostic`](crate::engine::Diagnostic); engines may set a
//! rule id of their own, and never a fingerprint. This module is the pure part: the spelling of an
//! id, the normalisation of the line a fingerprint covers, and the hash.

/// The code part of the rule id of a finding that has no code.
pub const UNKNOWN_CODE: &str = "unknown";

/// Prefix and algorithm tag of every fingerprint. A change to what is hashed, or how, changes the tag.
pub const FINGERPRINT_TAG: &str = "poly1";

/// Hex digits of the blake3 digest a fingerprint keeps (128 bits).
const FINGERPRINT_HEX_LEN: usize = 32;

/// The id of the rule `code` of `engine`: `<engine>/<code>`, or `<engine>:<language>/<code>` when
/// `language` is given because the engine name is registered for more than one language.
///
/// An empty or absent `code` reads as [`UNKNOWN_CODE`], so an id is never empty.
///
/// ```
/// use poly_engine_api::finding_id::rule_id;
///
/// assert_eq!(rule_id("ruff", None, Some("F401")), "ruff/F401");
/// assert_eq!(rule_id("biome", Some("css"), Some("noDuplicateProperties")), "biome:css/noDuplicateProperties");
/// assert_eq!(rule_id("shellcheck", None, None), "shellcheck/unknown");
/// ```
#[must_use]
pub fn rule_id(engine: &str, language: Option<&str>, code: Option<&str>) -> String {
    let code = code.filter(|code| !code.is_empty()).unwrap_or(UNKNOWN_CODE);
    match language {
        Some(language) => format!("{engine}:{language}/{code}"),
        None => format!("{engine}/{code}"),
    }
}

/// `line` with every run of whitespace collapsed to one space and the ends trimmed, so
/// reindenting a line or changing its trailing whitespace does not change a fingerprint.
///
/// ```
/// use poly_engine_api::finding_id::normalize_line;
///
/// assert_eq!(normalize_line("\t  import   os \r"), "import os");
/// ```
#[must_use]
pub fn normalize_line(line: &str) -> String {
    line.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The fingerprint of a finding: [`FINGERPRINT_TAG`], a colon, then the first 128 bits of a blake3
/// hash over `rule_id`, `path` (run-root-relative, `/` separators), `line_text` (the finding's
/// first span line, already [`normalize_line`]d) and `occurrence` (how many earlier findings of
/// the same file share this rule id and line text).
///
/// Every input is length-prefixed, so no two distinct inputs hash the same bytes.
///
/// ```
/// use poly_engine_api::finding_id::fingerprint;
///
/// let first = fingerprint("ruff/F401", "src/a.py", "import os", 0);
/// assert!(first.starts_with("poly1:"));
/// assert_eq!(first, fingerprint("ruff/F401", "src/a.py", "import os", 0));
/// assert_ne!(first, fingerprint("ruff/F401", "src/a.py", "import os", 1));
/// ```
#[must_use]
pub fn fingerprint(rule_id: &str, path: &str, line_text: &str, occurrence: u32) -> String {
    let mut hasher = blake3::Hasher::new();
    for part in [FINGERPRINT_TAG, rule_id, path, line_text] {
        hasher.update(&(part.len() as u64).to_le_bytes());
        hasher.update(part.as_bytes());
    }
    hasher.update(&occurrence.to_le_bytes());
    let hex = hasher.finalize().to_hex();
    format!("{FINGERPRINT_TAG}:{}", &hex.as_str()[..FINGERPRINT_HEX_LEN])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rule_id_never_empty() {
        assert_eq!(rule_id("e", None, Some("")), "e/unknown");
        assert_eq!(rule_id("e", Some("css"), None), "e:css/unknown");
    }

    #[test]
    fn normalize_line_collapses_whitespace() {
        assert_eq!(normalize_line("  a \t b\u{a0}c  "), "a b c");
        assert_eq!(normalize_line(""), "");
    }

    #[test]
    fn fingerprint_inputs_are_not_ambiguous() {
        assert_ne!(fingerprint("ab", "c", "", 0), fingerprint("a", "bc", "", 0));
        assert_ne!(fingerprint("a", "b", "c", 0), fingerprint("a", "bc", "", 0));
    }

    #[test]
    fn fingerprint_has_tag_and_fixed_width() {
        let value = fingerprint("r", "p", "t", 0);
        assert_eq!(value.len(), FINGERPRINT_TAG.len() + 1 + FINGERPRINT_HEX_LEN);
    }

    #[test]
    fn fingerprint_value_is_pinned() {
        assert_eq!(fingerprint("ruff/F401", "a.py", "import os", 0), PINNED);
    }

    const PINNED: &str = "poly1:8c9bed70c91507d6d09cdee5f417200a";
}
