# Vault-native essays

**Branch:** `feat/vault-essay`, in the isolated worktree `/Users/peterwei/wokshop/stet-vault-essay`.

## Why

The in-flight file-backed Essay mode requires choosing an absolute `.md` path. A writer should be
able to start an essay directly in Stet: the encrypted vault is already the home of posts, change
history, node anchors, lineage, taste evidence, Active Mode and Arrows.

## Behavior

- The Stet header has **New essay** (Thread view, outside Reader Mode).
- It calls the existing `createPost` host method with an initial `# Untitled essay` heading and opens
  the new post in the existing document-tab editor. No file picker or path is required.
- An essay document tab carries `autoSaveMs = 1200`. After a 1.2 s typing pause the Composer reuses
  its normal Save path (`updatePost` with its frozen `base_tx_id`, node ids, kinds and attributions).
  The Save button remains available and immediate.
- A successful save updates the tab's base tx through the existing `onSaved` flow. Autosave stops
  after an error so a stale write does not create a retry loop.
- No schema change is needed: an essay is an ordinary Stet post. If the tab is closed and reopened
  through the normal **Open** action, it edits as a normal document (manual Save), because the
  autosave flag is only in the open tab record.

## Not done in this slice

- No essay-specific list/board, explicit title field, or Markdown export yet.
- This branch is intentionally isolated from the uncommitted file-backed Essay and v8 work in the
  main checkout. Merge/reconciliation with that work is still required.
