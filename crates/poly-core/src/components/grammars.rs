//! Which tree-sitter grammars a set of paths needs, for `poly components status` and `sync`.

use std::collections::BTreeSet;
use std::path::PathBuf;

use poly_config::BaseConfigResolver;

use crate::config::Config;
use crate::discover::discover;
use crate::language::Language;
use crate::resolve::ConfigSet;

/// The tier-2 grammars a run over `paths` would load, sorted: one for each language of a
/// discovered file that has no native backend and that `tree-sitter-language-pack` knows.
/// Pure discovery: nothing is downloaded or loaded.
///
/// # Errors
///
/// When the nested configs under `paths` cannot be resolved.
pub fn needed_grammar_names(
    paths: &[PathBuf],
    root_config: &Config,
    resolver: &dyn BaseConfigResolver,
) -> anyhow::Result<Vec<String>> {
    let configs = ConfigSet::build_with(paths, root_config.clone(), resolver)?;
    let names: BTreeSet<String> = discover(paths, &configs, &[])
        .into_iter()
        .filter_map(|file| match file.language {
            Language::Other(name) => Some(name),
            _ => None,
        })
        .filter(|name| tree_sitter_language_pack::has_language(name))
        .collect();
    Ok(names.into_iter().collect())
}
