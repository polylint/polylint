# 0096 — Pluggable Artifact Source for Component Installs

- Status: Accepted
- Date: 2026-12-02
- Related: ADR 0020

## Context

Where a component archive's bytes come from was configurable only by `POLY_COMPONENT_MIRROR`, an origin rewrite, and
by `poly components import`, a CLI step. A host that holds archives in a directory, an object store or behind its own
authentication could not supply them. Downloading, verification and installation live in `alef-component-runtime`'s
`ComponentManager`.

## Decision

- **`ArtifactSource` is a byte transport only.** `fetch(&ArtifactRequest) -> anyhow::Result<Box<dyn Read + Send>>`;
  the request carries the component id, version, lock URL, SHA-256 and size. It is sync, because the installer runs in
  the pre-plan pass.
- **The host installs through alef's verified path, with no upstream change.** `ComponentHost::ensure` fetches from the
  source and feeds the stream to `ArtifactCache::install_from_reader`, the call `poly components import` already uses.
  Size, SHA-256, signature and manifest are checked after the stream is fully received, before anything is installed.
  The connector or prefetch that follows finds the component cached.
- **Trust is unchanged.** The lock and the embedded signing keys decide what is acceptable.
- **A source is called only when an install is about to happen**: never offline, never under `install = never`, never
  for a component whose cached copy is intact. A corrupt cached copy is repaired from the source.
- **Failures keep their categories.** A fetch error is `download_failed`; a verification failure is `verify_failed`; a
  source that wraps `ComponentError::Offline` is `offline`.
- **In-tree sources are `DirSource` and `OfflineSource`.** `DirSource` reads `<dir>/<last segment of the lock URL>`
  (query and fragment dropped) and refuses a name that is empty, `.`, `..` or holds a separator, backslash or colon.
- **The container is `HostOptions::artifact_source`**, an `Option<Arc<dyn ArtifactSource>>`. The per-run container of
  #241 is not merged; the field moves there when it is. `None` is the default and keeps alef's own download
  (and `POLY_COMPONENT_MIRROR`) untouched, so there is no `HttpSource` type: reimplementing the download would
  duplicate alef's TLS, retry and progress behaviour and risk drifting from it. A source that wants HTTP with the
  mirror rewrite can call `poly_config::network::component_url` itself.
- **The `poly` CLI sets no source.** It keeps constructing the default host; exposing a directory source on the command
  line is a separate change, since `poly components import` already covers a one-off seed.
- **The request type is `#[non_exhaustive]`** so fields can be added without a semver break.

## Consequences

- An embedder can install and load components with zero network access.
- The host's install path gains one step before the connector; the connector, slots, stores and the load gate are
  untouched, so changes to where installed components are read from (such as read-only stores) compose with it.
