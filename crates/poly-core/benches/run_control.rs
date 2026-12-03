//! The per-file cancellation checkpoint's cost when a run sets no deadline (ADR 0100).
//!
//! `RunControl::check` is one relaxed-ordered atomic load plus an `Option` match when no deadline
//! is set. This bench records that number so a later change to the checkpoint can be compared
//! against it, as the #194 benchmark plan asks.
//!
//! Run with: `cargo bench -p poly-core --bench run_control`.

use std::hint::black_box;

use criterion::{Criterion, criterion_group, criterion_main};
use poly_config::run_control::RunControl;

fn checkpoint(c: &mut Criterion) {
    let control = RunControl::default();
    c.bench_function("checkpoint/no_deadline", |b| {
        b.iter(|| black_box(control.check()).is_ok());
    });
}

criterion_group!(benches, checkpoint);
criterion_main!(benches);
