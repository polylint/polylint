# 0114 — Raise the Core Ceiling to 25 MiB for ureq 3.6's aws-lc-rs

- Status: Accepted
- Date: 2026-12-08
- Amends: ADR 0065

## Context

ADR 0065 ships the core (`--profile core`, fat LTO, one codegen unit, stripped, `opt-level = 3`)
under a 22 MiB ceiling (23,068,672 bytes), measured on `x86_64-unknown-linux-gnu`. The gate last
passed at 22,806,608 bytes, about 256 KiB of headroom.

The 0.38.0 dependency refresh moves `ureq` 3.5.2 to 3.6.0. `ureq` 3.5.2's `rustls` feature enables
`rustls/ring`; 3.6.0's `rustls` feature enables `rustls/aws-lc-rs` instead. aws-lc-sys is a C
crypto library, and the core links it through `alef-component-runtime`'s component fetch and
`poly-core`'s grammar fetch.

Stripped `x86_64-unknown-linux-gnu` core, measured with `cargo zigbuild` against the same command
the gate runs and confirmed by CI's own measurement:

| Commit | Change | Bytes |
| --- | --- | ---: |
| `dcafd754` | before the refresh (`ureq` 3.5.2) | 22,688,696 |
| `58067eca` | 0.38.0 with the refresh (`ureq` 3.6.0) | 24,895,920 |
| `e93c7870` | plus the alef 0.135.2 component runtime | 24,961,912 |

The refresh adds 2,207,224 bytes, and CI measures the current core at 24,961,912 bytes, 1,893,240
over the ceiling. Neither engine dependency is involved: `mago` is not in the core graph (PHP is a
component) and `jsonschema` is only a dev-dependency of `poly-cli`.

## Decision

- **Raise the ceiling to 25 MiB (26,214,400 bytes)** in `mise run check:core-size`, the `core
  under 25 MiB` CI job, the publish workflow's required-check list and its shipped-binary assertion,
  leaving about 1.25 MB of headroom.
- **Keep `ureq` 3.6.0.** Holding 3.5.2 would restore `ring` but drop the provider change upstream
  made deliberately, including its crypto and verification fixes.
- **The next growth over 25 MiB does not raise the ceiling.** The fetch transport moves to
  provider-less `rustls` with `ring` installed at startup, or the fetch leaves the core, per the
  component rule in ADR 0039 and ADR 0043.

## Considered Options

- **Hold `ureq` at 3.5.2.** Keeps the 22 MiB ceiling and `ring`, but pins a network client two patch
  releases back, against the dependency-refresh rule.
- **Build `ureq` 3.6 provider-less with `ring` installed at startup.** Restores about 2.2 MB and
  keeps 3.6, but needs a provider install in `poly-cli` and `alef-component-runtime`, which is a
  separate change than the release that needs it.

## Consequences

- Good, because the release ships the refreshed HTTP/TLS stack and the gate still catches growth
  against a measured number.
- Bad, because the core download grows by about 2.2 MB, from 22.8 MB to 24.9 MB on Linux.
- Bad, because aws-lc-sys also lengthens the core build; the size gate remains the authority.

## Confirmation

`mise run check:core-size` builds `x86_64-unknown-linux-gnu` and the `core under 25 MiB` job fails
above 26,214,400 bytes; the publish workflow checks the shipped binary against the same ceiling.
The measurement above was reproduced with
`cargo zigbuild --locked --profile core -p poly-cli --no-default-features --features core --target x86_64-unknown-linux-gnu`
and matches CI's 24,961,912 bytes.
