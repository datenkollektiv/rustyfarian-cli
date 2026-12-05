# Release Plan

Release process for `rustyfarian-cli` (ADR-006: public repo, tagged `cargo install --git`).

> **Status:** not yet exercised; first release is `v0.1.0`.
> Update this note only after the tag is pushed.
> All git write actions (commit, push, tag) are run by the maintainer, never by an agent.

## Versioning

- **Scheme:** SemVer, 0.x.y (pre-stable).
- **Compatibility:** no policy before 1.0; consumers pin a tag, so a flag or output change may ship in a minor.
- **Snapshot convention:** none; the source stays at the released version between releases.
- **Who decides version:** maintainer.

## Branch and Tag Convention

- **Release branch:** `main`.
- **Tag format:** immutable `vX.Y.Z` plus the moving major tag `vX`, both set by `rustyfarian-ci/scripts/release.sh`.
- **Tagging:** only after CI is green on the release commit.

## Pre-flight Checklist

Before finalizing the changelog:

- [ ] `just ci` passes (format check, clippy `-D warnings`, tests, `cargo deny`).
- [ ] `just msrv` passes (the `rust-version` floor in `Cargo.toml`).
- [ ] `just ci-audit` reports no known vulnerability.
- [ ] `CHANGELOG.md` has content for the release.
- [ ] Version consistent across the files listed under Version Bump.
- [ ] Leak scan of the tree: no internal names, credentials, real MACs or personal paths.
- [ ] `var/review-queue/` holds no unanswered bug report against this release.

After pushing the release commit, before tagging:

- [ ] `git status --short` is empty, the branch is `main`, and `main` equals `origin/main`.
- [ ] CI (the four host workflows) is green on the release commit.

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

1. Replace `## [Unreleased]` with `## [X.Y.Z] - YYYY-MM-DD`, dated on the tag day.
2. Add a fresh, empty `## [Unreleased]` above it.
3. Update the **Status** note at the top of this file.

## Tagging

Push `main` first and tag only once CI is green on that commit:

```bash
git push origin main
# wait for CI
../rustyfarian-ci/scripts/release.sh X.Y.Z
```

## Tagged Install Check

From this checkout, into a throwaway root:

```bash
cargo install --git https://github.com/datenkollektiv/rustyfarian-cli --tag vX.Y.Z --locked --root tmp/install-check
tmp/install-check/bin/rustyfarian-cli --version
tmp/install-check/bin/rustyfarian-cli --repo ../rustyfarian-power list
```

## GitHub Release

- Select tag `vX.Y.Z` on the repository releases page.
- Title: `vX.Y.Z`.
- Body: the `## [X.Y.Z]` changelog section verbatim.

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
