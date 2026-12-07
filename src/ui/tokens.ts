// The design tokens: the ONLY place a colour literal may live. Everything else says `var(--name)`.
//
// One constant feeds three consumers, so they cannot drift apart:
//   * `tokensCss()` writes the `[data-theme="light"|"dark"]` custom-property blocks (injected into index.html at
//     build time by vite.config.ts, so the first paint already has them);
//   * `ref(name)` is what the CodeMirror theme uses (`var(--name)`, typed by this file's keys);
//   * `ui/theme.test.ts` checks WCAG AA contrast over the named pairs below.
// Add a token here and it exists in both themes, in the CSS, and in the editor's vocabulary at once.

export type ThemeName = "light" | "dark";

const LIGHT = {
  canvas: "#e7e4dc",
  page: "#fffdf8",
  text: "#26231f",
  muted: "#5c554b",
  dim: "#7a7367",
  accent: "#8a4b12",
  "accent-contrast": "#fffdf8",
  link: "#1f5f8b",
  border: "#d8cfb8",
  "border-strong": "#b9ae92",
  selection: "#ead9ac",
  "code-bg": "#f1ece0",
  "quote-bar": "#c4aa6e",
  panel: "#f6f1e6",
  "panel-raised": "#fbf8f1",
  replay: "#f1ebdc",
  danger: "#7a2912",
  "danger-bg": "#fcf1ed",
  "danger-edge": "#b5492a",
  ok: "#2f6b3a",
  "ok-bg": "#eaf3ea",
  "ins-bg": "#dcebd3",
  "del-bg": "#f3d4c8",
  "margin-focus": "rgba(196, 170, 110, 0.18)",
  shadow: "0 1px 2px rgba(38, 35, 31, 0.08), 0 4px 16px rgba(38, 35, 31, 0.08)",
} as const;

export type TokenName = keyof typeof LIGHT;

const DARK: Record<TokenName, string> = {
  canvas: "#121110",
  page: "#1c1b19",
  text: "#e8e4da",
  muted: "#aaa393",
  dim: "#8f8979",
  accent: "#e0a96d",
  "accent-contrast": "#1c1b19",
  link: "#8bbcea",
  border: "#3a3731",
  "border-strong": "#57534a",
  selection: "#4a4128",
  "code-bg": "#26241f",
  "quote-bar": "#6b5f3c",
  panel: "#181715",
  "panel-raised": "#22201d",
  replay: "#23211c",
  danger: "#f0a58c",
  "danger-bg": "#3a1d14",
  "danger-edge": "#d4694a",
  ok: "#8fd19a",
  "ok-bg": "#1b2e1f",
  "ins-bg": "#20361f",
  "del-bg": "#45241a",
  "margin-focus": "rgba(224, 169, 109, 0.16)",
  shadow: "0 1px 2px rgba(0, 0, 0, 0.5), 0 4px 16px rgba(0, 0, 0, 0.45)",
};

export const TOKENS: Record<ThemeName, Record<TokenName, string>> = { light: LIGHT, dark: DARK };

export const TOKEN_NAMES = Object.keys(LIGHT) as TokenName[];

/** `var(--name)`: the only way the editor theme names a colour. */
export const ref = (name: TokenName): string => `var(--${name})`;

/** Foreground/background pairs that carry reading text; the contrast test holds each to WCAG AA (4.5:1). */
export const TEXT_PAIRS: ReadonlyArray<readonly [fg: TokenName, bg: TokenName]> = [
  ["text", "page"],
  ["text", "canvas"],
  ["muted", "page"],
  ["muted", "canvas"],
  ["dim", "page"],
  ["dim", "code-bg"],
  ["text", "code-bg"],
  ["muted", "code-bg"],
  ["text", "selection"],
  ["text", "panel"],
  ["muted", "panel"],
  ["text", "panel-raised"],
  ["muted", "panel-raised"],
  ["text", "replay"],
  ["accent", "page"],
  ["accent", "panel"],
  ["accent-contrast", "accent"],
  ["link", "page"],
  ["danger", "danger-bg"],
  ["danger", "panel"],
  ["ok", "ok-bg"],
  ["ok", "panel"],
  ["text", "ins-bg"],
  ["text", "del-bg"],
];

/** The CSS: one custom-property block per theme. */
export function tokensCss(): string {
  const block = (t: ThemeName) =>
    `[data-theme="${t}"]{color-scheme:${t};${TOKEN_NAMES.map((n) => `--${n}:${TOKENS[t][n]};`).join("")}}`;
  return `${block("light")}\n${block("dark")}`;
}
