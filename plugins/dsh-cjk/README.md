# @stet/dsh-cjk

Standalone offline CJK phrase grouping, tone-marked pinyin, hover-gloss popover, personal overrides, and optional LLM gloss fallback for DeepSeek Harness (DSH).

Works **100% independently of Stet** in any DSH Web profile. When installed alongside `@stet/dsh-core`, `@stet/dsh-draft`, and `@stet/dsh-console`:
- Tier 3 LLM gloss fallback automatically routes through Stet's `compile` model slot (never hijacking foreground chat).
- Draft's CodeMirror 6 editor and Console's React views automatically attach inline ruby + gloss popovers via `window.__STET_CJK_BRIDGE__`.

## Build & Test

```sh
pnpm --filter @stet/dsh-cjk build:client
pnpm --filter @stet/dsh-cjk test
```
