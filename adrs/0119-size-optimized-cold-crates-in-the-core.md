# 0119 — Optimize the Core's Once-per-Run Crates for Size

- Status: Accepted
- Date: 2027-01-02
- Amends: ADR 0065, ADR 0114

## Context

The 0.41.0 release stopped at the size gate: the `x86_64-unknown-linux-gnu` core was 26,231,544 bytes, 17,144 over the
25 MiB ceiling. The core links two crypto libraries, `ring` and the `aws-lc-rs` that `ureq` enables by default. CI had passed the same commit at 26,099,360 bytes, because its build lacks the component lock and the dependency
list that a release embeds.

ADR 0114 rules out a higher ceiling and names the next step: a provider-less `rustls` with `ring`. That is not possible
yet, because every published `alef-component-runtime` (1.6.0 included) depends on `ureq` with its default features.

## Decision

- **The crates that run once per invocation build at `opt-level = "s"`** in `[profile.core]`: argument parsing,
  configuration, schemas, TLS and downloads. Everything else stays at 3, so ADR 0065's fast hot path stands.
- **A crate on the per-file path never joins that list.**
- **`mise run check:core-size` holds a binary it builds to 256 KiB less than the ceiling**, the room the release needs
  for what it embeds. The shipped binary is still checked against 25 MiB.
- The ceiling does not move, and ADR 0114's provider change still applies once `alef-component-runtime` allows it.

## Consequences

- Good, because the core shrinks from 26,040,736 to 21,847,368 bytes, with the same CPU time for a cold lint and a cold
  format (`docs/size-baseline.md`).
- Good, because CI fails before a tag does.
- Bad, because the list is kept by hand.
