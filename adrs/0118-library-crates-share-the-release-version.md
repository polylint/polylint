# 0118 — The Published Library Crates Share poly's Version and Release

- Status: Accepted
- Date: 2027-01-02
- Amends: ADR 0078, ADR 0081
- Related: ADR 0003, ADR 0010

## Context

ADR 0078 and ADR 0081 publish `polylint-tsrs` and `polylint-js-types` to crates.io with versions of their own, by hand
and outside `publish.yaml`, because a library's version should state its API. In practice the manual release did not
happen: both crates moved to 0.2.0 in the repository and stayed at 0.1 on crates.io. Nothing technical keeps them out
of the release workflow, which already publishes the `polylint` crate through trusted publishing.

## Decision

- **Both crates inherit `[workspace.package] version` of `components-tsrs/`**, which `mise run release:bump` keeps equal
  to poly's. The version they require of each other moves with it.
- **`publish.yaml` publishes them in the job that publishes the `polylint` crate**, after the GitHub release is final.
  A re-run skips what crates.io already has.
- **Every other crate has that version too**, the vendored `dockerfile-parser` included. Members inherit the version,
  edition, license, authors, repository and every dependency from their workspace. Cargo shares nothing between the
  six workspaces, so `mise run check:manifests` fails when their tables disagree.
- **A breaking change of their API needs a minor release of poly**, never a patch. Moving the tsrs pin is one, because
  tsrs types appear in the API of `polylint-tsrs`.

The rest of ADR 0078 and ADR 0081 stands: every other crate stays unpublished.

## Consequences

- Good, because one tag releases everything and no crate can be forgotten.
- Bad, because a release can publish a library version in which nothing changed.
- Bad, because each minor release is a breaking one to cargo while poly is at 0.x, so a dependent raises its
  requirement to receive it.
- Neutral, because the versions jump from 0.1 to poly's number.

## Alternatives Considered

- **Keep separate versions and publish whichever moved from the same workflow.** Rejected by the maintainer: there is
  to be one version for everything that is released.
