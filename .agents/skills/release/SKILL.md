---
name: release
description: Use when the user asks to push to production and create a new Streamo release (e.g. "make the push and create a new release").
---

# Release Skill

## Scope
- `scripts/bump-release.sh`, `scripts/release-notes.sh`, `scripts/package-macos-dmg.sh`
- `.github/workflows/release.yml`

## Rules
- Never push or tag unless the user explicitly requested a release/push in the current turn.
- Release title must always match `Streamo - vX.Y.Z` (e.g. `Streamo - v0.4.1`).
- Release notes must be formal and contain **zero emojis**.
- Artifacts built by `.github/workflows/release.yml` on tag `vX.Y.Z`:
  - Linux: `Streamo-X.Y.Z-linux-x86_64.AppImage` (+ `.sha256`)
  - Windows: `Streamo-X.Y.Z-windows-x64-setup.exe` (+ `.sha256`, plus `.zip` for updater)
  - macOS: `Streamo-X.Y.Z-macos-arm64.dmg` (+ `.sha256`, plus `.zip` for Homebrew/updater)

## Workflow
1. Run all `.agents/skills/*/verify.py` scripts and `cargo test --workspace -- --test-threads=4`.
2. Ensure the branch is `main` and all intended changes are committed cleanly (no secrets or temp files).
3. Preview the next version: `./scripts/bump-release.sh --dry-run [patch|minor|major|X.Y.Z]` (default: `patch`).
4. Run `./scripts/bump-release.sh [patch|minor|major|X.Y.Z]` to bump `Cargo.toml` + `Cargo.lock`, commit `chore(release): vX.Y.Z`, tag `vX.Y.Z`, and push `main` + tag atomically.
5. Monitor `.github/workflows/release.yml` (`gh run watch`) until `Streamo - vX.Y.Z` is published, then report the release URL and attached assets.

## Verify
```bash
python3 .agents/skills/release/verify.py
```
