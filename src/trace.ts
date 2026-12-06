export type Origin =
  | "human"
  | "model"
  | "import"
  | "external"
  | "system"
  | "undo"
  | "redo";

export type TransitionKind =
  | "insert"
  | "delete"
  | "replace"
  | "paste"
  | "select"
  | "composition"
  | "reversal";

export type TraceEvent = {
  id: string;
  seq: number;
  t: number;
  origin: Origin;
  kind: TransitionKind;
  from: number;
  to: number;
  inserted: string;
  deleted: string;
  selection: { anchor: number; head: number };
  reversalOf?: string;
};

let counter = 0;

export function newId(): string {
  if (typeof crypto !== "undefined" && typeof crypto.randomUUID === "function") {
    return crypto.randomUUID();
  }
  counter += 1;
  return `evt-${Date.now().toString(36)}-${counter.toString(36)}`;
}

export function sessionStart(): TraceEvent {
  return {
    id: newId(),
    seq: 1,
    t: Date.now(),
    origin: "system",
    kind: "select",
    from: 0,
    to: 0,
    inserted: "",
    deleted: "",
    selection: { anchor: 0, head: 0 },
  };
}

export function applyEvent(text: string, ev: TraceEvent): string {
  switch (ev.kind) {
    case "select":
      return text;
    case "insert":
    case "delete":
    case "replace":
    case "paste":
    case "composition":
      // IME composition events carry inserted text: splice like insert.
      return text.slice(0, ev.from) + ev.inserted + text.slice(ev.to);
    case "reversal": {
      // Delete the inserted span, re-insert the deleted text at from.
      return text.slice(0, ev.from) + ev.inserted + text.slice(ev.from + ev.deleted.length);
    }
    default:
      return text;
  }
}

export function reduceTrace(events: TraceEvent[], throughSeq?: number): string {
  const sorted = [...events].sort((a, b) => a.seq - b.seq);
  let text = "";
  for (const ev of sorted) {
    if (throughSeq !== undefined && ev.seq > throughSeq) break;
    text = applyEvent(text, ev);
  }
  return text;
}

export function eventFromChange(args: {
  origin: Origin;
  kind: TransitionKind;
  from: number;
  to: number;
  inserted: string;
  deleted: string;
  selection: { anchor: number; head: number };
  seq?: number;
}): TraceEvent {
  return {
    id: newId(),
    seq: args.seq ?? 0,
    t: Date.now(),
    origin: args.origin,
    kind: args.kind,
    from: args.from,
    to: args.to,
    inserted: args.inserted,
    deleted: args.deleted,
    selection: { ...args.selection },
  };
}

export function appendReversal(events: TraceEvent[], targetId: string): TraceEvent {
  const target = events.find((e) => e.id === targetId);
  if (!target) {
    throw new Error(`appendReversal: no event with id ${targetId}`);
  }
  const lastSeq = events.reduce((m, e) => Math.max(m, e.seq), 0);
  return {
    id: newId(),
    seq: lastSeq + 1,
    t: Date.now(),
    origin: "undo",
    kind: "reversal",
    from: target.from,
    to: target.to,
    // inserted = what the reversal puts back (what the target deleted)
    // deleted   = what the reversal removes (what the target inserted)
    inserted: target.deleted,
    deleted: target.inserted,
    selection: { anchor: target.from, head: target.from + target.deleted.length },
    reversalOf: target.id,
  };
}
