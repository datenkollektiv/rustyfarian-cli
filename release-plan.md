# Release Plan

Release process for `rustyfarian-cli` (ADR-006: public repo, tagged `cargo install --git`).

> **Status:** last exercised for `v0.3.0` (release commit 2026-12-22, tagged 2026-12-24), by a rebase-merged PR.
> Update this note only after the tag is pushed.
> All git write actions (commit, push, merge, tag) are run by the maintainer, never by an agent.

## Versioning

- **Scheme:** SemVer, 0.x.y (pre-stable).
- **Compatibility:** no policy before 1.0; consumers pin a tag, so a flag or output change may ship in a minor.
- **Snapshot convention:** none; the source stays at the released version between releases.
- **Who decides version:** maintainer.

## Branch and Tag Convention

- **Release branch:** a short-lived branch such as `prepare-release`; it reaches `main` by a PR merged with "Rebase and merge".
- **Tested commit:** the release commit on that branch, the one installed and tested before the push.
- **Tagged commit:** its rebased copy on `main`, which has a new hash and must have the same tree.
- **Tag format:** immutable `vX.Y.Z` plus the moving major tag `vX`, both set by `rustyfarian-ci/scripts/release.sh`.
- **Tagging:** only after the same-tree check passes and CI is green on the tagged commit.

## Pre-flight Checklist

Before finalizing the changelog:

- [ ] `just ci` passes (format check, clippy `-D warnings`, tests, `cargo deny`).
- [ ] `just msrv` passes (the `rust-version` floor in `Cargo.toml`).
- [ ] `just ci-audit` reports no known vulnerability.
- [ ] `CHANGELOG.md` has content for the release.
- [ ] Version consistent across the files listed under Version Bump.
- [ ] Leak scan of the tree: no internal names, credentials, real MACs or personal paths.
- [ ] `var/review-queue/` holds no unanswered bug report against this release.

After the rebase merge, before tagging:

- [ ] `git status --short` is empty, the branch is `main`, and `main` equals `origin/main`.
- [ ] `just release-same-tree <tested>` reports the tested commit's tree on `origin/main`.
- [ ] `just release-ci-status` reports all four host workflows green on that commit.

## Version Bump

Files to update when bumping to `X.Y.Z`:

- `Cargo.toml` — `version`
- `Cargo.lock` — the `rustyfarian-cli` entry; refreshed by any `just` build, never by hand
- `README.md` — the `--tag vX.Y.Z` install line
- `CHANGELOG.md` — the first-release install line, if it names the tag

Post-release version bump: none.

## Publish

**Target:** git tags on `github.com/datenkollektiv/rustyfarian-cli` (public).
**Registry:** none; `publish = false`, release binaries are ADR-009 (proposed).

## Changelog

**Location:** `CHANGELOG.md`.
**Format:** [Keep a Changelog](https://keepachangelog.com/en/1.1.0/).
**Process:**

1. Replace `## [Unreleased]` with `## [X.Y.Z] - YYYY-MM-DD`, dated on the day of the release commit; the tag may follow later, because it must land on the tested tree.
2. Add a fresh, empty `## [Unreleased]` above it.
3. Update the **Status** note at the top of this file.

## Tagging

The release commit reaches `main` by a PR, and the tag goes on its rebased copy:

1. On the release branch, run `just release-bump X.Y.Z`, `just release-changelog X.Y.Z` and `just verify`, then commit as ``Release `vX.Y.Z` ``.
2. Run `just install`; a consumer waiting on the release tests that commit before it is pushed.
3. A fix found there is a new commit, a new install and a new test.
4. Push the branch and open a PR to `main`.
5. Once the PR checks are green, merge with "Rebase and merge", then `git switch main && git pull --ff-only`.
6. Prove that `main` has the tested tree, check CI on the merged commit, and tag:

```bash
just release-same-tree <tested>
just release-ci-status
just release-tag X.Y.Z
```

GitHub's rebase merge always rewrites the commit, so the hash on `main` never equals the tested one.
`release-same-tree` takes the tested commit's hash and prints `release-same-tree: origin/main <merged> has the tree of <tested>`.
Any difference prints a diff stat and stops the release before the tag.
`release-tag` runs `rustyfarian-ci/scripts/release.sh`, which sets `vX.Y.Z` and moves `vX` after one confirmation.

## Tagged Install Check

From this checkout, into a throwaway root:

```bash
cargo install --git https://github.com/datenkollektiv/rustyfarian-cli --tag vX.Y.Z --locked --root tmp/install-check
tmp/install-check/bin/rustyfarian-cli --version
tmp/install-check/bin/rustyfarian-cli --repo ../rustyfarian-power list
```

## GitHub Release

The maintainer writes the release page by hand; there is no recipe for it.

- Select tag `vX.Y.Z` on the repository releases page.
- Title: `vX.Y.Z`.
- Body: the changelog section, opening with its heading `[X.Y.Z] - YYYY-MM-DD`, then its `### Added` and `### Fixed` parts.
- Text: verbatim, with the changelog's bullets in its order and wording.

## Post-release Steps

- [ ] Point consumers that install the CLI (rustyfarian-power first) at the new tag.
- [ ] Reply to any consumer request the release answers.

## Rollback Procedure

A pushed tag may already be installed; prefer a new patch release over moving `vX.Y.Z`.
If the tag must go before anyone installed it:

1. Delete the remote tag: `git push --delete origin vX.Y.Z`.
2. Delete the local tag: `git tag -d vX.Y.Z`.
3. Move `vX` back to the previous release, or delete it for a first release.
4. Delete the GitHub release page, if created.

## Release Record Location

Each release produces files in `var/release/`, which is gitignored and kept for internal use only:

1. `YYYY-MM-DD-<version>-preflight.md` — pre-flight assessment
2. `YYYY-MM-DD-<version>-plan.md` — ordered execution plan
3. `YYYY-MM-DD-<version>-record.md` — what was done and what remains
