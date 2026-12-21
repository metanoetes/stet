// Pure anchor planning + the Automerge/CM6 readers and writers around it.
//
// Everything in this directory except `paraField.ts` / `session.ts` is pure: no DOM, no CodeMirror, no clock.
export { splitParagraphs, firstInk } from "./split";
export type { Block, BlockKind } from "./split";
export { resolveAnchors } from "./resolve";
export type { Resolution, ResolvedBlock, Witness } from "./resolve";
export { classifyTransition, mapIndex } from "./classify";
export type { Edit, FreshBlock, PreEntry, PreState, Transition, Verdict } from "./classify";
export { planTransition } from "./plan";
export type { AnchorOp, Born, ParaEntry, Plan, PlanContext } from "./plan";
export { CUT_TTL_MS, LastCutRegister, hashText, normalizeForCut } from "./lastCut";
export type { CutRecord, PasteBirth } from "./lastCut";
export { carriers, nodeRows, origin } from "./lineage";
export type { AnchorRecord, EndKind, NodeRow } from "./lineage";
export { writeOps } from "./write";
export { plainAnchors, readWitnesses } from "../automerge/doc";
export { paraConfig, paraExtensions, paraField, setParas } from "./paraField";
export type { ParaConfig, ParaState } from "./paraField";
export { createSession } from "./session";
export type { Bound, LocalChange, Session, SessionDeps } from "./session";
