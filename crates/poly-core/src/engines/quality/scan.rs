//! One traversal that feeds both `nesting-too-deep` and `cyclomatic-complexity`.
//!
//! Each metric keeps its own per-node logic ([`NestingWalk`], [`ComplexityWalk`]); sharing the walk
//! saves a full tree traversal and a kind lookup per node when both rules are on.

use std::cell::RefCell;

use tree_sitter::Node;

use super::complexity::{ComplexityFinding, ComplexityWalk};
use super::kinds::KindTable;
use super::nesting::{NestingFinding, NestingWalk};
use super::walk::walk;

/// Walk `root` once, running the nesting metric when `nesting` is `Some(threshold)` and the
/// complexity metric when `complexity` is `Some(threshold)`. Returns the findings of each, so the
/// caller keeps emitting every nesting finding before every complexity finding.
pub fn nesting_and_complexity(
    table: &KindTable,
    grammar: &str,
    root: Node,
    nesting: Option<usize>,
    complexity: Option<usize>,
) -> (Vec<NestingFinding>, Vec<ComplexityFinding>) {
    let (nest, cx) = drive(
        table,
        root,
        nesting.map(|threshold| NestingWalk::new(grammar, threshold)),
        complexity.map(ComplexityWalk::new),
    );
    (
        nest.map(|n| n.findings).unwrap_or_default(),
        cx.map(|c| c.findings).unwrap_or_default(),
    )
}

/// What one function-like scope measures, whatever the thresholds.
pub struct ScopeMeasure {
    /// Byte range of the scope's boundary node.
    pub start_byte: usize,
    /// See [`ScopeMeasure::start_byte`].
    pub end_byte: usize,
    /// Byte range of the scope's name, `None` for an anonymous function.
    pub symbol: Option<(usize, usize)>,
    /// McCabe complexity, as `cyclomatic-complexity` counts it.
    pub complexity: usize,
    /// Deepest nesting inside the scope, as `nesting-too-deep` counts it.
    pub max_nesting: usize,
    /// Whether the scope is a function-like body rather than a container reset.
    pub function_like: bool,
}

/// Every function-like scope of `root` with its complexity and deepest nesting, in the order the
/// scopes close.
///
/// The same two walks as the lint rules, in the same traversal, told to keep each scope instead of
/// the ones over a threshold, so a number here is the number a finding carries.
pub fn scope_measures(table: &KindTable, grammar: &str, root: Node) -> Vec<ScopeMeasure> {
    let (nest, cx) = drive(
        table,
        root,
        Some(NestingWalk::measuring(grammar)),
        // A scope's complexity is at least 1, so a threshold of 0 keeps every scope.
        Some(ComplexityWalk::new(0)),
    );
    let depths = nest.map(NestingWalk::into_scope_depths).unwrap_or_default();
    let scopes = cx.map(|c| c.findings).unwrap_or_default();
    scopes
        .into_iter()
        .zip(depths)
        .map(|(scope, max_nesting)| ScopeMeasure {
            start_byte: scope.start_byte,
            end_byte: scope.end_byte,
            symbol: scope.symbol,
            complexity: scope.complexity,
            max_nesting,
            function_like: scope.function_like,
        })
        .collect()
}

/// The shared traversal: feed every node to whichever walks are present.
fn drive<'g>(
    table: &KindTable,
    root: Node,
    nesting: Option<NestingWalk<'g>>,
    complexity: Option<ComplexityWalk>,
) -> (Option<NestingWalk<'g>>, Option<ComplexityWalk>) {
    let state = RefCell::new((nesting, complexity));
    walk(
        root,
        |node, ancestors| {
            let info = table.info(node.kind_id());
            let mut guard = state.borrow_mut();
            let (nest, cx) = &mut *guard;
            if let Some(nest) = nest {
                nest.enter(node, ancestors, info.construct.nest);
            }
            if let Some(cx) = cx {
                cx.enter(node, &info);
            }
        },
        |node, _| {
            let info = table.info(node.kind_id());
            let mut guard = state.borrow_mut();
            let (nest, cx) = &mut *guard;
            if let Some(nest) = nest {
                nest.leave(info.construct.nest);
            }
            if let Some(cx) = cx {
                cx.leave(&info);
            }
        },
    );
    state.into_inner()
}
