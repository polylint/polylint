//! Build-shape-independent behaviour: the types a host stores, and the refusals that need no engine.
//!
//! These run under every feature shape, `--no-default-features` included.

use poly_frontend_api::wire::{InstallMode, OnMissingMode, RunCall, RunRequest};
use polylint_sdk::{Linter, TrustMode};
use polylint_service::{Error, RunFuture, RunService};
use tower::Service;

fn linter() -> Linter {
    Linter::builder(TrustMode::Unenforced).offline(true).build()
}

/// The option an unrepresentable call is refused with.
async fn refusal(call: RunCall) -> &'static str {
    let mut service = RunService::lint(linter());
    match service.call(call).await {
        Err(Error::Unsupported { option }) => option,
        other => panic!("expected Error::Unsupported, got {other:?}"),
    }
}

/// The types a host stores in a task and shares across connections.
#[test]
fn the_service_and_its_future_cross_tasks() {
    fn assert_send_sync_clone<T: Send + Sync + Clone>() {}
    fn assert_send<T: Send>() {}

    assert_send_sync_clone::<RunService>();
    assert_send::<RunFuture>();
}

/// Every wire field the adapter cannot map is refused by the name the caller wrote, instead of
/// being dropped from a run that then looks complete.
#[tokio::test]
async fn every_unrepresentable_wire_option_is_refused_by_name() {
    let request = |request: RunRequest| RunCall {
        request,
        ..RunCall::default()
    };
    let calls = [
        (
            RunCall {
                workspace: true,
                ..RunCall::default()
            },
            "workspace",
        ),
        (
            request(RunRequest {
                include_excluded: true,
                ..RunRequest::default()
            }),
            "include_excluded",
        ),
        (
            request(RunRequest {
                fix_generated: true,
                ..RunRequest::default()
            }),
            "fix_generated",
        ),
        (
            request(RunRequest {
                show_suppressed: true,
                ..RunRequest::default()
            }),
            "show_suppressed",
        ),
        (
            request(RunRequest {
                unsafe_fixes: true,
                ..RunRequest::default()
            }),
            "unsafe_fixes",
        ),
        (
            request(RunRequest {
                install: InstallMode::Auto,
                ..RunRequest::default()
            }),
            "install",
        ),
        (
            request(RunRequest {
                on_missing: Some(OnMissingMode::Skip),
                ..RunRequest::default()
            }),
            "on_missing",
        ),
    ];

    for (call, option) in calls {
        assert_eq!(refusal(call).await, option);
    }
}
