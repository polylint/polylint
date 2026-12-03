# 0095 — Read-Only Component Stores for Pre-Seeded Installs

- Status: Accepted
- Date: 2026-12-02
- Related: ADR 0039

## Context

A hermetic run installs components while building an image or a CI cache, then runs as another user with the store
mounted read-only. The component cache directory policy refuses that: a root must be owned by the current user and not
writable by group or others, and it is tightened to 0700 or refused. The policy exists because alef's verified stamp
trusts a library whose file identity is unchanged, so anyone who can write the directory can forge a library together
with a matching stamp. It cannot tell a directory another user can write from one that root owns and nobody else can
write. A `POLY_COMPONENT_CACHE` root also runs without the stamp, so a library was hashed again on each check.

## Decision

- **`POLY_COMPONENT_STORE=<dir>[:<dir>...]` names read-only stores**, split like `PATH`, searched in order before the
  writable cache. `HostOptions::with_stores` is the library form; the variable replaces it when set, as
  `POLY_COMPONENT_CACHE` replaces the cache root. Default behaviour is unchanged.
- **A stored component is verified, never trusted by location.** It is checked against the embedded lock (size,
  SHA-256, manifest, signature) by a manager that is offline, has no stamp and cannot install: its URL override names no
  scheme, so a damaged object cannot be reinstalled over a `file://` lock URL. Nothing in a store is created,
  tightened or written by poly. alef's best-effort last-use marker (`<sha>.used`) is written only where the process
  can write, which an unprivileged user on a root-owned store cannot.
- **A store is vetted by who can replace it.** On Unix the store, each parent of its resolved path, the `sha256`
  directory and every file and directory of a component's object must be owned by the current user or root and not
  writable by group or others; a symlink or special file in an object is refused. This extends the existing policy to
  root-owned and read-only locations; only a writable location (the cache) keeps the ownership and 0700 policy.
- **The decisions below were not settled by the owner, and take the conservative option:**
  - A store whose directory or parent fails the vetting stops `ComponentHost::new` with an error, not a warning: a
    typo or a writable mount is a misconfiguration to fix.
  - A component whose copy in a store fails vetting or verification is unavailable (`VerifyFailed`, shown as
    `corrupt`), and is neither loaded from nor replaced by the cache or the network. A hermetic image must fail,
    not quietly download.
  - A sticky world-writable parent such as `/tmp` is refused like any other parent writable by others.
  - Group-writable counts as writable by others for every checked path, though the issue names only others.
  - A store wins over the cache; the first store holding the component wins over later ones. A component absent from
    every store comes from the writable cache and installs there.
  - The writable cache is still resolved (created 0700 when absent) so installs keep working, but a host with a store
    also starts when the cache cannot be created or fails the ownership check (a read-only or root-owned home): nothing
    served from that cache is then read, and a component no store holds stays unavailable instead of being installed. A
    deployment that installs at runtime, with no writable home, still sets `POLY_COMPONENT_CACHE`.
  - `remove` and `prune` act on the writable cache only; poly never deletes from a store.
- **The digest is computed once per process.** The answer for a component is memoised per host, so a store's library
  is hashed once and the load reuses alef's own per-process verified copy. Under a `POLY_COMPONENT_CACHE` override
  `check_cache` hashes a library once; loading it is verified by alef separately.
- **`poly components status` and `list` name the serving root**: each row carries `root` (`kind` `store` or `cache`
  and `path`), and the stores are listed beside the cache root. The JSON document gains fields and keeps its schema
  version.

## Consequences

- Good, because a pre-seeded, root-owned image serves an unprivileged user without writing anywhere, and the threat
  model of the cache policy holds: nothing another unprivileged user can modify is loaded without verification.
- Good, because a tampered library in a store is rejected by hash verification on first use.
- Bad, because a store pays one full hash per component per process, as no stamp can be trusted there.
- Bad, because an overridden cache root still hashes a library in `check_cache` and again in alef's load.
- Neutral, because the vetting is Unix only; elsewhere the stores are verified but not permission-checked.
