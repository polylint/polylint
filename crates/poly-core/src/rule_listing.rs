//! The rule inventory of every lint engine ([`engine_rule_listing`]), behind
//! `poly rules list --all`.
//!
//! An engine that can enumerate its rules in process (it has the
//! [`RuleCatalog`](poly_engine_api::engine::RuleCatalog) facet) is listed with them. Every other
//! lint engine, whether linked or served by a component, is listed with `enumerable: false`
//! rather than left out, so an absence of rules is never read as "this engine has none".
//!
//! Rule ids are `<engine>/<code>`, and `<engine>:<language>/<code>` for an engine registered for
//! more than one language, so that the id of a rule equals the `engine` and `code` of its findings
//! joined the same way ([`rule_id`]).

use std::collections::{BTreeMap, BTreeSet};

use poly_engine_api::engine::{Engine, RuleDescriptor};
use serde::Serialize;

use crate::Severity;

/// One rule of an enumerable engine.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ListedRule {
    /// `<engine>/<code>`, or `<engine>:<language>/<code>` for a multi-language engine.
    pub id: String,
    /// The engine that reports the rule.
    pub engine: String,
    /// The language the rule applies to, when it is bound to one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub language: Option<String>,
    /// The severity the engine reports the rule at before any per-rule override: `error`,
    /// `warning`, `info`, `hint`, or `off` for a rule that ships opt-in.
    pub default_severity: String,
    /// One line saying what the rule flags.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// The rule's documentation page, where known.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
}

/// One lint engine and, when it can enumerate them, its rules.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct EngineRules {
    /// The engine's name.
    pub engine: String,
    /// The languages it is registered for; empty for a cross-cutting engine.
    pub languages: Vec<String>,
    /// Whether the engine can list its rules. `false` means `rules` is empty because the engine
    /// cannot say, not because it has none.
    pub enumerable: bool,
    /// Why the engine is not enumerable, when it is not.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// Its rules, in the engine's own order.
    pub rules: Vec<ListedRule>,
}

/// Why an engine linked into this binary has no rule listing.
const NO_IN_PROCESS_LISTING: &str = "the engine does not enumerate its rules in process";

/// Why an engine served by a component has no rule listing.
const COMPONENT_HOSTED: &str = "the engine runs in a component, which cannot be asked for its rules yet";

/// The id of the rule `code` of `engine`: `<engine>/<code>`, or `<engine>:<language>/<code>` when
/// `language` is given because the engine is registered for more than one.
#[must_use]
pub fn rule_id(engine: &str, language: Option<&str>, code: &str) -> String {
    match language {
        Some(language) => format!("{engine}:{language}/{code}"),
        None => format!("{engine}/{code}"),
    }
}

/// Every lint engine the registry can plan, named once, with the rules of those that enumerate them
/// in process, sorted by engine name.
///
/// Engines served by a component come from the compiled component index and are never started.
#[must_use]
pub fn engine_rule_listing() -> Vec<EngineRules> {
    let mut linked: BTreeMap<String, (Box<dyn Engine>, BTreeSet<String>)> = BTreeMap::new();
    for engine in crate::registered_engines() {
        if !engine.capabilities().lint {
            continue;
        }
        let languages = engine.languages().iter().map(|language| language.id().to_string());
        linked
            .entry(engine.name().to_string())
            .or_insert_with(|| (engine, BTreeSet::new()))
            .1
            .extend(languages);
    }

    let mut listing: BTreeMap<String, EngineRules> = linked
        .into_iter()
        .map(|(name, (engine, languages))| {
            let languages: Vec<String> = languages.into_iter().collect();
            let listed = list_engine(&name, languages, engine.enumerate_rules());
            (name, listed)
        })
        .collect();

    for component in &poly_component_index::index().components {
        for desc in component.engines.iter().filter(|desc| desc.capabilities.lint) {
            let entry = listing.entry(desc.name.clone()).or_insert_with(|| EngineRules {
                engine: desc.name.clone(),
                languages: Vec::new(),
                enumerable: false,
                reason: Some(COMPONENT_HOSTED.to_string()),
                rules: Vec::new(),
            });
            if entry.reason.as_deref() == Some(COMPONENT_HOSTED) {
                entry.languages.extend(desc.languages.iter().cloned());
                entry.languages.sort();
                entry.languages.dedup();
            }
        }
    }
    listing.into_values().collect()
}

/// The lowercase name a severity serialises as.
#[must_use]
pub fn severity_name(severity: Severity) -> &'static str {
    match severity {
        Severity::Error => "error",
        Severity::Warning => "warning",
        Severity::Info => "info",
        Severity::Hint => "hint",
    }
}

fn list_engine(name: &str, languages: Vec<String>, rules: Option<Vec<RuleDescriptor>>) -> EngineRules {
    let Some(descriptors) = rules else {
        return EngineRules {
            engine: name.to_string(),
            languages,
            enumerable: false,
            reason: Some(NO_IN_PROCESS_LISTING.to_string()),
            rules: Vec::new(),
        };
    };
    let multi_language = languages.len() > 1;
    let rules = descriptors
        .into_iter()
        .map(|descriptor| {
            let language = descriptor
                .language
                .or_else(|| (languages.len() == 1).then(|| languages[0].clone()));
            let qualifier = language.as_deref().filter(|_| multi_language);
            ListedRule {
                id: rule_id(name, qualifier, &descriptor.code),
                engine: name.to_string(),
                language,
                default_severity: severity_name(descriptor.default_severity).to_string(),
                description: descriptor.description,
                url: descriptor.url,
            }
        })
        .collect();
    EngineRules {
        engine: name.to_string(),
        languages,
        enumerable: true,
        reason: None,
        rules,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn descriptor(code: &str, language: Option<&str>) -> RuleDescriptor {
        RuleDescriptor {
            code: code.to_string(),
            language: language.map(str::to_string),
            default_severity: Severity::Warning,
            description: Some("flags a thing".to_string()),
            url: None,
        }
    }

    #[test]
    fn single_language_engine_ids_are_unqualified_and_carry_the_language() {
        let listed = list_engine("ruff", vec!["python".into()], Some(vec![descriptor("F401", None)]));
        let rule = &listed.rules[0];
        assert_eq!(rule.id, "ruff/F401");
        assert_eq!(rule.language.as_deref(), Some("python"));
        assert!(listed.enumerable);
        assert_eq!(rule.default_severity, "warning");
    }

    #[test]
    fn multi_language_engine_ids_are_qualified_by_language() {
        let listed = list_engine(
            "biome",
            vec!["css".into(), "graphql".into()],
            Some(vec![
                descriptor("noDuplicateProperties", Some("css")),
                descriptor("noDuplicateFields", Some("graphql")),
            ]),
        );
        let ids: Vec<_> = listed.rules.iter().map(|rule| rule.id.as_str()).collect();
        assert_eq!(
            ids,
            ["biome:css/noDuplicateProperties", "biome:graphql/noDuplicateFields"]
        );
    }

    #[test]
    fn an_engine_without_a_catalog_is_listed_as_not_enumerable() {
        let listed = list_engine("quality", Vec::new(), None);
        assert!(!listed.enumerable);
        assert!(listed.rules.is_empty());
        assert_eq!(listed.reason.as_deref(), Some(NO_IN_PROCESS_LISTING));
    }

    #[test]
    fn severity_names_match_the_serialised_form() {
        for severity in [Severity::Error, Severity::Warning, Severity::Info, Severity::Hint] {
            let serialised = serde_json::to_string(&severity).unwrap();
            assert_eq!(serialised, format!("\"{}\"", severity_name(severity)));
        }
    }

    #[test]
    fn rule_id_joins_engine_and_code() {
        assert_eq!(rule_id("ruff", None, "F401"), "ruff/F401");
        assert_eq!(rule_id("biome", Some("css"), "x"), "biome:css/x");
    }
}
