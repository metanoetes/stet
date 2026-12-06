// @vitest-environment jsdom
// App mounts the editor, in StrictMode (mount, unmount, mount), over ONE document, and leaves the badge alone.
import { createElement, StrictMode } from "react";
import { createRoot } from "react-dom/client";
import { act } from "react";
import { beforeAll, expect, it } from "vitest";
import { App } from "./App";

beforeAll(() => {
  (globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;
  const rect = { x: 0, y: 0, top: 0, left: 0, right: 0, bottom: 0, width: 0, height: 0, toJSON() {} };
  Range.prototype.getBoundingClientRect = () => rect as DOMRect;
  Range.prototype.getClientRects = () => ({ length: 0, item: () => null, [Symbol.iterator]: function* () {} }) as unknown as DOMRectList;
});

it("renders the editor in its container and keeps the status badge at 'In memory'", async () => {
  const host = document.createElement("div");
  document.body.appendChild(host);
  const root = createRoot(host);
  await act(async () => {
    root.render(createElement(StrictMode, null, createElement(App)));
  });
  // ensureReady() is async (WASM); let it settle, then React mounts the editor
  await act(async () => {
    for (let i = 0; i < 50 && !host.querySelector(".cm-editor"); i++) await new Promise((r) => setTimeout(r, 20));
  });
  expect(host.querySelectorAll(".cm-editor")).toHaveLength(1); // StrictMode's second mount disposed the first editor
  expect(host.querySelector("[data-testid=editor] .cm-content")).not.toBeNull();
  expect(host.querySelector("[data-testid=status-badge]")!.textContent).toBe("In memory");
  await act(async () => root.unmount());
});

it("keeps Settings closed on mount (first launch stays silent, G1) and opens it from the gear without touching the badge", async () => {
  const host = document.createElement("div");
  document.body.appendChild(host);
  const root = createRoot(host);
  await act(async () => {
    root.render(createElement(App));
  });
  // Not a first-launch modal: no panel, no confirm, nothing asks for attention.
  expect(host.querySelector("[data-testid=settings-panel]")).toBeNull();
  expect(host.querySelector("[data-testid=recovery-export]")).toBeNull();
  const gear = host.querySelector<HTMLButtonElement>("[data-testid=open-settings]");
  expect(gear).not.toBeNull();
  expect(gear!.getAttribute("aria-pressed")).toBe("false");

  await act(async () => {
    gear!.click();
  });
  expect(gear!.getAttribute("aria-pressed")).toBe("true");
  const panel = host.querySelector<HTMLElement>("[data-testid=settings-panel]");
  expect(panel).not.toBeNull();
  // In the browser the panel is honest: it renders, with every privileged action disabled and the reason named
  // (the reason arrives after the port answers, so give it a moment).
  await act(async () => {
    for (let i = 0; i < 20 && !host.querySelector("[data-testid=settings-unavailable-reason]"); i++) {
      await new Promise((r) => setTimeout(r, 5));
    }
  });
  const reason = host.querySelector<HTMLElement>("[data-testid=settings-unavailable-reason]");
  expect(reason!.dataset.reason).toBe("desktop_only");
  expect(host.querySelector<HTMLFieldSetElement>("[data-testid=model-slot-background]")!.matches(":disabled")).toBe(true);
  expect(host.querySelector("[data-testid=settings-model-access]")!.textContent).toContain("Off by default");
  // The editor is still there, and the badge has not moved: Settings adds no "saved" vocabulary of its own.
  expect(host.querySelector("[data-testid=status-badge]")!.textContent).toBe("In memory");

  await act(async () => {
    host.querySelector<HTMLButtonElement>("[data-testid=settings-close]")!.click();
  });
  expect(host.querySelector("[data-testid=settings-panel]")).toBeNull();
  expect(gear!.getAttribute("aria-pressed")).toBe("false");
  await act(async () => root.unmount());
});
