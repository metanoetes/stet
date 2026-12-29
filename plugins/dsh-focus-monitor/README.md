# @stet/dsh-focus-monitor

Highlight-to-memome monitor for DeepSeek Harness (DSH): whenever you highlight text (≥ 12 chars,
450 ms settle) in the **Reader**, **Composer**, or **Prompter**, matches that passage against
Stet `#meme` and `motif` nodes via `stet-vaultd` and plants decaying epigenetic `promote` flags
(`v8_memome_flags`) for Stet's synthesis (`chiasma`, `wen`) and analysis (`logician`) crawlers.

Renames (DSH thread titles, essay/item titles, sidebar/header menus, and single-line `<input>`
fields) never trigger memome flagging.

## Signals & Routing

| Surface | Trigger | Crawler species promoted | Base strength | TTL |
|---|---|---|---:|---:|
| **`reader` / `composer` / `prompter`** | **`highlight`** (text selection, 450 ms settle) | `chiasma`, `logician`, `wen` | `2.4–2.6` | 2 h |

All flags are planted with `source: "system"` and strength strictly below `5.0`, so `human`
hard-inhibit flags in the memome always win.

## Offline / Rollout Queue

The Host half (`host.js`) calls `stet-vaultd` over its Unix socket (`search_field` → `set_memome_flag`).
If `set_memome_flag` is not yet active on the running daemon (or the daemon restarts), planned flags
are journaled cleanly to `~/.stet/focus_flags_queue.jsonl` (`0600`, deduplicated by `(target_id, species)`,
TTL-pruned) and auto-drained as soon as `set_memome_flag` succeeds.

## Tests

```sh
npm test --prefix plugins/dsh-focus-monitor
node --check plugins/dsh-focus-monitor/client.js
```
