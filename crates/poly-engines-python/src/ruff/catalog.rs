//! Ruff's rule inventory ([`RuleCatalog`]): every rule of the linked `ruff_linter`, listed
//! without linting a file.
//!
//! A rule is listed under the code ruff reports it with (`F401`), which is the `code` of its
//! findings. A rule that ruff has removed is left out. A rule that ruff has not given a code yet
//! (a preview rule such as `unnecessary-regular-expression-compile`) is listed under its
//! kebab-case name: ruff can still report it, so hiding it from `--all` would misstate the
//! catalog.

use poly_engine_api::engine::{RuleCatalog, RuleDescriptor, Severity};
use ruff_linter::registry::Rule;
use strum::IntoEnumIterator;

use super::{RuffEngine, advisory_severity};

/// The heading ruff's rule documentation puts its one-paragraph summary under.
const SUMMARY_HEADING: &str = "## What it does";

impl RuleCatalog for RuffEngine {
    fn rules(&self) -> Vec<RuleDescriptor> {
        Rule::iter().filter_map(descriptor).collect()
    }
}

fn descriptor(rule: Rule) -> Option<RuleDescriptor> {
    if rule.is_removed() {
        return None;
    }
    // A preview rule may not have a `noqa` code yet. Ruff still names, documents and reports it,
    // so list it under that name rather than dropping a rule the engine can produce.
    let code = rule
        .noqa_code()
        .map_or_else(|| rule.name().as_str().to_owned(), |code| code.to_string());
    Some(RuleDescriptor {
        default_severity: advisory_severity(Some(&code), Severity::Error),
        description: summary(rule.explanation()),
        url: Some(rule.url()),
        language: None,
        code,
    })
}

/// The first line of the "What it does" section of a rule's documentation, or `None` when the
/// documentation has no such section.
fn summary(explanation: &str) -> Option<String> {
    explanation
        .lines()
        .skip_while(|line| line.trim() != SUMMARY_HEADING)
        .skip(1)
        .map(str::trim)
        .find(|line| !line.is_empty())
        .map(str::to_owned)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn summary_is_the_first_line_of_the_what_it_does_section() {
        let text = "\n## What it does\nChecks for unused imports.\n\n## Why is this bad?\nBecause.";
        assert_eq!(summary(text).as_deref(), Some("Checks for unused imports."));
    }

    #[test]
    fn summary_is_absent_without_the_section() {
        assert_eq!(summary("## Why is this bad?\nBecause."), None);
    }

    #[test]
    fn unused_import_is_listed_with_its_code_and_documentation() {
        let rules = RuffEngine.rules();
        let rule = rules.iter().find(|rule| rule.code == "F401").expect("F401 is listed");
        assert_eq!(rule.default_severity, Severity::Error);
        assert!(
            rule.url
                .as_deref()
                .is_some_and(|url| url.ends_with("/rules/unused-import"))
        );
        assert!(rule.description.is_some());
    }

    #[test]
    fn advisory_categories_list_at_warning() {
        let rules = RuffEngine.rules();
        let rule = rules
            .iter()
            .find(|rule| rule.code == "SIM102")
            .expect("SIM102 is listed");
        assert_eq!(rule.default_severity, Severity::Warning);
    }

    #[test]
    fn a_rule_without_a_noqa_code_is_listed_under_its_name() {
        let rules = RuffEngine.rules();
        let rule = rules
            .iter()
            .find(|rule| rule.code == "unnecessary-regular-expression-compile")
            .expect("a code-less preview rule is listed under its kebab-case name");
        assert!(
            rule.url
                .as_deref()
                .is_some_and(|url| url.ends_with("/rules/unnecessary-regular-expression-compile"))
        );
        assert!(rule.description.is_some());
    }

    #[test]
    fn codes_are_unique() {
        let rules = RuffEngine.rules();
        let mut codes: Vec<_> = rules.iter().map(|rule| rule.code.as_str()).collect();
        codes.sort_unstable();
        let total = codes.len();
        codes.dedup();
        assert_eq!(codes.len(), total);
    }
}
