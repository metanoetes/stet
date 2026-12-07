// Theme and preview preferences. A UI preference is not document data: it lives in localStorage on this device only
// (no SQLite migration, nothing in the CRDT).
import type { ThemeName } from "./tokens";

export type ThemeMode = "light" | "dark" | "system";

export const THEME_KEY = "stet.theme";
export const PREVIEW_KEY = "stet.preview";

/** The slice of `Storage` this file needs, so tests can pass a Map-backed stub. */
export interface PrefStore {
  getItem(k: string): string | null;
  setItem(k: string, v: string): void;
}

function defaultStore(): PrefStore | null {
  try {
    return globalThis.localStorage ?? null;
  } catch {
    return null; // storage disabled: preferences just do not persist
  }
}

export function readThemeMode(store: PrefStore | null = defaultStore()): ThemeMode {
  try {
    const v = store?.getItem(THEME_KEY);
    return v === "light" || v === "dark" || v === "system" ? v : "system";
  } catch {
    return "system";
  }
}

export function writeThemeMode(mode: ThemeMode, store: PrefStore | null = defaultStore()): void {
  try {
    store?.setItem(THEME_KEY, mode);
  } catch {
    // not persisted; the choice still applies for this session
  }
}

/** Live preview is on unless the author turned it off. */
export function readPreview(store: PrefStore | null = defaultStore()): boolean {
  try {
    return store?.getItem(PREVIEW_KEY) !== "off";
  } catch {
    return true;
  }
}

export function writePreview(on: boolean, store: PrefStore | null = defaultStore()): void {
  try {
    store?.setItem(PREVIEW_KEY, on ? "on" : "off");
  } catch {
    // see writeThemeMode
  }
}

export const DARK_QUERY = "(prefers-color-scheme: dark)";

/** The slice of `MediaQueryList` used here. */
export interface DarkQuery {
  matches: boolean;
  addEventListener(type: "change", cb: () => void): void;
  removeEventListener(type: "change", cb: () => void): void;
}

export function systemQuery(): DarkQuery | null {
  return typeof globalThis.matchMedia === "function" ? globalThis.matchMedia(DARK_QUERY) : null;
}

/** `system` follows the OS; no matchMedia means light. */
export function resolveTheme(mode: ThemeMode, mq: Pick<DarkQuery, "matches"> | null = systemQuery()): ThemeName {
  if (mode === "light" || mode === "dark") return mode;
  return mq?.matches ? "dark" : "light";
}

/** Stamp the resolved theme on the root element (the stylesheet keys off `[data-theme]`). */
export function applyTheme(mode: ThemeMode, root: HTMLElement = document.documentElement, mq: Pick<DarkQuery, "matches"> | null = systemQuery()): ThemeName {
  const t = resolveTheme(mode, mq);
  root.setAttribute("data-theme", t);
  return t;
}

/** Re-apply on every OS change while `mode` is `system`. Returns the unsubscribe. */
export function followSystem(mode: ThemeMode, onChange: (t: ThemeName) => void, mq: DarkQuery | null = systemQuery()): () => void {
  if (mode !== "system" || !mq) return () => undefined;
  const cb = () => onChange(resolveTheme("system", mq));
  mq.addEventListener("change", cb);
  return () => mq.removeEventListener("change", cb);
}
