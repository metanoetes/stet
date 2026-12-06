// The `load_doc` response frame, mirrored from `src-tauri/src/store/wire.rs` (the TypeScript half).
//
//   u8  version = 1
//   u8  has_snapshot (0|1)
//   [has_snapshot] u32le len, len bytes
//   u32le n
//   n x ( u32le len, len bytes )          -- changes, in ingest order
//
// Length-prefixed because the answer is several byte strings and a JSON number array per change is exactly what the
// raw-IPC design exists to avoid. `contract/fixtures/doc_frame_v1.hex` is the golden vector both languages check.
import type { LoadedDoc } from "./port";

export const FRAME_VERSION = 1;

class FrameError extends Error {
  constructor(why: string) {
    super(`load_doc frame is malformed: ${why}`);
    this.name = "FrameError";
  }
}

export function encodeDocFrame(snapshot: Uint8Array | null, changes: readonly Uint8Array[]): Uint8Array {
  let size = 2 + 4 + changes.reduce((n, c) => n + 4 + c.byteLength, 0);
  if (snapshot) size += 4 + snapshot.byteLength;
  const out = new Uint8Array(size);
  const view = new DataView(out.buffer);
  let at = 0;
  out[at++] = FRAME_VERSION;
  if (snapshot) {
    out[at++] = 1;
    view.setUint32(at, snapshot.byteLength, true);
    at += 4;
    out.set(snapshot, at);
    at += snapshot.byteLength;
  } else {
    out[at++] = 0;
  }
  view.setUint32(at, changes.length, true);
  at += 4;
  for (const c of changes) {
    view.setUint32(at, c.byteLength, true);
    at += 4;
    out.set(c, at);
    at += c.byteLength;
  }
  return out;
}

export function decodeDocFrame(bytes: Uint8Array): LoadedDoc {
  const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
  let at = 0;
  const u8 = () => {
    if (at + 1 > bytes.byteLength) throw new FrameError("truncated");
    return bytes[at++]!;
  };
  const u32 = () => {
    if (at + 4 > bytes.byteLength) throw new FrameError("truncated length");
    const v = view.getUint32(at, true);
    at += 4;
    return v;
  };
  const blob = () => {
    const len = u32();
    if (at + len > bytes.byteLength) throw new FrameError("length past the end");
    const b = bytes.subarray(at, at + len);
    at += len;
    return b;
  };

  if (u8() !== FRAME_VERSION) throw new FrameError("unsupported version");
  const hasSnapshot = u8();
  if (hasSnapshot !== 0 && hasSnapshot !== 1) throw new FrameError("has_snapshot must be 0 or 1");
  const snapshot = hasSnapshot === 1 ? blob() : null;
  const n = u32();
  if (n > bytes.byteLength) throw new FrameError("change count larger than the frame");
  const changes: Uint8Array[] = [];
  for (let i = 0; i < n; i++) changes.push(blob());
  if (at !== bytes.byteLength) throw new FrameError("trailing bytes");
  return { snapshot, changes };
}
