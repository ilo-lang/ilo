# Releasing ilo

## Tag conventions

Starting with `v2.0.0`, ilo uses standard Semantic Versioning (`vX.Y.Z`). Legacy CalVer (`vYY.M`, `vYY.M.P`) tags are still accepted by the validator for historical continuity.

| Tag format | Meaning | Published to |
|------------|---------|-------------|
| `vX.Y.Z` | Standard SemVer release (e.g. `v2.0.0`, `v2.0.1`) | GitHub Releases, crates.io, npm |
| `vX.Y.Z-dev.N` | Dev iteration (testable build) | GitHub Releases (git tag only) |
| `vYY.M`, `vYY.M.P` | Legacy CalVer line (2026) | Same as above |

- `Cargo.toml`, `Cargo.lock`, `npm/package.json`, `pi/package.json`, and `extensions/vscode/package.json` must all carry the matching `X.Y.Z` version string.
- `N` in `-dev.N` is a monotonically increasing integer that **resets to 1 on each new minor version**.
- Dev tags are pushed to the repo and get a GitHub release with binaries, but are **never published to crates.io or npm**.
- Only clean tags (no `-dev.` suffix) trigger crates.io / npm publishing.

## Soaked release definition

A release is considered "soaked" and ready for a clean `vX.Y.Z` tag when all of the following are true:

1. The full test suite passes (`cargo test --all-features`).
2. Cross-engine tests pass (`tests/examples_engines` or equivalent).
3. Examples engines test suite passes.
4. `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `ilo test --doc`, and `gitleaks` are all green.

Only soaked builds should receive a clean release tag.

## Release-prep checklist

1. Bump the version in `Cargo.toml`, `Cargo.lock` (the `[[package]] name = "ilo"` entry), `npm/package.json`, `pi/package.json`, and `extensions/vscode/package.json` to `X.Y.Z`.
2. Update `CHANGELOG.md` — add the new `X.Y.Z` heading with measured changes.
3. Run the full test suite locally:
   ```
   cargo test --all-features
   ```
4. Confirm the build is soaked (see definition above).
5. Create and push the tag in SemVer form:
   ```
   git tag v2.0.0
   git push origin v2.0.0
   ```
6. CI builds native binaries + WASI, creates the GitHub release, and publishes to crates.io and npm.

## Dev iteration workflow

When you want a testable build without cutting a real release:

```
git tag vX.Y.Z-dev.N
git push origin vX.Y.Z-dev.N
```

CI will build binaries and create a GitHub pre-release, but will **skip** crates.io and npm publishing. The GitHub release is marked as a pre-release automatically.

## CI tag validation

The release workflow validates the pushed tag before doing anything else. The rules are:

- Allowed: `vX.Y.Z` (standard SemVer, e.g. `v2.0.0`)
- Allowed: `vX.Y.Z-dev.N` (dev pre-release, e.g. `v2.1.0-dev.1`)
- Allowed: `vYY.M` / `vYY.M.P` (legacy CalVer)
- Any other tag format matching `v*` will cause the workflow to fail immediately.

This prevents accidental publishes from experimental or malformed tags.
