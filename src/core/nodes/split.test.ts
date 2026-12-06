import { describe, expect, it } from "vitest";
import { splitParagraphs } from "./split";

const texts = (s: string) => splitParagraphs(s).map((b) => b.text);

describe("splitParagraphs", () => {
  it("splits on blank lines and reports exact extents", () => {
    const s = "alpha\nbeta\n\ngamma";
    expect(splitParagraphs(s)).toEqual([
      { start: 0, end: 10, text: "alpha\nbeta", kind: "paragraph" },
      { start: 12, end: 17, text: "gamma", kind: "paragraph" },
    ]);
  });

  it.each([2, 3, 4])("a run of %i blank lines is one separator", (n) => {
    expect(texts("one" + "\n".repeat(n + 1) + "two")).toEqual(["one", "two"]);
  });

  it("a whitespace-only line is blank", () => {
    expect(texts("one\n  \t \ntwo")).toEqual(["one", "two"]);
  });

  it.each([1, 2, 3, 4, 5, 6])("an ATX heading of depth %i is its own block, even with no blank line around it", (d) => {
    const h = `${"#".repeat(d)} Title`;
    expect(texts(`before\n${h}\nafter`)).toEqual(["before", h, "after"]);
    expect(splitParagraphs(`before\n${h}\nafter`)[1]!.kind).toBe("heading");
  });

  it("seven hashes, or no space after the hashes, is not a heading", () => {
    expect(texts("a\n####### x\nb")).toEqual(["a\n####### x\nb"]);
    expect(texts("a\n#tag\nb")).toEqual(["a\n#tag\nb"]);
  });

  it("a fenced block with a blank line and a `#` line inside is ONE block", () => {
    const fence = "```js\nconst a = 1;\n\n# not a heading\n\nconst b = 2;\n```";
    const s = `intro\n\n${fence}\n\noutro`;
    expect(texts(s)).toEqual(["intro", fence, "outro"]);
    expect(splitParagraphs(s)[1]!.kind).toBe("fence");
  });

  it("a fence needs no blank line around it, and ~~~ fences work", () => {
    expect(texts("text\n~~~\ncode\n\nmore\n~~~\ntail")).toEqual(["text", "~~~\ncode\n\nmore\n~~~", "tail"]);
  });

  it("a closing fence must match the opening character and be at least as long", () => {
    expect(texts("````\na\n```\n\nb\n````")).toEqual(["````\na\n```\n\nb\n````"]);
    expect(texts("```\na\n~~~\n\nb\n```")).toEqual(["```\na\n~~~\n\nb\n```"]);
  });

  it("an UNCLOSED fence is ordinary text (deviation from CommonMark, so typing ``` does not swallow the document)", () => {
    expect(texts("```\nstill typing\n\nnext para")).toEqual(["```\nstill typing", "next para"]);
  });

  it("an empty document has no blocks", () => {
    expect(splitParagraphs("")).toEqual([]);
  });

  it.each(["   ", "\n", "\n\n\n", " \t\n  \n"])("a whitespace-only document (%j) has no blocks", (s) => {
    expect(splitParagraphs(s)).toEqual([]);
  });

  it("handles CRLF and a trailing newline", () => {
    const s = "one\r\n\r\ntwo\r\n";
    expect(splitParagraphs(s).map((b) => [b.start, b.end, b.text])).toEqual([
      [0, 3, "one"],
      [7, 10, "two"],
    ]);
  });

  it("block extents are UTF-16 units (astral characters count as two)", () => {
    const s = "a𝒳b\n\nz";
    expect(splitParagraphs(s).map((b) => [b.start, b.end])).toEqual([
      [0, 4],
      [6, 7],
    ]);
  });
});
