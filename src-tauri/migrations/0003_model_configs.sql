-- 0003_model_configs: Phase 3 slice A. Two model configs, nothing else.
--
-- Exactly two slots (the PRIMARY KEY CHECK): `background` (the small, cheap model the Layer 3 worker runs
-- often) and `agent` (the frontier model the Main Writing Agent runs when summoned). They are different jobs and
-- never share a default (docs/DECISIONS.md, Phase 3 ruling).
--
-- `enabled` is 0 on first launch for BOTH slots: AI is off until the author turns it on in Settings. The rows
-- are seeded here rather than by application code, so "both configs are disabled" is a property of the schema
-- itself and a test can assert it right after migration.
--
-- There is NO key column and never will be. API keys live in the OS keychain under `stet.model.<config_id>`
-- (`keychain::model_key_ref`); whether a key exists is answered by asking the keychain, never by a flag here
-- that could drift. `base_url` NULL means the provider's documented default (Ollama on loopback).
CREATE TABLE model_configs (
  config_id  TEXT PRIMARY KEY CHECK (config_id IN ('background','agent')),
  kind       TEXT NOT NULL CHECK (kind IN ('ollama','openai-compatible','anthropic','gemini')),
  base_url   TEXT,                      -- NULL = the provider's documented default endpoint
  model_id   TEXT NOT NULL DEFAULT '',  -- never invented; picked from /api/tags (Ollama) or typed by the author
  enabled    INTEGER NOT NULL DEFAULT 0 CHECK (enabled IN (0,1)),
  updated_ms INTEGER NOT NULL
) STRICT;

INSERT INTO model_configs (config_id, kind, base_url, model_id, enabled, updated_ms) VALUES
  ('background', 'ollama', NULL, '', 0, 0),
  ('agent',       'ollama', NULL, '', 0, 0);
