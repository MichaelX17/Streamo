# Project Rules

Mandatory invariants for all AI sessions in `streamo`.

## Safety Invariants
- **No `rm`:** Never delete files or directories with `rm` / `rm -rf`. Ask the user first, or move to a reversible backup path.
- **Backup before destructive ops:** Before overwriting user config, rewriting git history, or running release/packaging scripts (`scripts/release.sh`), create a backup or run `--dry-run` first.
- **Ask before schema/config changes:** Changing persistent fields in `src/config.rs` (`config.json`), `resources/Info.plist`, `resources/entitlements.plist`, or `vendor/` GPUI patches requires explicit user approval.
- **Secrets hygiene:** Never log, print, or commit stream keys, OAuth tokens/secrets, `config.json`, or `.env.local`.
- **FFI safety:** Every `unsafe` block in `crates/platform/` or `src/` must have a `// SAFETY:` comment explaining its invariants.
- **No unapproved pushes/releases:** `scripts/release.sh` commits, tags, and pushes to `main` and `midudev/homebrew-tap`; never execute it without explicit confirmation.

## Token Rules
- **Do not restate the prompt** or repeat prior chat context.
- **Never re-output file contents** already in context.
- **Summarize diffs** (file + 1-line summary); do not paste raw diffs unless the user asks.
- **Do not re-read files** already summarized in `docs/STATUS.md` or `docs/ARCHITECTURE_MAP.md` unless you are editing them.
- **Append-only `docs/STATUS.md`:** Append new dated decisions; prune entries older than 30 days. Keep total file ≤150 lines.
- **Split long replies:** If a response would exceed ~400 lines, stop, summarize, and ask before continuing.
- **Targeted reads only:** Read exact line ranges or outlines instead of dumping whole large files (`src/config.rs` is ~1800 lines).

## Platform Constraints
- `streamo` targets **macOS 14+ (arm64)** via Apple frameworks (`objc2-*`, `-Wl,-sectcreate` in `build.rs`).
- On **Linux**, `cargo build`/`cargo test` will not compile; run `python3 .agents/skills/*/verify.py` instead and note that macOS verification is pending.
- On **macOS**, run `cargo test` and `cargo clippy -p streamo-platform -- -W clippy::undocumented_unsafe_blocks` before handoff.
- `web/` has no `package.json` or bundler; keep `web/cloudflare.config.ts` and `web/wrangler.jsonc` in sync.
