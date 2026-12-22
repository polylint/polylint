//! The adapter's replies are the wire replies built from the same SDK run.

mod common;

use std::path::Path;
use std::time::Duration;

use poly_frontend_api::wire::{RunCall, RunReply, RunRequest};
use polylint_sdk::{FormatRequest, LintRequest, Linter, TrustMode};
use polylint_service::RunService;
use tower::{Service, ServiceBuilder, ServiceExt};

fn linter() -> Linter {
    Linter::builder(TrustMode::Unenforced).offline(true).build()
}

/// A wire call over `root`, pinned to `config` and bypassing the cache.
fn call(root: &Path, config: &Path, apply: bool) -> RunCall {
    RunCall {
        request: RunRequest {
            paths: vec![common::wire_path(root)],
            config: Some(common::wire_path(config)),
            no_cache: true,
            ..RunRequest::default()
        },
        apply,
        workspace: false,
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn lint_replies_match_the_direct_sdk_run() {
    let project = common::project(&[
        ("src/unused.py", "import os\n\nvalue = 1\n"),
        ("src/clean.py", "value = 2\n"),
    ]);
    let (_config_dir, config) = common::config();
    let linter = linter();

    let mut service = ServiceBuilder::new()
        .timeout(Duration::from_secs(120))
        .concurrency_limit(4)
        .service(RunService::lint(linter.clone()).with_root(project.path()));

    let reply: RunReply = service
        .ready()
        .await
        .expect("a ready service")
        .call(call(project.path(), &config, false))
        .await
        .expect("the lint run");

    let direct = linter
        .lint(
            LintRequest::new([project.path()])
                .root(project.path())
                .config(&config)
                .no_cache(true),
        )
        .expect("the direct lint run");
    let expected = poly_host_services::lint_reply(&direct, None).expect("the direct reply");

    assert_eq!(reply.document, expected.document);
    assert_eq!(reply.json, expected.json);
    assert_eq!(reply.toon, expected.toon);
    assert_eq!(reply.is_error, expected.is_error);
    assert!(
        direct.results.iter().any(|result| !result.diagnostics.is_empty()),
        "the fixture proves a finding survives the adapter"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn format_replies_match_the_direct_sdk_run() {
    let project = common::project(&[("src/unformatted.py", "x  =  1\n"), ("src/clean.py", "y = 2\n")]);
    let (_config_dir, config) = common::config();
    let linter = linter();

    let mut service = ServiceBuilder::new()
        .timeout(Duration::from_secs(120))
        .concurrency_limit(4)
        .service(RunService::format(linter.clone()).with_root(project.path()));

    let reply: RunReply = service
        .ready()
        .await
        .expect("a ready service")
        .call(call(project.path(), &config, false))
        .await
        .expect("the format run");

    let direct = linter
        .format(
            FormatRequest::new([project.path()])
                .root(project.path())
                .config(&config)
                .no_cache(true),
        )
        .expect("the direct format run");
    let expected = poly_host_services::format_reply(&direct, None).expect("the direct reply");

    assert_eq!(reply.document, expected.document);
    assert_eq!(reply.json, expected.json);
    assert_eq!(reply.toon, expected.toon);
    assert_eq!(reply.is_error, expected.is_error);
    assert!(
        direct.results.iter().any(|result| result.changed),
        "the fixture proves a change survives the adapter"
    );
    assert_eq!(
        std::fs::read_to_string(project.path().join("src/unformatted.py")).unwrap(),
        "x  =  1\n",
        "a dry run writes nothing"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn max_skips_reaches_the_reply_verdict() {
    // Zig has no lint backend, so its file is a charged skip: a zero budget fails the verdict,
    // and no budget leaves it alone.
    let project = common::project(&[("main.zig", "pub fn main() void {}\n")]);
    let (_config_dir, config) = common::config();
    let mut service = RunService::lint(linter()).with_root(project.path());

    let mut strict = call(project.path(), &config, false);
    strict.request.max_skips = Some(0);
    let reply: RunReply = service.call(strict).await.expect("the lint run");
    assert_eq!(reply.document["summary"]["skipped"], 1, "{}", reply.document);
    assert!(
        reply.is_error,
        "a charged skip over a zero budget fails: {}",
        reply.document
    );

    let relaxed = call(project.path(), &config, false);
    let reply: RunReply = service.call(relaxed).await.expect("the lint run");
    assert!(
        !reply.is_error,
        "an unset budget accepts the same skip: {}",
        reply.document
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_completed_call_leaves_the_service_usable() {
    let project = common::project(&[("src/app.py", "value = 1\n")]);
    let (_config_dir, config) = common::config();
    let linter = linter();

    let mut service = ServiceBuilder::new()
        .timeout(Duration::from_secs(120))
        .concurrency_limit(1)
        .service(RunService::lint(linter.clone()).with_root(project.path()));

    for _ in 0..2 {
        let reply: RunReply = service
            .ready()
            .await
            .expect("a ready service")
            .call(call(project.path(), &config, false))
            .await
            .expect("a repeated lint run");
        assert_eq!(reply.document["summary"]["checked"], 1, "{}", reply.document);
    }
}
