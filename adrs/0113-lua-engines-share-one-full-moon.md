# 0113 — Lua Engines Share One `full_moon`

- Status: Accepted
- Date: 2026-12-04
- Amends: [0069](0069-lua-engines-stylua-and-selene.md)

## Context

ADR 0069 pinned `selene-lib` 0.31.0 and recorded that it built on `full_moon` 2.2.0 while `stylua` 2.6.0 built on
`full_moon` 3.0.0, so the two engines did not share a parser and cargo kept both: selene reached its parser through
a `full_moon_2` alias. That was true of those releases.

The 0.37.0 dependency refresh moves `selene-lib` to 0.33.0, which builds on `full_moon` 3.x. Both engines now resolve
the workspace's one exact-pinned `full_moon` copy (`full_moon = "=3.1.0"`), and the `full_moon_2` alias is gone.

`full_moon` 3.1 also adds a 64-level recursion limit: deeper Lua becomes a parse error. The engines react differently
and both reactions are user-visible. selene surfaces the parse failure as a diagnostic; stylua maps the parse error to
`Unchanged`, so a file it cannot parse is left exactly as it is rather than reformatted or reported. That second
behaviour is silent, so a parser bump must invalidate stylua's cache even though the `stylua` crate itself did not
move — otherwise a file stylua could format under 3.0 stays wrongly marked formatted forever.

## Decision

- **Keep one `full_moon` exact pin for both Lua engines.** A single copy is what the resolved dependency graph gives
  now; reintroducing a second alias would mean pinning an older parser only for selene, which no published
  `selene-lib` needs.
- **Fold the parser into both engines' cache keys.** `stylua` reports `stylua-2.6.0+full_moon3.1.0+fmt1` and selene
  `selene-lib-0.33.0+full_moon3.1.0+lint1`, so a `full_moon` bump alone busts cached output.
- **Audit the parser in the version test.** `crates/poly-core/tests/version_audit.rs` checks both engines against
  `full_moon` as well as their own crate, because auditing only the `stylua` and `selene-lib` entries let this bump
  ship green.
- **Accept 3.1's nesting cap.** A Lua file nested deeper than 64 levels is not reformatted by stylua and gains a
  selene parse diagnostic; the alternative — keeping an older parser — would hold both engines back for input no
  real project has.

## Consequences

- Good, because one parser version ships instead of two, and the `full_moon_2` alias and its explanation are gone.
- Good, because a parser bump can no longer serve stale stylua results: the version test and both `version()` strings
  name the parser.
- Bad, because the 64-level cap makes stylua silently leave pathologically nested Lua alone; the version test forces
  the evidence, but a reader of a formatter run sees no warning for that file.
- The rest of ADR 0069 stands unchanged: the exact crate pins, the component shape, host-hook config resolution,
  output verification, selene's standard-library list and the `luacheck` catalog entry stay as decided there.
