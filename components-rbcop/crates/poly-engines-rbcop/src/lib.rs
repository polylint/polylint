//! The Ruby lint engine family: `rbcop` (the in-process RuboCop-compatible linter) and its component.

pub mod rbcop;

pub use rbcop::RbcopEngine;

use poly_component_protocol::{ComponentCallError, PolyComponent};
use poly_engine_api::engine::Engine;
use poly_engine_api::language::Language;
use poly_engines::Producer;

/// The Ruby lint family's engines for `language`: rbcop for Ruby, none for any other language.
#[must_use]
pub fn engines_for(language: &Language) -> Vec<Box<dyn Engine>> {
    match language {
        Language::Ruby => vec![Box::new(RbcopEngine)],
        _ => Vec::new(),
    }
}

/// The `rbcop` component: the RuboCop-compatible Ruby linter behind the component protocol.
pub struct RbcopComponent(Producer);

impl Default for RbcopComponent {
    fn default() -> Self {
        Self(Producer::new(env!("CARGO_PKG_VERSION"), vec![Box::new(RbcopEngine)]))
    }
}

impl PolyComponent for RbcopComponent {
    fn describe(&self) -> Result<Vec<u8>, ComponentCallError> {
        self.0.describe()
    }

    fn call(&self, header: &[u8], body: &[u8]) -> Result<Vec<u8>, ComponentCallError> {
        self.0.call(header, body)
    }
}
