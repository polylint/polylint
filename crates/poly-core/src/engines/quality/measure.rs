//! The per-symbol metrics `poly metrics` reports (ADR 0095).
//!
//! The lint rules keep only the measurements over a threshold. This module keeps every one, from
//! the same sources: [`definitions::collect`] names the functions and types and counts their lines
//! and parameters, and [`scan::scope_measures`] runs the complexity and nesting walks over every
//! function-like scope instead of the ones over a threshold. A number here is therefore the number
//! a finding carries; thresholds never reach this module.

use rustc_hash::FxHashMap;
use serde::{Deserialize, Serialize};

use super::definitions::{self, DefKind};
use super::scan::{self, ScopeMeasure};
use super::settings::Settings;
use super::{grammar_name, kinds, metrics, symbol, with_parsed};
use crate::engine::{SourceFile, Span};
use crate::engines::line_index::LineIndex;

/// Name given to a function no declaration or binding names.
pub const ANONYMOUS: &str = "<anonymous>";

/// What a symbol is. The vocabulary is closed: a new kind is a new schema version.
///
/// A method is a [`SymbolKind::Function`], as it is for `function-too-long`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SymbolKind {
    /// A function, method, closure or lambda.
    Function,
    /// A class, struct, interface, enum, trait or similar.
    Type,
}

/// One function or type of a file and what it measures.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SymbolMetrics {
    /// The declared name, the name a function expression is bound to, or [`ANONYMOUS`].
    pub name: String,
    /// What the symbol is.
    pub kind: SymbolKind,
    /// Where the symbol is: 1-based lines and character columns, the end exclusive.
    pub span: Span,
    /// Lines the symbol spans, as `function-too-long` and `type-too-long` count them.
    pub lines: usize,
    /// Parameters, as `too-many-parameters` counts them; absent for a type, for a function whose
    /// signature has no locatable parameter list and for a function only the nesting and
    /// complexity walks found.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub params: Option<usize>,
    /// McCabe complexity, as `cyclomatic-complexity` counts it; absent for a type and for a
    /// grammar without a construct table.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cyclomatic: Option<usize>,
    /// Deepest nesting inside the function, as `nesting-too-deep` counts it; absent like
    /// [`SymbolMetrics::cyclomatic`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_nesting: Option<usize>,
}

/// What one file measures, apart from where the file is.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Measured {
    /// Lines, counted as `file-too-long` counts them.
    pub lines: usize,
    /// The file's symbols in source order, outermost first. `None` for a file the quality engine
    /// has no structural model of (no definitions query and no construct table for its grammar),
    /// and for one over `max_parse_bytes`: such a file has `lines` only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub symbols: Option<Vec<SymbolMetrics>>,
}

/// The cache version of a [`Measured`]: the engine's own, plus the shape of the stored value.
pub fn measure_version() -> String {
    format!("{}+metrics1", super::QUALITY_VERSION)
}

/// Measure `src`, whatever any threshold says.
///
/// Honours `max_parse_bytes` and nothing else of `settings`: the switches and thresholds of the
/// lint rules decide what is reported, not what is measured.
pub fn measure(src: &SourceFile, settings: &Settings) -> Measured {
    let lines = metrics::count_lines(&src.content);
    let grammar = grammar_name(src).filter(|grammar| definitions::has_query(grammar) || kinds::has_table(grammar));
    let symbols = grammar
        .filter(|_| settings.allows_parse(src.content.len()))
        .and_then(|grammar| {
            with_parsed(&grammar, src, |root, table| {
                symbols(&grammar, root, table, &src.content)
            })
        });
    Measured { lines, symbols }
}

fn symbols(grammar: &str, root: tree_sitter::Node, table: &kinds::KindTable, content: &str) -> Vec<SymbolMetrics> {
    let index = LineIndex::new(content);
    let definitions = definitions::collect(grammar, root, content.as_bytes()).unwrap_or_default();
    let scopes = if kinds::has_table(grammar) {
        scan::scope_measures(table, grammar, root)
    } else {
        Vec::new()
    };
    let mut by_range: FxHashMap<(usize, usize), Vec<usize>> = FxHashMap::default();
    for (position, scope) in scopes.iter().enumerate() {
        by_range
            .entry((scope.start_byte, scope.end_byte))
            .or_default()
            .push(position);
    }
    let mut claimed = vec![false; scopes.len()];
    let mut found: Vec<(usize, usize, SymbolMetrics)> = Vec::new();
    for def in &definitions {
        let scope = by_range
            .get_mut(&(def.start_byte, def.end_byte))
            .and_then(|positions| (!positions.is_empty()).then(|| positions.remove(0)))
            .inspect(|&position| claimed[position] = true)
            .map(|position| &scopes[position]);
        let function = def.kind == DefKind::Function;
        found.push((
            def.start_byte,
            def.end_byte,
            SymbolMetrics {
                name: name_of(content, def.name),
                kind: if function {
                    SymbolKind::Function
                } else {
                    SymbolKind::Type
                },
                span: index.span(def.start_byte, def.end_byte),
                lines: def.end_row - def.start_row + 1,
                params: def.param_count.filter(|_| function),
                cyclomatic: scope.filter(|_| function).map(|scope| scope.complexity),
                max_nesting: scope.filter(|_| function).map(|scope| scope.max_nesting),
            },
        ));
    }
    for (scope, _) in scopes.iter().zip(&claimed).filter(|(_, claimed)| !**claimed) {
        // A container reset (a class body, a module, an impl) is a nesting boundary, not a
        // symbol: it has no parameters and is not a function the document should list.
        if !scope.function_like {
            continue;
        }
        found.push((scope.start_byte, scope.end_byte, scope_symbol(scope, content, &index)));
    }
    found.sort_by_key(|(start, end, _)| (*start, std::cmp::Reverse(*end)));
    found.into_iter().map(|(_, _, symbol)| symbol).collect()
}

/// A function-like scope no definition names: a closure, a lambda, a nested anonymous function.
fn scope_symbol(scope: &ScopeMeasure, content: &str, index: &LineIndex<'_>) -> SymbolMetrics {
    let span = index.span(scope.start_byte, scope.end_byte);
    SymbolMetrics {
        name: name_of(content, scope.symbol),
        kind: SymbolKind::Function,
        lines: (span.end_line - span.start_line) as usize + 1,
        span,
        params: None,
        cyclomatic: Some(scope.complexity),
        max_nesting: Some(scope.max_nesting),
    }
}

fn name_of(content: &str, range: Option<(usize, usize)>) -> String {
    symbol::text(content, range).unwrap_or(ANONYMOUS).to_owned()
}
