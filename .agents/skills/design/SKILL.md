---
name: design
description: Use when editing GPUI desktop UI (src/ui/), localization resources, or the web/ static Cloudflare Worker site.
---

# Skill: Design

## Scope
- GPUI desktop UI: `src/ui/`, `src/i18n.rs` (follow [DESIGN_BIBLE.md](../../../docs/DESIGN_BIBLE.md) and [UI Design System](../ui-design-system/SKILL.md)).
- App resources & l10n: `resources/en.lproj/`, `resources/es.lproj/`, `resources/icons/`, `resources/platforms/`.
- Static marketing site: `web/` (`index.html`, `styles.css`, `main.js`, `signal.js`, `cloudflare.config.ts`, `wrangler.jsonc`).

## Guardrails
- Keep `resources/en.lproj/InfoPlist.strings` and `resources/es.lproj/InfoPlist.strings` key-for-key identical.
- `web/` has no bundler or `package.json`; keep HTML/CSS/JS vanilla and self-contained.
- Keep `web/cloudflare.config.ts`, `web/wrangler.jsonc` (`name`, `compatibilityDate`/`compatibility_date`, `assets`, `domains`/`routes`), and `web/.assetsignore` in sync (enforced by `design/verify.py` in CI).
- Ask before editing `resources/Info.plist` or `resources/entitlements.plist`.

## Verify
- Cross-platform (Linux & macOS):
  ```sh
  python3 .agents/skills/design/verify.py
  ```
  Expected: `OK design: l10n parity ok (<N> keys), web assets valid, cloudflare configs synced` (exit `0`).
- macOS only (when `src/ui/` changed):
  ```sh
  cargo test ui_tests
  ```
