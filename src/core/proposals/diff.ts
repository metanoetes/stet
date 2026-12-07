// A word-level diff for the Modify preview, and the one-span diff the two stored diffs are derived with. Pure.
//
// `diffWords` is for the eye (the card shows `before_text` against what the author is typing). `spanDiff` is the same
// thing Rust's `core::proposals::text_diff` is: common prefix and suffix kept, the middle replaced. Both are derived
// from stored text; nothing here is stored.

export interface DiffPart {
  kind: "same" | "del" | "ins";
  text: string;
}

/** Whitespace-preserving tokens: a run of non-space, or a run of space. Joining the tokens gives the text back. */
function tokens(s: string): string[] {
  return s.match(/\s+|\S+/g) ?? [];
}

/** LCS-based diff over tokens, with adjacent parts of one kind merged. Quadratic, which is fine for one paragraph. */
export function diffWords(from: string, to: string): DiffPart[] {
  const a = tokens(from);
  const b = tokens(to);
  const n = a.length;
  const m = b.length;
  const lcs: number[][] = Array.from({ length: n + 1 }, () => new Array<number>(m + 1).fill(0));
  for (let i = n - 1; i >= 0; i--) {
    for (let j = m - 1; j >= 0; j--) {
      lcs[i]![j] = a[i] === b[j] ? lcs[i + 1]![j + 1]! + 1 : Math.max(lcs[i + 1]![j]!, lcs[i]![j + 1]!);
    }
  }
  const out: DiffPart[] = [];
  const push = (kind: DiffPart["kind"], text: string) => {
    const last = out[out.length - 1];
    if (last && last.kind === kind) last.text += text;
    else out.push({ kind, text });
  };
  let i = 0;
  let j = 0;
  while (i < n && j < m) {
    if (a[i] === b[j]) {
      push("same", a[i]!);
      i++;
      j++;
    } else if (lcs[i + 1]![j]! >= lcs[i]![j + 1]!) {
      push("del", a[i++]!);
    } else {
      push("ins", b[j++]!);
    }
  }
  while (i < n) push("del", a[i++]!);
  while (j < m) push("ins", b[j++]!);
  return out;
}

export interface SpanDiff {
  /** UTF-16 units kept at the start / end. */
  prefix: number;
  suffix: number;
  removed: string;
  inserted: string;
}

const isHigh = (c: number) => c >= 0xd800 && c <= 0xdbff;
const isLow = (c: number) => c >= 0xdc00 && c <= 0xdfff;

/**
 * `from -> to` as one span, in UTF-16 units (Automerge's and CodeMirror's unit). A cut never lands between the halves of
 * a surrogate pair: Automerge applies such an index to different characters (measured in S3).
 */
export function spanDiff(from: string, to: string): SpanDiff {
  const max = Math.min(from.length, to.length);
  let prefix = 0;
  while (prefix < max && from.charCodeAt(prefix) === to.charCodeAt(prefix)) prefix++;
  if (prefix > 0 && isHigh(from.charCodeAt(prefix - 1))) prefix--;
  let suffix = 0;
  while (suffix < max - prefix && from.charCodeAt(from.length - 1 - suffix) === to.charCodeAt(to.length - 1 - suffix)) suffix++;
  if (suffix > 0 && isLow(from.charCodeAt(from.length - suffix))) suffix--;
  return { prefix, suffix, removed: from.slice(prefix, from.length - suffix), inserted: to.slice(prefix, to.length - suffix) };
}
