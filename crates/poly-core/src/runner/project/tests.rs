use super::*;
use crate::config::Config;
use crate::engine::{EngineSource, EngineSources, ProjectAnalysis};
use poly_component_host::ComponentEngine;
use poly_component_protocol::{WireCapabilities, WireEngineDesc};

/// A per-run [`EngineSource`] returning a fixed set for every language: what a host supplies
/// through its `RunContext` (ADR 0104).
struct Fixed(Vec<Arc<dyn Engine>>);

impl std::fmt::Debug for Fixed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Fixed").field("engines", &self.0.len()).finish()
    }
}

impl EngineSource for Fixed {
    fn identity(&self) -> &str {
        "project-tests/1"
    }

    fn engines_for(&self, _: &Language) -> Vec<Arc<dyn Engine>> {
        self.0.clone()
    }
}

/// `engines` as one run's engine sources.
fn sources(engines: Vec<Arc<dyn Engine>>) -> EngineSources {
    EngineSources::new([Arc::new(Fixed(engines)) as Arc<dyn EngineSource>])
}

/// An alternative `python-types` backend as a component index describes it: a Python project check, opt-in.
fn alt_component() -> ComponentEngine {
    ComponentEngine::unavailable_declining("alt", &alt_desc(), "0000000000000000", "test").unwrap()
}

fn alt_desc() -> WireEngineDesc {
    WireEngineDesc {
        name: "alt".into(),
        languages: vec!["python".into()],
        capabilities: WireCapabilities {
            lint: false,
            format: false,
            fix: false,
            project: true,
        },
        version: "alt-test".into(),
        option_keys: Vec::new(),
        hooks: 0,
        takes_over_tier_one: false,
        claimed_paths: Vec::new(),
        host_hook: "none".into(),
        supplements_tier_one: false,
        self_manages_enabled: false,
        supersedes_generic_formatter: false,
        batch_shard_floor: 2,
        project_inputs: Default::default(),
        selection: Some(WireSelection {
            table: "python-types".into(),
            key: "backend".into(),
            value: "alt".into(),
            default: false,
        }),
    }
}

/// A component index declaring the `alt` backend of `python-types`, the way an alternative type checker would.
fn alt_index() -> ComponentIndex {
    ComponentIndex {
        components: vec![poly_component_index::Component {
            name: "alts".into(),
            engines: vec![alt_desc()],
            ..Default::default()
        }],
        ..ComponentIndex::default()
    }
}

fn planned(config: Config) -> Vec<&'static str> {
    let files = [DiscoveredFile {
        path: PathBuf::from("app.py"),
        language: Language::Python,
        config_id: 0,
    }];
    let configs = ConfigSet::single(config);
    let components = ResolvedComponents::serving(0, Language::Python, vec![alt_component()]);
    plan_project_engines(
        &files,
        &configs,
        EngineSelection::new(&[], &[]),
        &components,
        &[],
        &alt_index(),
        None,
    )
    .0
    .iter()
    .map(|plan| plan.engine.name())
    .collect()
}

fn with_backend(backend: &str) -> Config {
    let lint: toml::Table = toml::from_str(&format!("[python.python-types]\nbackend = \"{backend}\"\n")).unwrap();
    Config {
        lint,
        ..Config::default()
    }
}

#[test]
fn python_types_is_not_planned_without_a_backend() {
    assert!(planned(Config::default()).is_empty());
}

#[test]
fn python_types_is_planned_once_a_backend_is_set() {
    assert!(planned_with(with_backend("ty"), &[], &[]).contains(&"python-types"));
}

#[test]
fn the_ty_backend_plans_ty_and_not_alt() {
    assert_eq!(planned(with_backend("ty")), ["python-types"]);
}

#[test]
fn the_alt_backend_plans_the_component_engine_and_ty_stands_down() {
    assert_eq!(planned(with_backend("alt")), ["alt"]);
}

#[test]
fn an_unknown_backend_plans_the_default_so_it_can_report_the_value() {
    assert_eq!(planned(with_backend("nonsense")), ["python-types"]);
}

#[test]
fn the_routed_engine_reads_the_shared_table() {
    let files = [DiscoveredFile {
        path: PathBuf::from("app.py"),
        language: Language::Python,
        config_id: 0,
    }];
    let lint: toml::Table =
        toml::from_str("[python.python-types]\nbackend = \"alt\"\npython_version = \"3.11\"\n").unwrap();
    let configs = ConfigSet::single(Config {
        lint,
        ..Config::default()
    });
    let components = ResolvedComponents::serving(0, Language::Python, vec![alt_component()]);
    let (plans, _, _) = plan_project_engines(
        &files,
        &configs,
        EngineSelection::new(&[], &[]),
        &components,
        &[],
        &alt_index(),
        None,
    );
    assert_eq!(plans.len(), 1);
    assert_eq!(
        plans[0]
            .config
            .options
            .get("python_version")
            .and_then(toml::Value::as_str),
        Some("3.11")
    );
}

#[test]
fn switching_the_shared_table_off_stops_both_backends() {
    let lint: toml::Table = toml::from_str("[python.python-types]\nbackend = \"alt\"\nenabled = false\n").unwrap();
    let config = Config {
        lint,
        ..Config::default()
    };
    assert!(planned(config).is_empty());
}

fn planned_with(config: Config, only: &[&str], skip: &[&str]) -> Vec<&'static str> {
    let files = [DiscoveredFile {
        path: PathBuf::from("app.py"),
        language: Language::Python,
        config_id: 0,
    }];
    let (only, skip): (Vec<String>, Vec<String>) = (
        only.iter().map(|s| (*s).to_owned()).collect(),
        skip.iter().map(|s| (*s).to_owned()).collect(),
    );
    let configs = ConfigSet::single(config);
    let components = ResolvedComponents::serving(0, Language::Python, vec![alt_component()]);
    plan_project_engines(
        &files,
        &configs,
        EngineSelection::new(&only, &skip),
        &components,
        &[],
        &alt_index(),
        None,
    )
    .0
    .iter()
    .map(|plan| plan.engine.name())
    .collect()
}

#[test]
fn skipping_the_shared_table_stops_the_alt_backend() {
    assert!(planned_with(with_backend("alt"), &[], &["python-types"]).is_empty());
    assert_eq!(planned_with(with_backend("alt"), &[], &["ruff"]), ["alt"]);
}

#[test]
fn only_the_shared_table_keeps_the_alt_backend() {
    assert_eq!(planned_with(with_backend("alt"), &["python-types"], &[]), ["alt"]);
    assert_eq!(planned_with(with_backend("alt"), &["alt"], &[]), ["alt"]);
    assert!(planned_with(with_backend("alt"), &["ruff"], &[]).is_empty());
}

#[test]
fn the_table_name_selects_the_ty_backend_too() {
    assert_eq!(
        planned_with(with_backend("ty"), &["python-types"], &[]),
        ["python-types"]
    );
    assert!(planned_with(with_backend("ty"), &[], &["python-types"]).is_empty());
}

#[test]
fn a_non_string_backend_plans_the_default_so_it_can_report_the_value() {
    for value in ["1", "true", "[\"alt\"]"] {
        let lint: toml::Table = toml::from_str(&format!("[python.python-types]\nbackend = {value}\n")).unwrap();
        let config = Config {
            lint,
            ..Config::default()
        };
        assert_eq!(planned(config), ["python-types"], "backend = {value}");
    }
}

#[test]
fn a_backend_whose_engine_this_run_lacks_is_an_error_naming_the_component() {
    let files = [DiscoveredFile {
        path: PathBuf::from("app.py"),
        language: Language::Python,
        config_id: 0,
    }];
    let configs = ConfigSet::single(with_backend("alt"));
    let no_components = ResolvedComponents::default();
    let (plans, errors, _) = plan_project_engines(
        &files,
        &configs,
        EngineSelection::new(&[], &[]),
        &no_components,
        &[],
        &alt_index(),
        None,
    );
    assert!(plans.is_empty());
    assert_eq!(
        errors.len(),
        1,
        "{:?}",
        errors.iter().map(|e| &e.message).collect::<Vec<_>>()
    );
    let message = &errors[0].message;
    assert!(
        message.contains("`alts` component") && message.contains("[components] disable"),
        "{message}"
    );

    let skip = ["alt".to_owned()];
    let (_, errors, _) = plan_project_engines(
        &files,
        &configs,
        EngineSelection::new(&[], &skip),
        &no_components,
        &[],
        &alt_index(),
        None,
    );
    assert!(errors.is_empty(), "a run that skipped the backend asked for that");
}

fn planned_all(config: Config, only: &[&str], index: &ComponentIndex) -> (usize, Vec<String>, Vec<String>) {
    let files = [DiscoveredFile {
        path: PathBuf::from("app.py"),
        language: Language::Python,
        config_id: 0,
    }];
    let only: Vec<String> = only.iter().map(|s| (*s).to_owned()).collect();
    let configs = ConfigSet::single(config);
    let components = ResolvedComponents::serving(0, Language::Python, vec![alt_component()]);
    let (plans, errors, skips) = plan_project_engines(
        &files,
        &configs,
        EngineSelection::new(&only, &[]),
        &components,
        &[],
        index,
        None,
    );
    (
        plans.len(),
        errors.into_iter().map(|e| e.message).collect(),
        skips.into_iter().map(|s| s.reason).collect(),
    )
}

#[test]
fn only_alt_over_another_backend_is_a_counted_skip_naming_why() {
    let (plans, errors, skips) = planned_all(with_backend("ty"), &["alt"], &alt_index());
    assert_eq!((plans, errors.len()), (0, 0));
    assert_eq!(
        skips,
        ["`--only alt` selects nothing here: `[python-types] backend` is \"ty\""]
    );
    assert!(
        !crate::is_withdrawal_reason(&skips[0]),
        "must be charged to --deny-skips"
    );
    let (_, _, skips) = planned_all(Config::default(), &["python-types"], &alt_index());
    assert_eq!(
        skips,
        ["`--only python-types` selects nothing here: `[python-types] backend` is unset"]
    );
}

#[test]
fn an_unrelated_only_or_a_satisfied_one_adds_no_skip() {
    let index = &alt_index();
    assert!(planned_all(with_backend("ty"), &["ruff"], index).2.is_empty());
    assert!(planned_all(with_backend("alt"), &["alt"], index).2.is_empty());
    assert!(planned_all(with_backend("ty"), &[], index).2.is_empty());
}

fn fake_index() -> ComponentIndex {
    let mut desc = alt_desc();
    desc.name = "fake".into();
    desc.selection = Some(WireSelection {
        table: "fake-types".into(),
        key: "backend".into(),
        value: "x".into(),
        default: true,
    });
    ComponentIndex {
        components: vec![poly_component_index::Component {
            name: "fakes".into(),
            engines: vec![desc],
            ..Default::default()
        }],
        ..ComponentIndex::default()
    }
}

#[test]
fn a_missing_default_engine_is_an_error_not_silence() {
    let lint: toml::Table = toml::from_str("[python.fake-types]\nbackend = \"x\"\n").unwrap();
    let config = Config {
        lint,
        ..Config::default()
    };
    let (_, errors, _) = planned_all(config, &[], &fake_index());
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert!(errors[0].contains("`fakes` component"), "{}", errors[0]);
}

#[test]
fn the_run_index_decides_what_is_claimed() {
    let files = [DiscoveredFile {
        path: PathBuf::from("app.py"),
        language: Language::Python,
        config_id: 0,
    }];
    let configs = ConfigSet::single(with_backend("alt"));
    let none = ResolvedComponents::default();
    let empty = ComponentIndex::default();
    let (plans, errors, _) = plan_project_engines(
        &files,
        &configs,
        EngineSelection::new(&[], &[]),
        &none,
        &[],
        &empty,
        None,
    );
    assert!(errors.is_empty(), "{errors:?}");
    assert_eq!(
        plans.len(),
        1,
        "no engine of this run's index claims `alt`, so the default reports it"
    );
}

/// A Python project check that shares the `python-types` selection with the real engines and sits behind its own
/// gate option.
struct Gated;

impl Engine for Gated {
    fn name(&self) -> &'static str {
        "gated-check"
    }
    fn languages(&self) -> &'static [Language] {
        &[Language::Python]
    }
    fn capabilities(&self) -> crate::engine::Capabilities {
        crate::engine::Capabilities {
            project: true,
            ..Default::default()
        }
    }
    fn version(&self) -> &str {
        "1"
    }
    fn project_analysis(&self) -> Option<&dyn ProjectAnalysis> {
        Some(self)
    }
}

impl ProjectAnalysis for Gated {
    fn project_inputs(&self) -> crate::engine::ProjectInputs {
        crate::engine::ProjectInputs {
            gate_key: Some("armed".to_owned()),
            ..Default::default()
        }
    }
    fn selection(&self) -> Option<poly_component_protocol::WireSelection> {
        Some(poly_component_protocol::WireSelection {
            table: "python-types".to_owned(),
            key: "backend".to_owned(),
            value: "gated".to_owned(),
            default: true,
        })
    }
}

#[test]
fn an_engine_behind_a_gate_that_is_off_never_reports_an_unavailable_backend() {
    let files = [DiscoveredFile {
        path: PathBuf::from("app.py"),
        language: Language::Python,
        config_id: 0,
    }];
    let plan_errors = |config: Config| {
        let configs = ConfigSet::single(config);
        let none = ResolvedComponents::default();
        let sources = sources(vec![Arc::new(Gated)]);
        let (_, errors, _) = plan_project_engines(
            &files,
            &configs,
            EngineSelection::new(&[], &[]),
            &none,
            &[],
            &alt_index(),
            Some(&sources),
        );
        errors.len()
    };
    let lint: toml::Table = toml::from_str("[python.python-types]\nbackend = \"alt\"\n").unwrap();
    let off = Config {
        lint,
        ..Config::default()
    };
    assert_eq!(
        plan_errors(off),
        1,
        "the unavailable `alt` is reported by the default engine only"
    );
}

#[test]
fn the_cache_key_tells_a_narrowed_check_from_a_full_one_and_targets_apart() {
    let plan = ProjectPlan {
        engine: Arc::new(alt_component()),
        source: None,
        config_id: 0,
        config: EngineConfig {
            globals: crate::config::GlobalDefaults::default(),
            indent_width: 4,
            options: toml::Table::new(),
        },
        language: Language::Python,
        ancestor: false,
    };
    let file = |name: &str| ProjectFile {
        path: PathBuf::from(name),
        language: Language::Python,
        content: Arc::from("x = 1\n"),
    };
    let files = [file("/r/a.py"), file("/r/b.py")];
    let environment = ProjectEnvironment::default();
    let key = |targets: Option<&[PathBuf]>| cache_key(&plan, Path::new("/r"), &files, targets, &environment);
    let (a, b) = ([PathBuf::from("/r/a.py")], [PathBuf::from("/r/b.py")]);
    assert_ne!(
        key(None),
        key(Some(&a)),
        "a narrowed result must never answer a full run"
    );
    assert_ne!(key(Some(&a)), key(Some(&b)), "nor a run that names other files");
    assert_eq!(key(Some(&a)), key(Some(&a)));
}

/// A project check that reports one finding per file it is asked about, and counts its runs.
struct Counting {
    runs: Arc<std::sync::atomic::AtomicUsize>,
    /// How many runs were handed a directory for the engine's own cache.
    engine_caches: Arc<std::sync::atomic::AtomicUsize>,
}

impl Engine for Counting {
    fn name(&self) -> &'static str {
        "counting"
    }

    fn languages(&self) -> &'static [Language] {
        &[Language::Python]
    }

    fn capabilities(&self) -> crate::engine::Capabilities {
        crate::engine::Capabilities {
            lint: false,
            format: false,
            fix: false,
            project: true,
        }
    }

    fn version(&self) -> &str {
        "1"
    }

    fn project_analysis(&self) -> Option<&dyn ProjectAnalysis> {
        Some(self)
    }
}

impl ProjectAnalysis for Counting {
    fn project_check(&self, req: &ProjectRequest<'_>) -> anyhow::Result<Vec<(PathBuf, Vec<Diagnostic>)>> {
        self.runs.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        if req.cache.is_some() {
            self.engine_caches.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }
        Ok(req
            .files
            .iter()
            .filter(|file| req.targets.is_none_or(|targets| targets.contains(&file.path)))
            .map(|file| {
                let finding =
                    Diagnostic::new("counting", crate::engine::Severity::Error, "counted").with_code("C1".to_owned());
                (file.path.clone(), vec![finding])
            })
            .collect())
    }
}

/// A checkout under `parent` holding `a.py` and `b.py`, a project check over it, and a result cache
/// shared by every checkout of the test.
struct Checked {
    runs: Arc<std::sync::atomic::AtomicUsize>,
    engine_caches: Arc<std::sync::atomic::AtomicUsize>,
    plan: ProjectPlan,
    cache: Arc<dyn CacheStore>,
    _dir: tempfile::TempDir,
    dir: PathBuf,
}

impl Checked {
    fn new() -> Self {
        let dir = tempfile::tempdir().expect("tempdir");
        let cache = ResultCache::open(dir.path().join("cache"), true).expect("open the cache");
        Self::with_store(dir, Arc::new(cache))
    }

    fn with_store(dir: tempfile::TempDir, cache: Arc<dyn CacheStore>) -> Self {
        let runs = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let engine_caches = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let plan = ProjectPlan {
            engine: Arc::new(Counting {
                runs: Arc::clone(&runs),
                engine_caches: Arc::clone(&engine_caches),
            }),
            source: None,
            config_id: 0,
            config: EngineConfig {
                globals: crate::config::GlobalDefaults::default(),
                indent_width: 4,
                options: toml::Table::new(),
            },
            language: Language::Python,
            ancestor: false,
        };
        Self {
            runs,
            engine_caches,
            plan,
            cache,
            dir: std::path::absolute(dir.path()).expect("absolute"),
            _dir: dir,
        }
    }

    /// A checkout named `name`: a `.git` directory, `a.py` and `b.py`.
    fn checkout(&self, name: &str) -> PathBuf {
        let root = self.dir.join(name);
        std::fs::create_dir_all(root.join(".git")).expect("checkout");
        for file in ["a.py", "b.py"] {
            std::fs::write(root.join(file), "x = 1\n").expect("write");
        }
        root
    }

    fn files(root: &Path) -> Vec<ProjectFile> {
        ["a.py", "b.py"]
            .into_iter()
            .map(|name| ProjectFile {
                path: root.join(name),
                language: Language::Python,
                content: Arc::from("x = 1\n"),
            })
            .collect()
    }

    /// The paths `report_for` returned, spelled exactly as it returned them.
    fn report(&self, root: &Path, targets: Option<&[PathBuf]>) -> Vec<std::ffi::OsString> {
        let files = Self::files(root);
        let reported = report_for(
            &self.plan,
            root,
            &files,
            targets,
            &ProjectEnvironment::default(),
            &*self.cache,
        )
        .unwrap_or_else(|error| panic!("{}", error.message));
        let poly_engine_api::project::ProjectReport::Checked(reported) = reported else {
            panic!("the counting engine never declines a project");
        };
        let mut paths: Vec<_> = reported.into_iter().map(|(path, _)| path.into_os_string()).collect();
        paths.sort();
        paths
    }

    fn runs(&self) -> usize {
        self.runs.load(std::sync::atomic::Ordering::SeqCst)
    }
}

/// A full run's stored result answers a narrowed run (a pre-commit hook naming the staged files), and
/// the paths come back as the narrowed run spells its files, not as the full run did.
#[test]
fn a_full_result_answers_a_narrowed_run_in_the_runs_spelling() {
    let checked = Checked::new();
    let root = checked.checkout("repo");
    let full = checked.report(&root, None);
    assert_eq!(checked.runs(), 1);
    assert_eq!(full.len(), 2);

    let spelled = root.join(".");
    let targets = [spelled.join("a.py")];
    let narrowed = checked.report(&spelled, Some(&targets));
    assert_eq!(checked.runs(), 1, "the full run's result must answer the narrowed run");
    assert_eq!(
        narrowed,
        Checked::files(&spelled)
            .into_iter()
            .map(|file| file.path.into_os_string())
            .collect::<Vec<_>>()
    );
}

/// A narrowed result stored from one checkout answers the same narrowed run in another checkout of the
/// same files, with that checkout's paths.
#[test]
fn a_narrowed_result_replays_under_another_checkout() {
    let checked = Checked::new();
    let one = checked.checkout("one");
    let two = checked.checkout("two");
    assert_eq!(
        checked.report(&one, Some(&[one.join("a.py")])),
        [one.join("a.py").into_os_string()]
    );
    assert_eq!(checked.runs(), 1);

    let replayed = checked.report(&two, Some(&[two.join("a.py")]));
    assert_eq!(checked.runs(), 1, "the other checkout's narrowed result must answer");
    assert_eq!(replayed, [two.join("a.py").into_os_string()]);

    checked.report(&two, Some(&[two.join("b.py")]));
    assert_eq!(checked.runs(), 2, "a run naming other files is not answered by it");
}

/// A store that answers no `get` and fails every `put`, counting the attempts.
#[derive(Debug, Default)]
struct Unwritable {
    puts: std::sync::atomic::AtomicUsize,
}

impl CacheStore for Unwritable {
    fn get(&self, _ns: Namespace, _key: &poly_cache::CacheKey) -> Option<Vec<u8>> {
        None
    }

    fn put(&self, _ns: Namespace, _key: &poly_cache::CacheKey, _bytes: &[u8]) -> anyhow::Result<()> {
        self.puts.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        anyhow::bail!("the store is unreachable")
    }

    fn local(&self) -> Option<&poly_cache::LocalFastPath> {
        None
    }
}

/// A store without a directory still answers a repeated project check, and the engine is given no
/// cache directory of its own to write into.
#[test]
fn a_memory_store_answers_a_repeated_project_check_and_gives_the_engine_no_directory() {
    let store = Arc::new(poly_cache::MemoryStore::default());
    let checked = Checked::with_store(tempfile::tempdir().expect("tempdir"), store.clone());
    let root = checked.checkout("repo");
    let first = checked.report(&root, None);
    assert_eq!(store.len(), 1, "the result is kept in the store");
    assert_eq!(checked.report(&root, None), first);
    assert_eq!(checked.runs(), 1, "the second run is answered by the store");
    assert_eq!(
        checked.engine_caches.load(std::sync::atomic::Ordering::SeqCst),
        0,
        "a store with no local directory leaves the engine uncached"
    );
}

/// A store that cannot be written costs the cache and nothing else: the check runs every time and
/// reports what it always did.
#[test]
fn an_unwritable_store_leaves_the_project_check_correct_and_uncached() {
    let store = Arc::new(Unwritable::default());
    let checked = Checked::with_store(tempfile::tempdir().expect("tempdir"), store.clone());
    let root = checked.checkout("repo");
    let first = checked.report(&root, None);
    assert_eq!(first.len(), 2);
    assert_eq!(checked.report(&root, None), first);
    assert_eq!(checked.runs(), 2, "nothing was kept, so the check runs again");
    assert_eq!(
        store.puts.load(std::sync::atomic::Ordering::SeqCst),
        2,
        "each run tries to store its result"
    );
}

/// The local store hands the engine its directory, as before.
#[test]
fn the_local_store_gives_the_engine_a_cache_directory() {
    let checked = Checked::new();
    let root = checked.checkout("repo");
    checked.report(&root, None);
    assert_eq!(checked.engine_caches.load(std::sync::atomic::Ordering::SeqCst), 1);
}
