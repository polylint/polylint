# 0083 — Sandbox Mode: No Subprocess, No Network

- Status: Accepted
- Date: 2026-12-02
- Related: ADR 0059, ADR 0018, ADR 0020

## Context

ADR 0059 withholds the exec-capable keys of an untrusted `poly.toml`, and names what stays outside that model: a bare
`bin` looked up on `PATH`, `install = "auto"` downloads of catalog releases, an enabled catalog tool reading its own
repository config, and toolchains honouring a repository's `rust-toolchain.toml`. Other repository-controlled
behaviour is reachable from an untrusted config too: `[discovery] max_file_size = 0` removes the size cap, recipe
preparation can run `helm dependency build` against repository-declared chart repositories, and a remote `extends`
base is fetched by the CLI's resolver.

That is the right default for a developer's machine. A CI job linting a contribution from a stranger, a long-running
host such as `poly mcp`, and an embedding in a privileged process need the stricter guarantee that nothing from the
repository decides what runs or what is fetched.

## Decision

A single mode, `--sandbox` / `POLY_SANDBOX=1`, stricter than trust and independent of the trust store. It is a
process-wide switch in `poly-config` (`sandbox::enabled`), set by the front end like `--offline` and `--trust`, so
every layer that spawns, fetches or sizes a run reads one answer. It implies:

- **No network.** `network::offline()` is true, so `--offline` applies in full.
- **No subprocess.** The planner leaves out every engine that starts a program: native toolchains (`gofmt`, `shfmt`,
  `shellcheck`, `rustfmt`, ...) are not registered (`registry::sandboxed_engines_for`), and no catalog tool is planned
  whatever `[tools]` enables or `install` says. The whole-project phase is not lowered (lowering runs `skip`/`only`
  guards) and reports `skipped (sandbox)` where an untrusted repository reports `skipped (untrusted)`. `poly hooks
  run` and the installed `hook-impl` refuse. Discovery does not ask `git` which conditionally pruned directories
  hold tracked files, so those directories stay pruned.
- **In-process engines only.** Components are loaded only from what is already installed; with the network off a
  component that is absent is skipped with its usual reason and never downloaded.
- **Every repository is untrusted.** The trust gate runs whatever the process trust mode is, never consults the store,
  and `--trust` / `POLY_TRUST` do not lift it. A local `extends` base outside the repository is refused, and a remote
  one is an error naming sandbox mode, whether or not a source cache holds it.
- **Operator caps a repository cannot loosen.** `POLY_MAX_FILE_SIZE` (bytes) bounds `[discovery] max_file_size` from
  above and replaces a configured `0`; sandbox mode without the variable bounds it by the 32 MiB default. `POLY_JOBS`
  bounds the worker count of a run and replaces an unset `--jobs`. Both are lower bounds on strictness, not a second
  tuning surface: a value that is unset, zero or not a number is ignored. Outside sandbox mode they still apply when
  set.

**Coverage loss is reported, not hidden.** A file whose only lint engines were native or catalog tools is skipped with
the reason `sandbox` (`poly_config::sandbox::SANDBOX_SKIP`). It leaves the `checked` count, appears in the `skipped`
payload and is charged to `--deny-skips` and `--max-skips`, since it is a limit of the environment rather than an
instruction from the caller (`Withdrawal::Sandbox`). A file that in-process engines still cover is linted, as before.
`poly fmt` formats with the in-process formatters only.

The default is unchanged; without the flag a repository behaves as before.

## Consequences

- A sandboxed run linting Shell, or a language whose only linter is an external tool, reports those files as skipped;
  a gate that must see them passes `--deny-skips` and fails closed.
- The findings cap and wall-clock deadline the operator may also want are not part of this decision: no run-level
  deadline or findings cap exists yet to bound from above.
- Components arrive from a pre-seeded verified store once one exists; until then a sandboxed run uses the components
  already installed and never installs one.
- `--sandbox` is not an MCP tool parameter: `poly --sandbox mcp` or `POLY_SANDBOX=1` applies to the whole server.

## Alternatives considered

- **Extend ADR 0059's trust model.** Trust asks whether the user vouches for a repository; sandbox asks for no
  program at all, a different question with no record to write.
- **Refuse the run when a repository asks for something sandbox forbids.** It would make a hostile config a way to
  deny linting its own tree; skipping with a reason keeps the rest of the run and the verdict honest.
- **Run tools in an OS sandbox.** Platform-specific, and a subprocess whose behaviour poly cannot audit remains.
