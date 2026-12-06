// Paragraph splitting (decision #3). Pure: no DOM, no CodeMirror, no clock.
//
// A node is a block of the markdown source:
//   - a run of non-blank lines (blank = only spaces/tabs), or
//   - an ATX heading line (`^#{1,6}[ \t]`), which is ALWAYS a block of its own (one line), or
//   - a fenced code block, opening fence through closing fence, blank lines and `#` lines included.
//
// Deviation from CommonMark, on purpose: a fence only counts when it is CLOSED. An unclosed ``` line is
// ordinary text. CommonMark would swallow the rest of the document into one code block the moment the author
// types the three backticks, which would merge every later paragraph into one node (an authoritative,
// unrecoverable `end = merged` write for each) for a state the author is about to finish typing.
//
// All indexes are UTF-16 units, the unit CodeMirror and Automerge both use.

export type BlockKind = "paragraph" | "heading" | "fence";

export interface Block {
  /** Index of the first character of the first line (indentation included). */
  start: number;
  /** One past the last character of the last line, excluding its line terminator. */
  end: number;
  text: string;
  kind: BlockKind;
}

interface Line {
  start: number;
  /** Exclusive; excludes `\n` and a preceding `\r`. */
  end: number;
}

const HEADING = /^#{1,6}[ \t]/;
const FENCE_OPEN = /^ {0,3}(`{3,}|~{3,})/;

function lines(text: string): Line[] {
  const out: Line[] = [];
  let pos = 0;
  while (pos <= text.length) {
    let nl = text.indexOf("\n", pos);
    if (nl < 0) nl = text.length;
    const end = nl > pos && text.charCodeAt(nl - 1) === 13 ? nl - 1 : nl;
    out.push({ start: pos, end });
    pos = nl + 1;
  }
  return out;
}

const isBlank = (text: string, l: Line): boolean => {
  for (let i = l.start; i < l.end; i++) {
    const c = text.charCodeAt(i);
    if (c !== 32 && c !== 9) return false;
  }
  return true;
};

/** The index of the line that closes the fence opened on line `i`, or -1 (unclosed: the opener is plain text). */
function fenceClose(text: string, ls: Line[], i: number, fence: string): number {
  const ch = fence[0]!;
  const min = fence.length;
  for (let j = i + 1; j < ls.length; j++) {
    const l = ls[j]!;
    const m = /^ {0,3}(`{3,}|~{3,})[ \t]*$/.exec(text.slice(l.start, l.end));
    if (m && m[1]![0] === ch && m[1]!.length >= min) return j;
  }
  return -1;
}

export function splitParagraphs(text: string): Block[] {
  const ls = lines(text);
  const out: Block[] = [];
  let cur: { start: number; end: number } | null = null;
  const flush = () => {
    if (cur) out.push({ start: cur.start, end: cur.end, text: text.slice(cur.start, cur.end), kind: "paragraph" });
    cur = null;
  };
  const push = (start: number, end: number, kind: BlockKind) => {
    flush();
    out.push({ start, end, text: text.slice(start, end), kind });
  };

  for (let i = 0; i < ls.length; i++) {
    const l = ls[i]!;
    if (isBlank(text, l)) {
      flush();
      continue;
    }
    const line = text.slice(l.start, l.end);
    const open = FENCE_OPEN.exec(line);
    if (open) {
      const j = fenceClose(text, ls, i, open[1]!);
      if (j > 0) {
        push(l.start, ls[j]!.end, "fence");
        i = j;
        continue;
      }
    }
    if (HEADING.test(line)) {
      push(l.start, l.end, "heading");
      continue;
    }
    cur = cur ? { start: cur.start, end: l.end } : { start: l.start, end: l.end };
  }
  flush();
  return out;
}

/** Index of the first non-whitespace character of `[start, end)`; the witness position of a block. */
export function firstInk(text: string, start: number, end: number): number {
  for (let i = start; i < end; i++) {
    const c = text.charCodeAt(i);
    if (c !== 32 && c !== 9 && c !== 10 && c !== 13) return i;
  }
  return start;
}
