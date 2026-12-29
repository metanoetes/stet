// Shared stylesheet for Stet CJK phrase grouping, pinyin ruby, CM6 inline marks,
// 4-tone colors, and the floating speech-bubble gloss popover.
// Harmonized with Stet's `--dsw-*` design tokens (light archival paper & dark obsidian/gold).

export const CJK_STYLE_ID = 'stet-cjk-styles'

export const CJK_CSS = `
/* --- Pitch-height 4-tone palette (ported verbatim from the-big-learn) ---
   tone 1 (ˉ) yellow · tone 2 (ˊ) lime · tone 3 (ˇ) blue · tone 4 (ˋ) red */
:root {
  --stet-cjk-tone-1: rgb(202, 138, 4);
  --stet-cjk-tone-2: rgb(77, 124, 15);
  --stet-cjk-tone-3: rgb(29, 78, 216);
  --stet-cjk-tone-4: rgb(185, 28, 28);
}
body[data-ds-dark-theme],
html.dark {
  --stet-cjk-tone-1: rgb(250, 204, 21);
  --stet-cjk-tone-2: rgb(163, 230, 53);
  --stet-cjk-tone-3: rgb(96, 165, 250);
  --stet-cjk-tone-4: rgb(248, 113, 113);
}

/* --- Native <ruby> rendering (Console, Inbox, Memome, Margin Cards, DSH Chat, serve) --- */
.stet-cjk-word {
  display: inline-flex;
  align-items: baseline;
  border-radius: 3px;
  cursor: pointer;
  transition: background-color 120ms ease;
  padding: 0 1.5px;
}
html[data-stet-cjk-enabled="off"] .stet-cjk-word {
  cursor: inherit;
  padding: 0;
}
html:not([data-stet-cjk-enabled="off"]) .stet-cjk-word:hover {
  background-color: color-mix(in srgb, var(--dsw-alias-state-business-primary, rgb(212, 175, 55)) 22%, transparent);
}
html:not([data-stet-cjk-enabled="off"]) .stet-cjk-word--selected {
  background-color: color-mix(in srgb, var(--dsw-alias-state-business-primary, rgb(212, 175, 55)) 32%, transparent);
}
.stet-cjk-word:focus-visible {
  outline: 1.5px solid var(--dsw-alias-state-business-primary, rgb(212, 175, 55));
  outline-offset: 2px;
}

ruby.stet-cjk-ruby {
  ruby-position: over;
  -webkit-ruby-position: before;
  ruby-align: center;
  line-height: 2.3;
}
:where(ruby.stet-cjk-ruby > rt) {
  font-family: var(--dsw-font-family, -apple-system, BlinkMacSystemFont, "Segoe UI", sans-serif);
  font-size: max(0.72em, 11.5px);
  line-height: 1.3;
  font-weight: 500;
  letter-spacing: 0.01em;
  padding: 0 1px;
  color: var(--dsw-alias-label-tertiary, rgb(148, 144, 134));
  user-select: none;
  -webkit-user-select: none;
}
html[data-stet-cjk-enabled="off"] ruby.stet-cjk-ruby > rt,
html[data-stet-cjk-pinyin="off"] ruby.stet-cjk-ruby > rt {
  display: none;
}
html[data-stet-cjk-enabled="off"] ruby.stet-cjk-ruby,
html[data-stet-cjk-pinyin="off"] ruby.stet-cjk-ruby {
  line-height: inherit;
}

/* --- CodeMirror 6 inline Decoration.mark ruby (zero cursor jump, IME & trace safe) --- */
html:not([data-stet-cjk-enabled="off"]):not([data-stet-cjk-pinyin="off"]) .cm-line.stet-cjk-cm-line {
  padding-top: 1.25em;
}
.stet-cjk-cm-word {
  border-radius: 3px;
  transition: background-color 120ms ease;
}
html:not([data-stet-cjk-enabled="off"]) .stet-cjk-cm-word:hover {
  background-color: color-mix(in srgb, var(--dsw-alias-state-business-primary, rgb(212, 175, 55)) 22%, transparent);
}
html:not([data-stet-cjk-enabled="off"]) .stet-cjk-cm-word--selected {
  background-color: color-mix(in srgb, var(--dsw-alias-state-business-primary, rgb(212, 175, 55)) 32%, transparent);
}
html:not([data-stet-cjk-enabled="off"]):not([data-stet-cjk-pinyin="off"]) .stet-cjk-cm-char {
  position: relative;
  padding: 0 0.24em;
}
:where(html:not([data-stet-cjk-enabled="off"]):not([data-stet-cjk-pinyin="off"]) .stet-cjk-cm-char[data-py]::before) {
  content: attr(data-py);
  position: absolute;
  left: 50%;
  bottom: calc(100% + 1px);
  transform: translateX(-50%);
  font-family: var(--dsw-font-family, -apple-system, BlinkMacSystemFont, "Segoe UI", sans-serif);
  font-size: max(0.72em, 11.5px);
  line-height: 1.15;
  font-weight: 500;
  letter-spacing: 0.01em;
  white-space: nowrap;
  color: var(--dsw-alias-label-tertiary, rgb(148, 144, 134));
  pointer-events: none;
  user-select: none;
  -webkit-user-select: none;
}

/* --- Tone color application (always beats base :where() color in light & dark themes) --- */
html:not([data-stet-cjk-tones="off"]) .stet-cjk-tone-1,
html:not([data-stet-cjk-tones="off"]) .stet-cjk-cm-char[data-tone="1"]::before {
  color: var(--stet-cjk-tone-1);
}
html:not([data-stet-cjk-tones="off"]) .stet-cjk-tone-2,
html:not([data-stet-cjk-tones="off"]) .stet-cjk-cm-char[data-tone="2"]::before {
  color: var(--stet-cjk-tone-2);
}
html:not([data-stet-cjk-tones="off"]) .stet-cjk-tone-3,
html:not([data-stet-cjk-tones="off"]) .stet-cjk-cm-char[data-tone="3"]::before {
  color: var(--stet-cjk-tone-3);
}
html:not([data-stet-cjk-tones="off"]) .stet-cjk-tone-4,
html:not([data-stet-cjk-tones="off"]) .stet-cjk-cm-char[data-tone="4"]::before {
  color: var(--stet-cjk-tone-4);
}

/* --- Floating Speech-Bubble Popover (portaled to document.body) --- */
.stet-cjk-popover {
  position: fixed;
  z-index: 9999;
  min-width: 196px;
  max-width: 310px;
  padding: 9px 12px;
  border-radius: var(--dsw-radius-md, 8px);
  background: var(--dsw-alias-bg-layer-2, rgb(28, 27, 25));
  color: var(--dsw-alias-label-primary, rgb(246, 243, 236));
  border: 1px solid var(--dsw-alias-border-l2, rgba(212, 175, 55, 0.22));
  box-shadow: 0 12px 28px -6px rgba(0, 0, 0, 0.38), 0 4px 10px -2px rgba(0, 0, 0, 0.22);
  font-family: var(--dsw-font-family, -apple-system, BlinkMacSystemFont, "Segoe UI", sans-serif);
  font-size: 13px;
  line-height: 1.45;
  text-align: left;
  box-sizing: border-box;
}
.stet-cjk-popover::before {
  content: "";
  position: absolute;
  left: var(--stet-cjk-arrow-x, 50%);
  bottom: -6px;
  width: 10px;
  height: 10px;
  background: var(--dsw-alias-bg-layer-2, rgb(28, 27, 25));
  border-right: 1px solid var(--dsw-alias-border-l2, rgba(212, 175, 55, 0.22));
  border-bottom: 1px solid var(--dsw-alias-border-l2, rgba(212, 175, 55, 0.22));
  transform: translateX(-5px) rotate(45deg);
}
.stet-cjk-popover[data-placement="below"]::before {
  bottom: auto;
  top: -6px;
  border-right: 0;
  border-bottom: 0;
  border-left: 1px solid var(--dsw-alias-border-l2, rgba(212, 175, 55, 0.22));
  border-top: 1px solid var(--dsw-alias-border-l2, rgba(212, 175, 55, 0.22));
}

.stet-cjk-pop-word {
  padding-bottom: 7px;
  margin-bottom: 7px;
  border-bottom: 1px solid var(--dsw-alias-border-l1, rgba(255, 255, 255, 0.08));
}
.stet-cjk-pop-head {
  display: flex;
  align-items: baseline;
  flex-wrap: wrap;
  gap: 7px;
}
.stet-cjk-pop-hanzi {
  font-family: "Songti SC", "Noto Serif SC", "PingFang SC", Georgia, serif;
  font-size: 27px;
  font-weight: 500;
  letter-spacing: 0.03em;
  line-height: 1.2;
}
:where(.stet-cjk-pop-py) {
  font-size: 13.5px;
  font-weight: 500;
  color: var(--dsw-alias-label-tertiary, rgb(148, 144, 134));
}
.stet-cjk-pop-gloss {
  margin-top: 3px;
  font-size: 13px;
  color: var(--dsw-alias-label-primary, rgb(246, 243, 236));
}
.stet-cjk-pop-muted {
  font-size: 11.5px;
  font-style: italic;
  color: var(--dsw-alias-label-tertiary, rgb(148, 144, 134));
}
.stet-cjk-pop-provRow {
  margin-top: 5px;
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 6px;
  flex-wrap: wrap;
}
.stet-cjk-pop-prov {
  font-size: 9.5px;
  text-transform: uppercase;
  letter-spacing: 0.05em;
  color: var(--dsw-alias-label-tertiary, rgb(148, 144, 134));
}
.stet-cjk-pop-prov--llm {
  color: var(--dsw-alias-state-business-primary, rgb(212, 175, 55));
}
.stet-cjk-pop-actions {
  display: inline-flex;
  align-items: center;
  gap: 4px;
}
.stet-cjk-pop-btn {
  border: 0;
  box-shadow: inset 0 0 0 0.5px var(--dsw-alias-border-l2, rgba(255, 255, 255, 0.16));
  background: transparent;
  color: var(--dsw-alias-label-secondary, rgb(196, 190, 178));
  border-radius: 4px;
  padding: 1px 6px;
  font: inherit;
  font-size: 10.5px;
  cursor: pointer;
  line-height: 1.5;
}
.stet-cjk-pop-btn:hover:not(:disabled) {
  background: var(--dsw-alias-interactive-bg-hover, rgba(255, 255, 255, 0.08));
  color: var(--dsw-alias-label-primary, rgb(246, 243, 236));
}
.stet-cjk-pop-btn[aria-pressed="true"] {
  background: color-mix(in srgb, var(--dsw-alias-state-business-primary, rgb(212, 175, 55)) 20%, transparent);
  color: var(--dsw-alias-label-primary, rgb(246, 243, 236));
}
.stet-cjk-pop-btn:disabled {
  opacity: 0.45;
  cursor: default;
}

.stet-cjk-pop-chars {
  display: flex;
  flex-direction: column;
  gap: 5px;
}
.stet-cjk-pop-charRow {
  line-height: 1.35;
}
.stet-cjk-pop-charHead {
  display: flex;
  align-items: baseline;
  gap: 6px;
}
.stet-cjk-pop-charGlyph {
  font-family: "Songti SC", "Noto Serif SC", "PingFang SC", Georgia, serif;
  font-size: 23px;
  font-weight: 500;
  line-height: 1.2;
}
.stet-cjk-pop-charDef {
  font-size: 11.5px;
  color: var(--dsw-alias-label-secondary, rgb(196, 190, 178));
}
.stet-cjk-pop-foot {
  margin-top: 7px;
  padding-top: 6px;
  border-top: 1px solid var(--dsw-alias-border-l1, rgba(255, 255, 255, 0.08));
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 6px;
}
`

export function ensureCjkStyles(doc = globalThis.document) {
  if (!doc || !doc.head) return null
  let style = doc.getElementById(CJK_STYLE_ID)
  if (!style) {
    style = doc.createElement('style')
    style.id = CJK_STYLE_ID
    style.textContent = CJK_CSS
    doc.head.appendChild(style)
  }
  return style
}
