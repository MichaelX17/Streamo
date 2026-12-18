---
name: backend
description: Use when editing Rust engine, Twitch/YouTube clients, config.rs, or crates/platform Apple FFI code in streamo.
---

# Skill: Backend

## Scope
- Rust core: `src/engine/`, `src/twitch/`, `src/youtube/`, `src/config.rs`, `src/obs_import.rs`, `src/update.rs`.
- Apple FFI crate: `crates/platform/src/` (19 unsafe modules).
- Workspace/patches: `Cargo.toml`, `vendor/gpui-pre*`.

## Guardrails
- Document every `unsafe` block with a `// SAFETY:` comment right above it.
- Ask the user before changing persistent fields in `src/config.rs` (`config.json`).
- Never log or commit stream keys, OAuth tokens, or `.env.local`; they live in the OS secret store (`platform::secrets`, via `Config::save/load`), not in `config.json`.
- Do not modify `vendor/` GPUI patches without documenting why in `docs/STATUS.md`.
- Keep hot-path capture/compositor/encoder code allocation-free where possible.

## Verify
- Cross-platform (Linux & macOS):
  ```sh
  python3 .agents/skills/backend/verify.py
  ```
  Expected: `OK backend: <N> rs files, patches ok, secrets clean` (exit `0`).
- macOS only (when Rust changed):
  ```sh
  cargo test && cargo clippy -p streamo-platform -- -W clippy::undocumented_unsafe_blocks
  ```
