# @stet/dsh-brand

Replaces DSH's official DeepSeek visual identity with a quiet **Stet** editorial studio identity without forking `@deepseek-ai/dsh`.

## What It Changes
- **Cordis Patch (`cordis.patch.yml`):** Disables `@deepseek-ai/dsh-client-ui-brand-official` (DeepSeek logo, wordmark, and click-triggered pixel whale), `deepseek-chat-import`, and `ui-account-notifications`.
- **Host HTML Tap (`index.js`):** Rewrites `<title>`, `apple-mobile-web-app-title`, light/dark favicons, manifest, and pre-hydration canvas background via `webServer.tapIndex()` before first paint.
- **Browser Brand & Palette (`client.js`):**
  - Occupies `sidebar.brand.mark`, `sidebar.brand.name`, `conversation.hero.brand.mark`, and `conversation.hero.frame` with the monochrome/terracotta proofreader's *stet* glyph and warm editorial studio backdrop.
  - Stacks warm archival paper (light) and warm obsidian/copper (dark) `--dsw-*` tokens via `ctx.theme.overrideTokens('@stet/dsh-brand', ...)`.

## Test
```bash
npm test
```
