import { Transaction } from "@codemirror/state";
import type { TraceEvent } from "./trace";
import { newId } from "./trace";

/**
 * Convert one CodeMirror transaction into zero or one trace event.
 * Pure function: depends only on the transaction, the before-doc string,
 * and the caller-supplied sequence number. Callers own seq allocation.
 * A doc-changing transaction folds all its changes into one event covering
 * the outermost old range; deleted = old slice of that range, inserted =
 * new-doc slice covering the mapped range.
 */
export function transactionToEvent(
  tr: Transaction,
  beforeDoc: string,
  seq: number
): TraceEvent | null {
  if (!tr.docChanged && !tr.selection) return null;

  const userEvent = tr.annotation(Transaction.userEvent);
  const t = Date.now();

  if (!tr.docChanged) {
    const sel = tr.selection!;
    return {
      id: newId(),
      seq,
      t,
      origin: "human",
      kind: "select",
      from: 0,
      to: 0,
      inserted: "",
      deleted: "",
      selection: { anchor: sel.main.anchor, head: sel.main.head },
    };
  }

  // Outermost changed range across all changes in this transaction.
  let fromA = Infinity;
  let toA = -Infinity;
  tr.changes.iterChanges((f, tA) => {
    if (f < fromA) fromA = f;
    if (tA > toA) toA = tA;
  });
  if (fromA === Infinity) return null;

  const deleted = beforeDoc.slice(fromA, toA);
  const inserted = tr.newDoc.sliceString(
    tr.changes.mapPos(fromA, -1),
    tr.changes.mapPos(toA, 1)
  );

  const sel = tr.selection ?? tr.startState.selection;

  const kind: TraceEvent["kind"] =
    userEvent === "input.paste"
      ? "paste"
      : userEvent === "input.type.compose"
        ? "composition"
        : deleted && inserted
          ? "replace"
          : deleted
            ? "delete"
            : "insert";

  return {
    id: newId(),
    seq,
    t,
    origin: "human",
    kind,
    from: fromA,
    to: toA,
    inserted,
    deleted,
    selection: { anchor: sel.main.anchor, head: sel.main.head },
  };
}
