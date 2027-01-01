// Native DSH Settings section (`settings.section`, id = 'stet') for configuring which LLM
// runs Stet's background jobs — especially the batched Meme Graph Extractor (`compile`).
//
// Reads live configured providers/models from DSH via `list_available_models` (with graceful
// fallback to manual `provider/model` entry), persists into `vault_meta['model_routing']` via
// `set_model_routing`, and updates the running `dsh-core` ontology compiler immediately.

import { callFieldHost } from '../../../packages/ui-shared/src/v8-field.js'

export const STET_SETTINGS_SECTION_ID = 'stet'

const ROLE_CARDS = Object.freeze([
  Object.freeze({
    role: 'compile',
    title: 'Meme Graph Extractor & Compiler',
    badge: 'compile',
    primary: true,
    hint: 'Processes writing episodes (kept text + deleted ghost cuts) and thread turns in batches to extract #memes and [deleted] <-- supersedes -- [kept] links. Pick a fast, cheap model; never hijacks your active chat model.',
    placeholder: 'provider/model (e.g. deepseek/deepseek-chat)',
  }),
  Object.freeze({
    role: 'gate',
    title: 'Active Mode Gate & Friction Gloss',
    badge: 'gate',
    primary: false,
    hint: 'Fast NO_OP filter for Active Mode & high-friction glosses. Inherits the Meme Extractor model when unset.',
    placeholder: 'Leave blank to inherit Meme Extractor',
  }),
  Object.freeze({
    role: 'draft',
    title: 'Margin Synthesis & Distillation',
    badge: 'draft',
    primary: false,
    hint: 'Model invoked for margin suggestions or synthesis.',
    placeholder: 'Leave blank to use chat fallback',
  }),
  Object.freeze({
    role: 'embed',
    title: 'Semantic Vector Embedder',
    badge: 'embed',
    primary: false,
    hint: 'Optional 384-d semantic embedder; falls back to free local Rust vectors when unset.',
    placeholder: 'e.g. text-embedding-3-small',
  }),
])

const STET_SETTINGS_CSS = `
.stet-set {
  display: flex;
  flex-direction: column;
  gap: 14px;
  color: var(--dsw-alias-label-primary, rgb(249, 250, 251));
  font-family: var(--dsw-font-family, -apple-system, BlinkMacSystemFont, "Segoe UI", sans-serif);
  font-size: 13px;
}
.stet-set-head { display: flex; flex-direction: column; gap: 4px; }
.stet-set-title { margin: 0; font-size: 17px; font-weight: 600; }
.stet-set-sub { margin: 0; font-size: 12.5px; color: var(--dsw-alias-label-secondary, rgb(180, 185, 192)); line-height: 1.5; }
.stet-set-card {
  display: flex;
  flex-direction: column;
  gap: 8px;
  padding: 13px 14px;
  border-radius: var(--dsw-radius-md, 10px);
  background: var(--dsw-alias-bg-layer-1, rgba(255, 255, 255, 0.04));
  border: 0.5px solid var(--dsw-alias-border-l2, rgba(255, 255, 255, 0.12));
}
.stet-set-card--primary {
  border-color: rgba(212, 175, 55, 0.42);
  background: rgba(212, 175, 55, 0.05);
}
.stet-set-row { display: flex; flex-wrap: wrap; align-items: center; gap: 8px; }
.stet-set-pill {
  display: inline-flex;
  align-items: center;
  padding: 1px 7px;
  border-radius: 999px;
  font-size: 11px;
  background: rgba(255, 255, 255, 0.07);
  color: var(--dsw-alias-label-secondary, rgb(207, 211, 214));
}
.stet-set-pill--active {
  background: rgba(52, 211, 153, 0.14);
  color: rgb(52, 211, 153);
}
.stet-set-hint { font-size: 12px; color: var(--dsw-alias-label-tertiary, rgb(160, 165, 172)); line-height: 1.45; }
.stet-set-select, .stet-set-input {
  height: 32px;
  padding: 0 9px;
  border-radius: var(--dsw-radius-sm, 7px);
  border: 0;
  box-shadow: inset 0 0 0 0.5px var(--dsw-alias-border-l2, rgba(255, 255, 255, 0.16));
  background: var(--dsw-specific-input-major, rgb(36, 36, 39));
  color: var(--dsw-alias-label-primary, rgb(249, 250, 251));
  font: inherit;
  font-size: 12.5px;
}
.stet-set-select { min-width: 220px; flex: 1 1 240px; }
.stet-set-input { flex: 1 1 180px; min-width: 140px; }
.stet-set-btn {
  height: 30px;
  padding: 0 11px;
  border-radius: var(--dsw-radius-sm, 7px);
  border: 0;
  box-shadow: inset 0 0 0 0.5px var(--dsw-alias-border-l2, rgba(255, 255, 255, 0.16));
  background: transparent;
  color: inherit;
  font: inherit;
  font-size: 12px;
  font-weight: 500;
  cursor: pointer;
}
.stet-set-btn:hover:not(:disabled) { background: rgba(255, 255, 255, 0.08); }
.stet-set-btn--primary {
  background: var(--dsw-alias-button-primary-fill, rgb(249, 250, 251));
  color: var(--dsw-alias-label-primary-foreground, rgb(15, 17, 21));
  box-shadow: none;
  font-weight: 600;
}
.stet-set-btn:disabled { opacity: 0.45; cursor: not-allowed; }
.stet-set-notice { padding: 8px 10px; border-radius: 7px; font-size: 12px; background: rgba(52, 211, 153, 0.12); border-left: 3px solid rgb(52, 211, 153); }
.stet-set-error { padding: 8px 10px; border-radius: 7px; font-size: 12px; background: rgba(242, 90, 90, 0.12); border-left: 3px solid rgb(242, 90, 90); color: rgb(248, 113, 113); }
`

function buildDraftsFromOverview(overview) {
  const cfg = overview?.config || {}
  const make = (slot) => ({
    route: typeof slot?.route === 'string' ? slot.route : '',
    endpoint: typeof slot?.endpoint === 'string' ? slot.endpoint : '',
    api_key_env: typeof slot?.api_key_env === 'string' ? slot.api_key_env : '',
    enabled: slot?.enabled !== false,
  })
  return {
    compile: make(cfg.compile),
    gate: make(cfg.gate),
    draft: make(cfg.draft),
    embed: make(cfg.embed),
    allow_chat_fallback_for_draft: cfg.allow_chat_fallback_for_draft !== false,
  }
}

export function createStetSettingsSection(React, options = {}) {
  const h = React.createElement
  const { useCallback, useEffect, useState } = React
  const fetchImpl = options.fetchImpl || globalThis.fetch
  const injectedCallV8 = options.callV8 || null

  return function StetSettingsSection() {
    const callV8 = useCallback(
      (method, params = {}) => (
        typeof injectedCallV8 === 'function'
          ? injectedCallV8(method, params)
          : callFieldHost(method, params, fetchImpl)
      ),
      [],
    )

    const [loading, setLoading] = useState(true)
    const [saving, setSaving] = useState(false)
    const [error, setError] = useState(null)
    const [notice, setNotice] = useState(null)
    const [providers, setProviders] = useState([])
    const [knownRoutes, setKnownRoutes] = useState(new Set())
    const [overview, setOverview] = useState(null)
    const [drafts, setDrafts] = useState(() => buildDraftsFromOverview(null))
    const [expandedAdvanced, setExpandedAdvanced] = useState({})

    const loadAll = useCallback(async () => {
      setLoading(true)
      setError(null)
      try {
        let modelData = null
        try {
          modelData = await callV8('list_available_models', {})
        } catch {
          modelData = null
        }
        const routing = modelData?.model_routing || await callV8('get_model_routing', {})
        const provs = Array.isArray(modelData?.providers) ? modelData.providers : []
        const routes = new Set()
        for (const p of provs) {
          for (const m of Array.isArray(p?.models) ? p.models : []) {
            if (typeof m?.route === 'string' && m.route) routes.add(m.route)
          }
        }
        setProviders(provs)
        setKnownRoutes(routes)
        setOverview(routing || null)
        setDrafts(buildDraftsFromOverview(routing))
      } catch (err) {
        setError(err?.message || String(err))
      } finally {
        setLoading(false)
      }
    }, [callV8])

    useEffect(() => {
      void loadAll()
    }, [loadAll])

    const saveSlot = useCallback(async (role, nextSlot) => {
      setSaving(true)
      setError(null)
      setNotice(null)
      try {
        const slot = {
          ...(nextSlot.route && nextSlot.route.trim() ? { route: nextSlot.route.trim() } : {}),
          ...(nextSlot.endpoint && nextSlot.endpoint.trim() ? { endpoint: nextSlot.endpoint.trim() } : {}),
          ...(nextSlot.api_key_env && nextSlot.api_key_env.trim() ? { api_key_env: nextSlot.api_key_env.trim() } : {}),
          enabled: nextSlot.enabled !== false,
        }
        const latest = await callV8('set_model_routing', { [role]: slot })
        if (latest && typeof latest === 'object') {
          setOverview(latest)
          setDrafts(buildDraftsFromOverview(latest))
        }
        setNotice(slot.route ? `Assigned ${slot.route} to ${role}.` : `Updated ${role} routing.`)
      } catch (err) {
        setError(err?.message || String(err))
      } finally {
        setSaving(false)
      }
    }, [callV8])

    const clearSlot = useCallback(async (role) => {
      setSaving(true)
      setError(null)
      setNotice(null)
      try {
        const latest = await callV8('set_model_routing', { clear_roles: [role] })
        if (latest && typeof latest === 'object') {
          setOverview(latest)
          setDrafts(buildDraftsFromOverview(latest))
        }
        setNotice(`Cleared ${role} model override.`)
      } catch (err) {
        setError(err?.message || String(err))
      } finally {
        setSaving(false)
      }
    }, [callV8])

    const toggleDraftFallback = useCallback(async () => {
      setSaving(true)
      setError(null)
      setNotice(null)
      try {
        const nextVal = !drafts.allow_chat_fallback_for_draft
        const latest = await callV8('set_model_routing', { allow_chat_fallback_for_draft: nextVal })
        if (latest && typeof latest === 'object') {
          setOverview(latest)
          setDrafts(buildDraftsFromOverview(latest))
        }
        setNotice(`Draft chat fallback set to ${nextVal ? 'ON' : 'OFF'}.`)
      } catch (err) {
        setError(err?.message || String(err))
      } finally {
        setSaving(false)
      }
    }, [callV8, drafts.allow_chat_fallback_for_draft])

    return h('section', {
      className: 'stet-set',
      'aria-label': 'Stet Model Settings',
      'data-stet-settings-section': '',
    },
    h('style', null, STET_SETTINGS_CSS),
    h('header', { className: 'stet-set-head' },
      h('h2', { className: 'stet-set-title' }, 'Stet · Background LLM Routing'),
      h('p', { className: 'stet-set-sub' },
        'Choose which configured LLM handles Stet\'s batched Meme Graph extraction, ghost cut classification, and background jobs. Changes apply immediately without restarting DSH.')),

    error ? h('div', { className: 'stet-set-error', role: 'alert' }, error) : null,
    notice ? h('div', { className: 'stet-set-notice', role: 'status' }, notice) : null,

    loading && !overview
      ? h('div', { className: 'stet-set-hint' }, 'Loading Stet model routing…')
      : ROLE_CARDS.map((card) => {
        const slot = drafts[card.role] || { route: '', endpoint: '', api_key_env: '', enabled: true }
        const eff = overview?.effective?.[card.role] || null
        const defaultCustomOpen = Boolean(slot.route) && !knownRoutes.has(slot.route)
        const showCustom = expandedAdvanced[card.role] !== undefined
          ? Boolean(expandedAdvanced[card.role])
          : defaultCustomOpen
        const selectValue = !slot.enabled
          ? '__disabled__'
          : (slot.route
            ? (knownRoutes.has(slot.route) ? slot.route : '__custom__')
            : (showCustom ? '__custom__' : ''))

        return h('div', {
          key: card.role,
          className: `stet-set-card${card.primary ? ' stet-set-card--primary' : ''}`,
          'data-stet-settings-role': card.role,
        },
        h('div', { className: 'stet-set-row' },
          h('strong', null, card.title),
          h('span', { className: 'stet-set-pill' }, card.badge),
          eff?.route
            ? h('span', { className: 'stet-set-pill stet-set-pill--active', 'data-stet-settings-active': card.role }, `active: ${eff.route}`)
            : h('span', { className: 'stet-set-pill' }, eff?.source === 'autowire_only' ? 'unset (disabled)' : (eff?.source || 'unset'))),
        h('div', { className: 'stet-set-hint' }, card.hint),

        h('div', { className: 'stet-set-row' },
          h('select', {
            className: 'stet-set-select',
            'aria-label': `${card.title} model`,
            'data-stet-settings-model-select': card.role,
            value: selectValue,
            disabled: saving,
            onChange: (ev) => {
              const val = ev.target.value
              if (val === '__custom__') {
                setExpandedAdvanced((prev) => ({ ...prev, [card.role]: true }))
                return
              }
              if (val === '__disabled__') {
                const nextSlot = { ...slot, enabled: false }
                setDrafts((prev) => ({ ...prev, [card.role]: nextSlot }))
                void saveSlot(card.role, nextSlot)
                return
              }
              if (val === '') {
                void clearSlot(card.role)
                return
              }
              const nextSlot = { ...slot, route: val, enabled: true }
              setDrafts((prev) => ({ ...prev, [card.role]: nextSlot }))
              void saveSlot(card.role, nextSlot)
            },
          },
          h('option', { value: '' }, card.role === 'compile' ? 'Unset (no LLM extraction)' : 'Default / Inherit'),
          providers.map((p) => (
            Array.isArray(p.models) && p.models.length > 0
              ? h('optgroup', { key: p.id, label: p.name || p.id },
                p.models.map((m) => h('option', { key: m.route, value: m.route }, `${p.id}/${m.id}`)))
              : null
          )),
          h('option', { value: '__custom__' }, 'Custom provider/model…'),
          h('option', { value: '__disabled__' }, 'Disabled')),

          h('button', {
            type: 'button',
            className: 'stet-set-btn',
            onClick: () => setExpandedAdvanced((prev) => ({ ...prev, [card.role]: !showCustom })),
          }, showCustom ? 'Hide custom' : 'Custom / CLI'),

          card.role === 'draft' ? h('button', {
            type: 'button',
            className: 'stet-set-btn',
            disabled: saving,
            onClick: () => { void toggleDraftFallback() },
          }, drafts.allow_chat_fallback_for_draft ? 'Chat fallback: ON' : 'Chat fallback: OFF') : null),

        showCustom ? h('div', { className: 'stet-set-row' },
          h('input', {
            type: 'text',
            className: 'stet-set-input',
            'aria-label': `${card.role} custom provider/model`,
            'data-stet-settings-route-input': card.role,
            placeholder: card.placeholder,
            value: slot.route,
            disabled: saving,
            onChange: (ev) => setDrafts((prev) => ({
              ...prev,
              [card.role]: { ...prev[card.role], route: ev.target.value, enabled: true },
            })),
          }),
          h('input', {
            type: 'text',
            className: 'stet-set-input',
            'aria-label': `${card.role} headless HTTP endpoint`,
            placeholder: 'Optional headless URL',
            value: slot.endpoint,
            disabled: saving,
            onChange: (ev) => setDrafts((prev) => ({
              ...prev,
              [card.role]: { ...prev[card.role], endpoint: ev.target.value },
            })),
          }),
          h('input', {
            type: 'text',
            className: 'stet-set-input',
            style: { flex: '0 1 160px' },
            'aria-label': `${card.role} API key env var`,
            placeholder: 'Key ENV (CLI)',
            value: slot.api_key_env,
            disabled: saving,
            onChange: (ev) => setDrafts((prev) => ({
              ...prev,
              [card.role]: { ...prev[card.role], api_key_env: ev.target.value },
            })),
          }),
          h('button', {
            type: 'button',
            className: 'stet-set-btn stet-set-btn--primary',
            'data-stet-settings-save': card.role,
            disabled: saving,
            onClick: () => { void saveSlot(card.role, slot) },
          }, saving ? 'Saving…' : 'Save')) : null)
      }))
  }
}
