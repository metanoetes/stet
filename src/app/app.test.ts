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
