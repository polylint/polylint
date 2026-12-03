use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Barrier};
use std::thread;

use super::*;
use crate::{network, overrides, trust};

fn layer(text: &str) -> toml::Table {
    overrides::parse_set(text).expect("valid --set")
}

/// What one run reads through the statics' readers.
fn observed() -> (TrustMode, bool, Option<toml::Table>) {
    (
        trust::mode(),
        network::offline(),
        overrides::run_overrides().map(|table| table.as_ref().clone()),
    )
}

#[test]
fn the_builder_defaults_offline_off_and_no_overrides() {
    let context = RunContext::builder(TrustMode::Enforce).build();
    assert_eq!(context.trust(), TrustMode::Enforce);
    assert!(!context.offline());
    assert!(context.overrides().is_none());
}

#[test]
fn a_context_built_with_workers_carries_a_process_worker_budget() {
    let context = RunContext::builder(TrustMode::Enforce).workers(2).build();
    assert!(context.worker_budget().is_some(), "`.workers(2)` asks for a budget");
}

#[test]
fn later_override_layers_win_over_earlier_ones() {
    let context = RunContext::builder(TrustMode::Unenforced)
        .overrides([layer("commit.preset=a"), layer("discovery.force_exclude=true")])
        .overrides([layer("commit.preset=b")])
        .build();
    let table = context.overrides().expect("overrides");
    assert_eq!(table["commit"]["preset"].as_str(), Some("b"));
    assert_eq!(table["discovery"]["force_exclude"].as_bool(), Some(true));
}

#[test]
fn an_entered_context_answers_the_readers_until_the_guard_drops() {
    let outside = observed();
    let context = Arc::new(
        RunContext::builder(TrustMode::TrustAll)
            .offline(true)
            .overrides([layer("commit.preset=entered")])
            .build(),
    );
    {
        let _entered = context.enter();
        let (mode, offline, overrides) = observed();
        assert_eq!(mode, TrustMode::TrustAll);
        assert!(offline);
        assert_eq!(
            overrides.expect("overrides")["commit"]["preset"].as_str(),
            Some("entered")
        );
    }
    assert_eq!(observed(), outside, "the guard restores the process answers");
}

#[test]
fn entering_a_context_nests_and_restores_the_outer_one() {
    let outer = Arc::new(RunContext::builder(TrustMode::Enforce).build());
    let inner = Arc::new(RunContext::builder(TrustMode::TrustAll).build());
    let _outer = outer.enter();
    {
        let _inner = inner.enter();
        assert_eq!(trust::mode(), TrustMode::TrustAll);
    }
    assert_eq!(trust::mode(), TrustMode::Enforce);
}

#[test]
fn leaving_clears_the_pinned_context_until_the_guard_drops() {
    let outside = observed();
    let context = Arc::new(RunContext::builder(TrustMode::TrustAll).offline(true).build());
    let _entered = context.enter();
    {
        let _left = RunContext::leave();
        assert_eq!(observed(), outside, "reads answer the process statics while left");
    }
    assert_eq!(
        trust::mode(),
        TrustMode::TrustAll,
        "the guard restores the entered context"
    );
}

#[test]
fn leaving_with_nothing_pinned_restores_nothing() {
    let outside = observed();
    {
        let _left = RunContext::leave();
        assert_eq!(observed(), outside);
    }
    assert_eq!(observed(), outside);
}

#[test]
fn from_process_snapshots_the_process_state_and_default_matches_it() {
    let snapshot = RunContext::from_process();
    assert_eq!(snapshot.trust(), trust::process_mode());
    assert_eq!(snapshot.offline(), network::process_offline());
    assert_eq!(
        snapshot.overrides().cloned(),
        overrides::process_overrides().map(|table| table.as_ref().clone())
    );
    let default = RunContext::default();
    assert_eq!(default.trust(), snapshot.trust());
    assert_eq!(default.offline(), snapshot.offline());
}

#[test]
fn with_control_replaces_the_stop_handle_and_keeps_the_snapshot() {
    let snapshot = RunContext::from_process();
    let control = RunControl::default();
    let context = snapshot.with_control(control.clone());
    assert_eq!(context.trust(), snapshot.trust());
    assert_eq!(context.offline(), snapshot.offline());
    assert_eq!(context.overrides(), snapshot.overrides());
    assert_eq!(context.control().check(), Ok(()));
    control.cancel();
    assert_eq!(context.control().check(), Err(Stopped::Cancelled));
    assert_eq!(
        snapshot.control().check(),
        Ok(()),
        "the context it was cloned from keeps its own handle"
    );
}

#[test]
fn overlapping_runs_each_read_their_own_context() {
    let barrier = Arc::new(Barrier::new(2));
    let runs = [
        (TrustMode::Enforce, true, "commit.preset=one"),
        (TrustMode::TrustAll, false, "commit.preset=two"),
    ];
    let handles: Vec<_> = runs
        .into_iter()
        .map(|(mode, offline, set)| {
            let barrier = Arc::clone(&barrier);
            thread::spawn(move || {
                let context = Arc::new(
                    RunContext::builder(mode)
                        .offline(offline)
                        .overrides([layer(set)])
                        .build(),
                );
                let _entered = context.enter();
                barrier.wait();
                let seen = observed();
                barrier.wait();
                (seen, set)
            })
        })
        .collect();
    for handle in handles {
        let ((mode, offline, overrides), set) = handle.join().expect("run thread");
        let expected = runs.iter().find(|run| run.2 == set).expect("run");
        assert_eq!((mode, offline), (expected.0, expected.1));
        assert_eq!(overrides, Some(layer(set)));
    }
}

#[test]
fn a_pinned_thread_keeps_its_context_and_other_threads_stay_unpinned() {
    let context = Arc::new(RunContext::builder(TrustMode::Enforce).offline(true).build());
    let process = observed();
    let pinned = thread::spawn(move || {
        pin(context);
        (trust::mode(), network::offline())
    })
    .join()
    .expect("pinned thread");
    assert_eq!(pinned, (TrustMode::Enforce, true));
    assert_eq!(observed(), process);
}

/// A source is read once per context and clones share that answer, so a host
/// that generates packs at start-up does not regenerate them per language.
#[test]
fn the_rule_pack_source_is_read_once_and_shared_by_clones() {
    #[derive(Debug)]
    struct Counting(AtomicUsize);

    impl crate::RulePackSource for Counting {
        fn packs(&self) -> anyhow::Result<Vec<crate::RulePack>> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Ok(vec![crate::RulePack::new(
                "host",
                ["id: host-rule\nlanguage: rust\n".to_owned()],
            )])
        }
    }

    let source = Arc::new(Counting(AtomicUsize::new(0)));
    let context = RunContext::builder(TrustMode::Enforce)
        .rule_pack_source(Arc::clone(&source) as Arc<dyn crate::RulePackSource>)
        .build();
    let clone = context.clone();
    assert_eq!(context.rule_packs().unwrap()[0].id, "host");
    assert_eq!(clone.rule_packs().unwrap()[0].id, "host");
    assert_eq!(
        source.0.load(Ordering::SeqCst),
        1,
        "the source is read once per context"
    );
}

/// With no source, a context carries no packs — the default directory loading is unchanged.
#[test]
fn a_context_without_a_source_has_no_rule_packs() {
    let context = RunContext::builder(TrustMode::Enforce).build();
    assert!(context.rule_pack_source().is_none());
    assert!(context.rule_packs().unwrap().is_empty());
}

#[test]
fn a_failing_source_reports_its_error_and_caches_it() {
    #[derive(Debug)]
    struct Failing(AtomicUsize);

    impl crate::RulePackSource for Failing {
        fn packs(&self) -> anyhow::Result<Vec<crate::RulePack>> {
            self.0.fetch_add(1, Ordering::SeqCst);
            anyhow::bail!("the host generator does not know this language")
        }
    }

    let source = Arc::new(Failing(AtomicUsize::new(0)));
    let context = RunContext::builder(TrustMode::Enforce)
        .rule_pack_source(Arc::clone(&source) as Arc<dyn crate::RulePackSource>)
        .build();
    let error = context.rule_packs().expect_err("the source failed");
    assert!(error.to_string().contains("does not know this language"), "{error}");
    let _ = context.rule_packs();
    assert_eq!(source.0.load(Ordering::SeqCst), 1, "a failure is cached too");
}

/// A per-run service is stored by type: two runs do not see each other's, and a second of the same
/// type replaces the first rather than piling up.
#[test]
fn a_service_is_read_back_by_its_type_and_replaced_not_duplicated() {
    let context = RunContext::builder(TrustMode::Enforce)
        .service(Arc::new("first".to_owned()))
        .build();
    assert_eq!(context.service::<String>(), Some(&"first".to_owned()));
    assert!(context.service::<u32>().is_none(), "another type is a different slot");

    let replaced = RunContext::builder(TrustMode::Enforce)
        .service(Arc::new("first".to_owned()))
        .service(Arc::new("second".to_owned()))
        .build();
    assert_eq!(replaced.service::<String>(), Some(&"second".to_owned()));

    let other = RunContext::builder(TrustMode::Enforce).build();
    assert!(other.service::<String>().is_none());
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Seam {
    name: String,
    count: u32,
}

#[test]
fn an_extension_composes_across_builder_calls_and_reads_back_by_type() {
    let context = RunContext::builder(TrustMode::Enforce)
        .extension_with::<Seam>(|seam| seam.name = "first".to_owned())
        .extension_with::<Seam>(|seam| seam.count = 3)
        .build();
    assert_eq!(
        context.extension::<Seam>(),
        Some(&Seam {
            name: "first".to_owned(),
            count: 3
        })
    );
    assert!(context.extension::<u8>().is_none());
    assert!(RunContext::from_process().extension::<Seam>().is_none());
}

#[test]
fn current_answers_the_pinned_context_and_nothing_once_it_is_left() {
    assert!(RunContext::current().is_none());
    let context = Arc::new(RunContext::builder(TrustMode::Enforce).build());
    let _entered = context.enter();
    assert!(Arc::ptr_eq(&RunContext::current().expect("pinned"), &context));
    let _left = RunContext::leave();
    assert!(RunContext::current().is_none());
}
