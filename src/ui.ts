import { Compartment, EditorState, Transaction, type TransactionSpec } from "@codemirror/state";
import { EditorView, keymap } from "@codemirror/view";
import { defaultKeymap } from "@codemirror/commands";
import { markdown } from "@codemirror/lang-markdown";
import type { TraceEvent } from "./trace";
import { sessionStart, newId } from "./trace";
import { replayAt } from "./replay";
import { transactionToEvent } from "./editor";
import { detectHost, mayWriteToJournal, validateVaultName, type DurableHost } from "./journal";
import { projectGhosts, DEFAULT_MIN_CHARS } from "./ghosts";
import { compileContext } from "./compile";
import { stetProposal, type Proposal } from "./proposal";
import { complete } from "./byok";
import { myVoice, writerPrompts } from "./voice";

export function createStet(
  root: HTMLElement,
  opts?: { complete?: (context: string) => Promise<string> }
): { destroy(): void } {
  root.innerHTML = "";

  const shell = document.createElement("div");
  shell.className = "stet-shell";

  const room = document.createElement("main");
  room.className = "stet-room";

  const status = document.createElement("div");
  status.className = "stet-status";
  status.textContent = "In memory";

  const editorHost = document.createElement("div");
  editorHost.className = "stet-editor-host";

  const panel = document.createElement("aside");
  panel.className = "stet-panel";

  const panelHead = document.createElement("h2");
  panelHead.textContent = "Trace";
  const panelNote = document.createElement("p");
  panelNote.className = "stet-panel-note";
  panelNote.textContent = "Append-only. The draft is lossy; this log is not.";

  const scrubWrap = document.createElement("div");
  scrubWrap.className = "stet-scrub";

  const returnBtn = document.createElement("button");
  returnBtn.className = "stet-return";
  returnBtn.textContent = "Return to now";
  returnBtn.style.display = "none";

  const scrub = document.createElement("input");
  scrub.type = "range";
  scrub.min = "0";
  scrub.max = "0";
  scrub.value = "0";
  scrub.setAttribute("aria-label", "Scrub replay position");

  const scrubLabel = document.createElement("span");
  scrubLabel.className = "stet-scrub-label";
  scrubLabel.textContent = "now";

  const eventList = document.createElement("ol");
  eventList.className = "stet-events";

  scrubWrap.append(returnBtn, scrub, scrubLabel);

  const ghostsHead = document.createElement("h2");
  ghostsHead.textContent = "Ghosts";
  const ghostsNote = document.createElement("p");
  ghostsNote.className = "stet-panel-note";
  ghostsNote.textContent = "Deleted text, projected from the trace at display time.";
  const ghostsControls = document.createElement("div");
  ghostsControls.className = "stet-ghosts-controls";
  const minCharsLabel = document.createElement("label");
  minCharsLabel.textContent = "min chars";
  const minCharsInput = document.createElement("input");
  minCharsInput.type = "number";
  minCharsInput.min = "1";
  minCharsInput.step = "1";
  minCharsInput.value = String(DEFAULT_MIN_CHARS);
  minCharsInput.setAttribute("aria-label", "Ghost minimum deleted characters");
  minCharsLabel.append(minCharsInput);
  ghostsControls.append(minCharsLabel);
  const ghostsList = document.createElement("ol");
  ghostsList.className = "stet-ghosts";

  const contextHead = document.createElement("h2");
  contextHead.textContent = "Context";
  const contextNote = document.createElement("p");
  contextNote.className = "stet-panel-note";
  contextNote.textContent =
    "The context a model would be allowed to see, compiled from the trace. You inspect it; it is sent only after you type a key and an endpoint, and the reply is a proposal, not the manuscript.";
  const contextControls = document.createElement("div");
  contextControls.className = "stet-context-controls";
  const contextRefreshBtn = document.createElement("button");
  contextRefreshBtn.className = "stet-context-refresh";
  contextRefreshBtn.textContent = "Refresh";
  const contextOmitted = document.createElement("span");
  contextOmitted.className = "stet-context-omitted";
  contextOmitted.style.display = "none";
  contextControls.append(contextRefreshBtn, contextOmitted);
  const contextPreview = document.createElement("pre");
  contextPreview.className = "stet-context-preview";
  contextPreview.setAttribute("aria-label", "Compiled context preview");
  contextPreview.textContent = "";

  // Slice 5: in-memory BYOK fields. The key is password-style, never
  // persisted, never traced, never logged.
  const byokWrap = document.createElement("div");
  byokWrap.className = "stet-byok";
  const endpointInput = document.createElement("input");
  endpointInput.type = "text";
  endpointInput.className = "stet-byok-input";
  endpointInput.autocomplete = "off";
  endpointInput.placeholder = "https://…/chat/completions";
  endpointInput.setAttribute("aria-label", "Model endpoint");
  const keyInput = document.createElement("input");
  keyInput.type = "password";
  keyInput.className = "stet-byok-input";
  keyInput.autocomplete = "off";
  keyInput.setAttribute("aria-label", "Model API key");
  const modelInput = document.createElement("input");
  modelInput.type = "text";
  modelInput.className = "stet-byok-input";
  modelInput.autocomplete = "off";
  modelInput.placeholder = "model id";
  modelInput.setAttribute("aria-label", "Model id");
  const promptInput = document.createElement("textarea");
  promptInput.className = "stet-byok-prompt";
  promptInput.autocomplete = "off";
  promptInput.placeholder = "prompt (in memory)";
  promptInput.setAttribute("aria-label", "Writer prompt");
  byokWrap.append(endpointInput, keyInput, modelInput, promptInput);

  const contextSendBtn = document.createElement("button");
  contextSendBtn.className = "stet-context-send";
  contextSendBtn.textContent = "Send";
  contextSendBtn.disabled = true;
  contextSendBtn.title = "Key and endpoint required";

  const byokError = document.createElement("p");
  byokError.className = "stet-byok-error";
  byokError.style.display = "none";

  const proposalWrap = document.createElement("div");
  proposalWrap.className = "stet-proposal";
  proposalWrap.style.display = "none";
  const proposalHead = document.createElement("h2");
  proposalHead.textContent = "Proposal";
  const proposalNote = document.createElement("p");
  proposalNote.className = "stet-panel-note";
  proposalNote.textContent = "model text enters the manuscript only if you stet it.";
  const proposalLabel = document.createElement("p");
  proposalLabel.className = "stet-proposal-label";
  const proposalPre = document.createElement("pre");
  proposalPre.className = "stet-proposal-pre";
  proposalPre.setAttribute("aria-label", "Model proposal");
  const proposalControls = document.createElement("div");
  proposalControls.className = "stet-proposal-controls";
  const stetBtn = document.createElement("button");
  stetBtn.className = "stet-proposal-stet";
  stetBtn.textContent = "Stet";
  const discardBtn = document.createElement("button");
  discardBtn.className = "stet-proposal-discard";
  discardBtn.textContent = "Discard";
  proposalControls.append(stetBtn, discardBtn);
  proposalWrap.append(proposalHead, proposalNote, proposalLabel, proposalPre, proposalControls);

  // Slice 6: My voice panel. Read-only reconstruction with model
  // events stripped, plus the in-memory writer prompts.
  const voiceWrap = document.createElement("div");
  voiceWrap.className = "stet-voice";
  const voiceHead = document.createElement("h2");
  voiceHead.textContent = "My voice";
  const voiceNote = document.createElement("p");
  voiceNote.className = "stet-panel-note";
  voiceNote.textContent =
    "The manuscript with model events stripped; plus the prompts you typed.";
  const voiceManuscript = document.createElement("pre");
  voiceManuscript.className = "stet-voice-manuscript";
  voiceManuscript.setAttribute("aria-label", "Writer manuscript");
  voiceManuscript.textContent = "";
  const voicePrompts = document.createElement("ol");
  voicePrompts.className = "stet-voice-prompts";
  voiceWrap.append(voiceHead, voiceNote, voiceManuscript, voicePrompts);

  panel.append(
    panelHead,
    panelNote,
    scrubWrap,
    eventList,
    ghostsHead,
    ghostsNote,
    ghostsControls,
    ghostsList,
    contextHead,
    contextNote,
    contextControls,
    contextPreview,
    byokWrap,
    contextSendBtn,
    byokError,
    proposalWrap,
    voiceWrap
  );

  // Slice 7: footer carries status, the current vault name, and Lock.
  const footer = document.createElement("div");
  footer.className = "stet-footer";
  const vaultNameSpan = document.createElement("span");
  vaultNameSpan.className = "stet-vault-name";
  const lockBtn = document.createElement("button");
  lockBtn.className = "stet-lock";
  lockBtn.textContent = "Lock";
  lockBtn.setAttribute("aria-label", "Lock vault");
  footer.append(status, vaultNameSpan, lockBtn);

  room.append(editorHost);
  shell.append(room, panel);
  root.append(shell, footer);

  // ---- Slice 7: the vault gate (host only; Vite never sees it) ----
  const gate = document.createElement("div");
  gate.className = "stet-gate";
  const gateHead = document.createElement("h1");
  gateHead.textContent = "Vaults";
  const gateError = document.createElement("p");
  gateError.className = "stet-gate-error";
  gateError.style.display = "none";
  const gateList = document.createElement("div");
  gateList.className = "stet-gate-list";
  const unlockRow = document.createElement("div");
  unlockRow.className = "stet-gate-unlock";
  unlockRow.style.display = "none";
  const unlockName = document.createElement("span");
  unlockName.className = "stet-gate-unlock-name";
  const unlockInput = document.createElement("input");
  unlockInput.type = "password";
  unlockInput.className = "stet-gate-input";
  unlockInput.autocomplete = "off";
  unlockInput.setAttribute("aria-label", "Vault passphrase");
  const unlockBtn = document.createElement("button");
  unlockBtn.className = "stet-gate-btn";
  unlockBtn.textContent = "Unlock";
  unlockRow.append(unlockName, unlockInput, unlockBtn);
  const createHead = document.createElement("h2");
  createHead.textContent = "New vault";
  const createRow = document.createElement("div");
  createRow.className = "stet-gate-create";
  const createNameInput = document.createElement("input");
  createNameInput.type = "text";
  createNameInput.className = "stet-gate-input";
  createNameInput.autocomplete = "off";
  createNameInput.placeholder = "name";
  createNameInput.setAttribute("aria-label", "New vault name");
  const createPassInput = document.createElement("input");
  createPassInput.type = "password";
  createPassInput.className = "stet-gate-input";
  createPassInput.autocomplete = "off";
  createPassInput.placeholder = "passphrase";
  createPassInput.setAttribute("aria-label", "New vault passphrase");
  const createBtn = document.createElement("button");
  createBtn.className = "stet-gate-btn";
  createBtn.textContent = "Create";
  createRow.append(createNameInput, createPassInput, createBtn);
  gate.append(gateHead, gateError, gateList, unlockRow, createHead, createRow);
  root.append(gate);

  const events: TraceEvent[] = [];
  // Slice 6: in-memory writer prompts. Never persisted, never traced,
  // never journaled; never includes the model reply. Declared here,
  // above the first render/pushEvent path, because renderVoice reads
  // it during render on session start.
  const prompts: string[] = [];
  let atFrontier = true;
  // While true, updateListener must not record any events: the
  // dispatch is a machine-driven replay/restore, not human editing.
  let restoring = false;
  let quarantinedRestore = false;
  // False on a durable host until create/open succeeds. Appends
  // before this would land as plaintext JSONL on a non-vault, and
  // nothing typed while the gate is up may be recorded.
  let vaultReady = false;

  const readOnlyCompartment = new Compartment();

  // Slice 1: no CodeMirror history. Undo must go through the trace
  // (appendReversal), so the default keymap is filtered of undo/redo.
  const noUndoKeymap = defaultKeymap.filter(
    (k) => k.key !== "Mod-z" && k.key !== "Mod-y" && k.key !== "Mod-Shift-z"
  );

  const view = new EditorView({
    state: EditorState.create({
      doc: "",
      extensions: [
        keymap.of(noUndoKeymap),
        EditorView.lineWrapping,
        markdown(),
        EditorState.readOnly.of(false),
        readOnlyCompartment.of([]),
        EditorView.updateListener.of((v) => {
          if (restoring) return;
          if (v.docChanged || v.selectionSet) {
            if (!atFrontier) return; // read-only during scrub: no events generated
            handleTransaction(v.transactions);
          }
        }),
      ],
    }),
    parent: editorHost,
  });

  // Seq allocation is local to this editor instance. When a journal is
  // loaded, this is reset to lastValidSeq + 1 before any event is pushed.
  let eventSeq = 2;

  const host: DurableHost | false = detectHost();
  // Latest seq covered by a store-verified ack. "Local" only after the
  // journal acks an append covering the newest event.
  let ackedSeq = 0;
  // Current open vault, for the footer label. Empty while gated.
  // Cached catalog from the last vault_list, for name validation.
  let vaultsCache: { id: string; name: string }[] = [];

  // Boot: on a durable host nothing is visible or interactive until a
  // vault is open. In a browser there is no gate at all.
  if (host) {
    vaultReady = false;
    setReadonly(true);
    status.textContent = "Vault locked";
    showGate();
  } else {
    vaultReady = true;
    gate.style.display = "none";
    lockBtn.style.display = "none";
    vaultNameSpan.style.display = "none";
  }

  function handleTransaction(trs: readonly Transaction[]) {
    for (const tr of trs) {
      const ev = transactionToEvent(tr, tr.startState.doc.toString(), eventSeq);
      if (ev) {
        eventSeq += 1;
        pushEvent(ev);
      }
    }
  }

  function updateStatus() {
    if (quarantinedRestore) return; // keep quarantine message; never clears on return
    if (!atFrontier) return; // scrub handler owns status while viewing past
    const latest = events[events.length - 1]?.seq ?? 0;
    status.textContent = host && ackedSeq >= latest && latest > 0 ? "Local" : "In memory";
  }

  function pushEvent(ev: TraceEvent) {
    events.push(ev);
    if (atFrontier) {
      render();
    } else {
      // Event appended at frontier while viewing past: just note frontier moved.
      scrub.max = String(events.length - 1);
    }
    if (host && mayWriteToJournal({ vaultReady, quarantined: quarantinedRestore })) {
      host
        .append(ev)
        .then((r) => {
          if (r.ackedSeq >= ev.seq) {
            ackedSeq = Math.max(ackedSeq, r.ackedSeq);
            updateStatus();
          }
        })
        .catch(() => {
          // Failed append: durability unproven. Stay "In memory" —
          // never "Saved", never "Local".
        });
    }
  }

  function renderEvent(ev: TraceEvent): HTMLLIElement {
    const li = document.createElement("li");
    const kind = document.createElement("span");
    kind.className = "stet-kind";
    kind.textContent = ev.kind;
    const meta = document.createElement("span");
    meta.className = "stet-meta";
    const bits: string[] = [`${ev.seq}`, `${Math.round(ev.t)}ms`];
    if (ev.kind !== "select") {
      if (ev.deleted) bits.push(`- ${truncate(ev.deleted)}`);
      if (ev.inserted) bits.push(`+ ${truncate(ev.inserted)}`);
    }
    meta.textContent = bits.join(" ");
    li.append(kind, meta);
    li.dataset.seq = String(ev.seq);
    return li;
  }

  function truncate(s: string): string {
    const one = s.replace(/\n/g, "\\n");
    return one.length > 24 ? one.slice(0, 24) + "…" : one;
  }

  function render() {
    eventList.textContent = "";
    for (const ev of events) eventList.append(renderEvent(ev));
    eventList.scrollTop = eventList.scrollHeight;
    scrub.max = String(events.length - 1);
    if (atFrontier) {
      scrub.value = String(events.length - 1);
      scrubLabel.textContent = "now";
    }
    renderGhosts();
    renderContext();
    renderVoice();
  }

  function renderGhosts() {
    const ghosts = projectGhosts(events, { minChars: ghostMinChars() });
    ghostsList.textContent = "";
    if (ghosts.length === 0) {
      const li = document.createElement("li");
      li.className = "stet-ghosts-empty";
      li.textContent = "none";
      ghostsList.append(li);
      return;
    }
    for (const g of ghosts) {
      const li = document.createElement("li");
      const text = document.createElement("span");
      text.className = "stet-ghost-text";
      text.textContent = truncate(g.deleted);
      const seq = document.createElement("span");
      seq.className = "stet-ghost-seq";
      seq.textContent = `${g.seq}`;
      li.append(text, seq);
      ghostsList.append(li);
    }
  }

  // Slice 4: preview only. Compiles from the trace (never the live
  // draft), appends nothing, dispatches nothing. BYOK fields are never
  // part of the compiled text.
  function renderContext() {
    const compiled = compileContext(events);
    contextPreview.textContent = compiled.text;
    if (compiled.omitted > 0) {
      contextOmitted.textContent = `omitted ${compiled.omitted}`;
      contextOmitted.style.display = "";
    } else {
      contextOmitted.style.display = "none";
    }
  }

  contextRefreshBtn.addEventListener("click", () => {
    renderContext();
  });

  function ghostMinChars(): number {
    const n = Number(minCharsInput.value);
    return Number.isFinite(n) && n >= 1 ? Math.floor(n) : DEFAULT_MIN_CHARS;
  }

  minCharsInput.addEventListener("input", () => {
    renderGhosts();
  });
  minCharsInput.addEventListener("change", () => {
    renderGhosts();
  });

  function setReadonly(ro: boolean) {
    restoring = true;
    try {
      view.dispatch({
        effects: readOnlyCompartment.reconfigure(EditorState.readOnly.of(ro)),
      });
    } finally {
      restoring = false;
    }
    editorHost.classList.toggle("stet-readonly", ro);
  }

  function replaceDoc(text: string) {
    restoring = true;
    try {
      view.dispatch({
        changes: { from: 0, to: view.state.doc.length, insert: text },
      } as TransactionSpec);
    } finally {
      restoring = false;
    }
  }

  scrub.addEventListener("input", () => {
    const i = Number(scrub.value);
    const text = replayAt(events, i);
    const isNow = i >= events.length - 1;
    if (!isNow) {
      atFrontier = false;
      returnBtn.style.display = "";
      status.textContent = "Viewing past - read only";
      setReadonly(true);
    }
    replaceDoc(text);
    if (isNow && !atFrontier) returnToNow(true);
    if (!isNow) scrubLabel.textContent = `${i + 1}/${events.length}`;
    highlightSeq(i);
  });

  function highlightSeq(i: number) {
    const seq = events[i]?.seq;
    for (const li of Array.from(eventList.children) as HTMLElement[]) {
      li.classList.toggle("stet-current", li.dataset.seq === String(seq));
    }
  }

  function returnToNow(silent = false) {
    const text = replayAt(events, events.length - 1);
    if (!silent || view.state.doc.toString() !== text) {
      replaceDoc(text);
    }
    atFrontier = true;
    // Bug 2: never re-enable writing into a poisoned log. The
    // quarantined flag survives "Return to now"; we do not append
    // past garbage and we do not truncate it.
    if (quarantinedRestore) {
      setReadonly(true);
      status.textContent = "Journal quarantined - read only";
    } else {
      setReadonly(false);
      updateStatus();
    }
    returnBtn.style.display = "none";
    scrubLabel.textContent = "now";
    highlightSeq(events.length - 1);
    scrub.value = String(events.length - 1);
  }

  returnBtn.addEventListener("click", () => returnToNow());

  function restoreLoaded(r: { events: TraceEvent[]; lastValidSeq: number; quarantined: boolean }) {
    events.length = 0;
    for (const ev of r.events) events.push(ev);
    eventSeq = r.lastValidSeq + 1;
    ackedSeq = r.lastValidSeq;
    vaultReady = true;
    render();
    replaceDoc(replayAt(events, events.length - 1));
    if (r.quarantined) {
      quarantinedRestore = true;
      atFrontier = false;
      setReadonly(true);
      returnBtn.style.display = "";
      status.textContent = "Journal quarantined - read only";
    } else {
      atFrontier = true;
      setReadonly(false);
      updateStatus();
    }
  }

  // Post-open handler for a successful vault_open. A valid prefix
  // restores it; an empty prefix must still respect quarantine — an
  // unlocked vault whose first envelope is garbage stays read-only and
  // gets no sessionStart appended past the garbage.
  function finishOpen(r: { events: TraceEvent[]; lastValidSeq: number; quarantined: boolean }) {
    if (r.events.length > 0) {
      restoreLoaded(r);
    } else if (r.quarantined) {
      // Empty valid prefix but quarantined: read-only, no sessionStart.
      quarantinedRestore = true;
      atFrontier = false;
      vaultReady = true;
      setReadonly(true);
      status.textContent = "Journal quarantined - read only";
    } else {
      vaultReady = true;
      setReadonly(false);
      updateStatus();
      pushEvent(sessionStart());
    }
  }

  // ---- Gate plumbing ----

  function gateErrorShow(message: string) {
    gateError.textContent = message;
    gateError.style.display = "";
  }

  function gateErrorClear() {
    gateError.textContent = "";
    gateError.style.display = "none";
  }

  function hideUnlock() {
    unlockRow.style.display = "none";
    unlockInput.value = "";
    unlockBtn.dataset.id = "";
    unlockBtn.dataset.name = "";
  }

  async function refreshVaultList() {
    if (!host) return;
    try {
      const vaults = await host.list();
      vaultsCache = vaults;
      gateList.textContent = "";
      if (vaults.length === 0) {
        const p = document.createElement("p");
        p.className = "stet-gate-empty";
        p.textContent = "No vaults yet.";
        gateList.append(p);
        return;
      }
      for (const v of vaults) {
        const b = document.createElement("button");
        b.className = "stet-gate-vault";
        b.textContent = v.name;
        b.addEventListener("click", () => {
          gateErrorClear();
          unlockName.textContent = v.name;
          unlockBtn.dataset.id = v.id;
          unlockBtn.dataset.name = v.name;
          unlockRow.style.display = "";
          unlockInput.value = "";
          unlockInput.focus();
        });
        gateList.append(b);
      }
    } catch {
      gateErrorShow("Could not list vaults.");
    }
  }

  function showGate(message?: string) {
    shell.style.display = "none";
    footer.style.display = "none";
    gate.style.display = "";
    if (message) gateErrorShow(message);
    else gateErrorClear();
    hideUnlock();
    refreshVaultList();
  }

  function enterRoom(name: string) {
    vaultNameSpan.textContent = name;
    gate.style.display = "none";
    gateErrorClear();
    hideUnlock();
    shell.style.display = "";
    footer.style.display = "";
  }

  // Dump the key on the host side, then clear every in-memory trace of
  // the session: events, editor, BYOK fields, prompts, proposal.
  function lockVault() {
    if (!host) return;
    host
      .lock()
      .then(() => {
        vaultNameSpan.textContent = "";
        resetSession();
        status.textContent = "Vault locked";
        showGate();
      })
      .catch(() => {
        // lock failed on the host: keep the room, keep status honest.
      });
  }

  function resetSession() {
    events.length = 0;
    prompts.length = 0;
    eventSeq = 2;
    ackedSeq = 0;
    vaultReady = false;
    vaultNameSpan.textContent = "";
    quarantinedRestore = false;
    atFrontier = true;
    endpointInput.value = "";
    keyInput.value = "";
    modelInput.value = "";
    promptInput.value = "";
    hideProposal();
    byokErrorClear();
    updateSendEnabled();
    returnBtn.style.display = "none";
    scrubLabel.textContent = "now";
    scrub.max = "0";
    scrub.value = "0";
    render();
    replaceDoc("");
    setReadonly(true);
  }

  lockBtn.addEventListener("click", lockVault);

  unlockBtn.addEventListener("click", async () => {
    if (!host) return;
    const id = unlockBtn.dataset.id;
    const name = unlockBtn.dataset.name;
    const pw = unlockInput.value;
    unlockInput.value = "";
    if (!id || !name || !pw) return;
    try {
      const r = await host.open(id, pw);
      if (r.undecryptable || r.locked) {
        gateErrorShow("Wrong passphrase or unreadable vault.");
        unlockInput.focus();
        return;
      }
      enterRoom(name);
      finishOpen(r);
    } catch {
      gateErrorShow("Could not open the vault.");
    }
  });

  unlockInput.addEventListener("keydown", (e) => {
    if (e.key === "Enter") unlockBtn.click();
  });

  createBtn.addEventListener("click", async () => {
    if (!host) return;
    const name = createNameInput.value;
    const pw = createPassInput.value;
    const check = validateVaultName(
      name,
      vaultsCache.map((v) => v.name)
    );
    if (!check.ok) {
      gateErrorShow(check.error);
      return;
    }
    if (!pw) {
      gateErrorShow("Passphrase must not be empty.");
      return;
    }
    try {
      await host.create(check.name, pw);
      createNameInput.value = "";
      createPassInput.value = "";
      enterRoom(check.name);
      // Fresh vault: empty journal, so sessionStart at seq 1.
      events.length = 0;
      eventSeq = 2;
      ackedSeq = 0;
      quarantinedRestore = false;
      atFrontier = true;
      vaultReady = true;
      setReadonly(false);
      updateStatus();
      pushEvent(sessionStart());
    } catch (err) {
      const msg = err instanceof Error ? err.message : String(err);
      gateErrorShow(msg && msg !== "undefined" ? msg : "Could not create the vault.");
    }
  });

  createPassInput.addEventListener("keydown", (e) => {
    if (e.key === "Enter") createBtn.click();
  });

  // Vite/browser: no gate, in-memory session at seq 1, as today.
  if (!host) {
    pushEvent(sessionStart());
  }

  // ---- Slice 5: BYOK proposals ----

  let currentProposal: Proposal | null = null;
  let sending = false;

  function byokErrorShow(message: string) {
    byokError.textContent = message;
    byokError.style.display = "";
  }

  function byokErrorClear() {
    byokError.textContent = "";
    byokError.style.display = "none";
  }

  function updateSendEnabled() {
    const ok = keyInput.value.trim().length > 0 && endpointInput.value.trim().length > 0;
    contextSendBtn.disabled = sending || !ok;
    contextSendBtn.title = sending
      ? "Sending"
      : ok
        ? "Send compiled context"
        : "Key and endpoint required";
  }

  for (const input of [endpointInput, keyInput, modelInput]) {
    input.addEventListener("input", updateSendEnabled);
    input.addEventListener("change", updateSendEnabled);
  }
  updateSendEnabled();

  function showProposal(p: Proposal) {
    currentProposal = p;
    proposalLabel.textContent = p.modelLabel;
    proposalPre.textContent = p.text;
    proposalWrap.style.display = "";
  }

  function hideProposal() {
    currentProposal = null;
    proposalWrap.style.display = "none";
  }

  contextSendBtn.addEventListener("click", async () => {
    if (sending) return;
    if (!keyInput.value.trim() || !endpointInput.value.trim()) return;
    if (!atFrontier || quarantinedRestore || view.state.readOnly) {
      byokErrorShow("Cannot send while viewing the past or quarantined.");
      return;
    }
    byokErrorClear();
    sending = true;
    updateSendEnabled();
    // Slice 6: record the writer-typed prompt (never the reply) when
    // the request actually fires. Failed requests still list it.
    if (promptInput.value.trim().length > 0) {
      prompts.push(promptInput.value);
      renderVoice();
    }
    // Compile from the trace, never the live draft. Nothing is appended.
    const compiled = compileContext(events);
    const baseSeq = events.length ? events.reduce((m, e) => Math.max(m, e.seq), 0) : 0;
    const fn =
      opts?.complete ??
      ((ctx: string) =>
        complete(
          { endpoint: endpointInput.value, key: keyInput.value, model: modelInput.value },
          ctx
        ));
    try {
      const text = await fn(compiled.text);
      const modelLabel = modelInput.value.trim() || "model";
      showProposal({ id: newId(), baseSeq, text, modelLabel });
    } catch (err) {
      hideProposal();
      byokErrorShow(err instanceof Error ? err.message : "request failed");
    } finally {
      sending = false;
      updateSendEnabled();
    }
  });

  stetBtn.addEventListener("click", () => {
    if (!currentProposal) return;
    // Slice 5 hole: mirror Send's frontier/quarantine/readonly guard.
    // No replaceDoc, no pushEvent, no hideProposal, no seq increment.
    if (!atFrontier || quarantinedRestore || view.state.readOnly) {
      byokErrorShow("Cannot stet while viewing the past or quarantined.");
      return;
    }
    const ev = stetProposal(events, currentProposal, eventSeq);
    if (!ev) {
      byokErrorShow("Proposal is stale: the trace moved after it was made. Discard it.");
      return;
    }
    byokErrorClear();
    eventSeq += 1;
    // replaceDoc wraps restoring, so no human event is recorded for
    // model text; the stet event is the only record.
    replaceDoc(currentProposal.text);
    pushEvent(ev);
    hideProposal();
  });

  discardBtn.addEventListener("click", () => {
    hideProposal();
    byokErrorClear();
  });

  // Slice 6: My voice rendering. The manuscript is the trace with
  // origin === "model" events skipped; prompts come from the in-memory
  // list. The API key never reaches this code path.
  function renderVoice() {
    voiceManuscript.textContent = myVoice(events);
    voicePrompts.textContent = "";
    const list = writerPrompts(prompts);
    if (list.length === 0) {
      const li = document.createElement("li");
      li.className = "stet-voice-empty";
      li.textContent = "none";
      voicePrompts.append(li);
      return;
    }
    for (const p of list) {
      const li = document.createElement("li");
      li.textContent = p;
      voicePrompts.append(li);
    }
  }

  return {
    destroy() {
      view.destroy();
      root.textContent = "";
    },
  };
}
