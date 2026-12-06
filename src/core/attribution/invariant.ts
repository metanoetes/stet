// Invariant 1 made machine-checkable (DECISIONS: "The AI never holds an Automerge actor").
// Every change in the history must carry an `author` in the human set. Fail closed: no author is not human.
import * as A from "@automerge/automerge/slim";

const norm = (hex: string) => hex.toLowerCase();

export function assertNoAgentAuthors(doc: A.Doc<unknown>, humanPubkeys: readonly string[]): void {
  const allowed = new Set(humanPubkeys.map(norm));
  for (const m of A.getChangesMetaSince(doc, [])) {
    if (m.author === null) throw new Error(`change ${m.hash} has no author (actor ${m.actor}); only human authors are allowed`);
    if (!allowed.has(norm(m.author))) {
      throw new Error(`change ${m.hash} is authored by ${m.author} (actor ${m.actor}), which is not a human key`);
    }
  }
}
