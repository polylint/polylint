//! Fix applicability and the alternative fixes of a [`Diagnostic`].

use serde::{Deserialize, Serialize};

use super::{Diagnostic, Edit};

/// How far a [`Fix`] may be trusted to apply without a human looking at it.
///
/// Mirrors the three tiers upstream linters distinguish: a fix that preserves behaviour, one that may
/// change it, and one meant only to be shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
#[serde(rename_all = "lowercase")]
#[non_exhaustive]
pub enum Applicability {
    /// Preserves behaviour: `--fix` applies it.
    Safe,
    /// May change behaviour: applied only under `--unsafe-fixes` (or the engine's own `unsafe_fixes`
    /// option).
    Unsafe,
    /// A suggestion to show, never applied automatically.
    Suggestion,
}

/// One way to resolve a [`Diagnostic`]: a set of edits applied atomically (all or none).
///
/// `#[non_exhaustive]`: build it with [`Fix::new`] and [`Fix::with_description`].
///
/// ```
/// use poly_engine_api::engine::{Applicability, Edit, Fix};
///
/// let fix = Fix::new(Applicability::Unsafe, vec![Edit::new(0, 3, "")]).with_description("remove it".to_owned());
/// assert_eq!(fix.applicability, Applicability::Unsafe);
/// assert_eq!(fix.description.as_deref(), Some("remove it"));
/// ```
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
#[non_exhaustive]
pub struct Fix {
    /// Whether the fix may be applied automatically.
    pub applicability: Applicability,
    /// What the fix does, for a UI that offers it.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub description: Option<String>,
    /// The edits, applied atomically: either all apply, or none do.
    pub edits: Vec<Edit>,
}

impl Fix {
    /// A fix of `edits` with the given `applicability` and no description.
    pub fn new(applicability: Applicability, edits: Vec<Edit>) -> Self {
        Self {
            applicability,
            description: None,
            edits,
        }
    }

    /// Set what the fix does.
    #[must_use]
    pub fn with_description(mut self, description: impl Into<Option<String>>) -> Self {
        self.description = description.into();
        self
    }
}

impl Diagnostic {
    /// Set the alternative fixes, in preference order; [`Diagnostic::fix`] follows the first safe one.
    #[must_use]
    pub fn with_fixes(mut self, fixes: Vec<Fix>) -> Self {
        self.fixes = fixes;
        self.fix = self
            .first_fix(Applicability::Safe)
            .map(|f| f.edits.clone())
            .unwrap_or_default();
        self
    }

    /// Replace every fix with the one safe fix of `edits`; empty `edits` leave the finding unfixable.
    pub fn set_fix(&mut self, edits: Vec<Edit>) {
        self.fixes = if edits.is_empty() {
            Vec::new()
        } else {
            vec![Fix::new(Applicability::Safe, edits.clone())]
        };
        self.fix = edits;
    }

    /// Drop every fix, so nothing is offered or applied.
    pub fn clear_fixes(&mut self) {
        self.fix.clear();
        self.fixes.clear();
    }

    /// Make the first [`Applicability::Unsafe`] fix the one `--fix` applies, when no safe fix exists.
    ///
    /// For an engine whose own `unsafe_fixes` option opts into applying unsafe fixes: the fix stays
    /// listed in [`fixes`](Self::fixes) as unsafe, but [`fix`](Self::fix) carries it.
    #[must_use]
    pub fn offer_unsafe_fix(mut self) -> Self {
        if self.fix.is_empty()
            && let Some(fix) = self.first_fix(Applicability::Unsafe)
        {
            self.fix = fix.edits.clone();
        }
        self
    }

    /// The edits one fixing run applies for this finding: [`fix`](Self::fix), else with
    /// `unsafe_fixes` the first unsafe fix. A [`Applicability::Suggestion`] is never applied.
    #[must_use]
    pub fn applicable_edits(&self, unsafe_fixes: bool) -> &[Edit] {
        if !self.fix.is_empty() {
            return &self.fix;
        }
        match self.first_fix(Applicability::Unsafe) {
            Some(fix) if unsafe_fixes => &fix.edits,
            _ => &[],
        }
    }

    fn first_fix(&self, applicability: Applicability) -> Option<&Fix> {
        self.fixes
            .iter()
            .find(|fix| fix.applicability == applicability && !fix.edits.is_empty())
    }
}
