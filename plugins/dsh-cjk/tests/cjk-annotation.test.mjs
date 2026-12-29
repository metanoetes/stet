// Tests for Stet CJK offline lexicon, 3-tier provenance & LLM cache, `/api/stet-cjk` HTTP route,
// React `<CjkText />`, React-safe DOM observer, floating popover, and CodeMirror 6 inline ruby.

import test from 'node:test'
import assert from 'node:assert/strict'
import { mkdtempSync, readFileSync, rmSync, statSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { fileURLToPath } from 'node:url'
import { createRequire } from 'node:module'

import { createCjkLexicon, applyToneSandhi, toneOfSyllable } from '../host/cjk-lexicon.js'
import { createCjkApiHandler, createCjkHttpHandler, parseLlmGlossReply } from '../host/cjk-route.js'
import { createCjkClient, hasCjk, toneOf } from '../src/cjk-client.js'
import { createCjkPopoverController } from '../src/cjk-popover.js'
import { createCjkTextComponent } from '../src/cjk-react.js'
import { createCjkCm6Extension, buildRuneToUtf16Offsets } from '../src/cjk-cm6.js'
import { installCjkDomObserver } from '../src/cjk-dom.js'
import { apply as applyCjkHost } from '../index.js'
import { createCjkBrowserPlugin } from '../src/client.js'

const require = createRequire(import.meta.url)
const React = require('react')
const { JSDOM } = require('jsdom')
const { EditorState } = await import('@codemirror/state')
const { EditorView } = await import('@codemirror/view')

const BUNDLED_LEXICON_GZ = fileURLToPath(new URL('../data/cjk-lexicon.json.gz', import.meta.url))

function tempDir() {
  return mkdtempSync(join(tmpdir(), 'stet-cjk-test-'))
}

test('bundled offline lexicon groups classical simplified, traditional, modern phrases & applies tone sandhi', () => {
  const dir = tempDir()
  try {
    const lex = createCjkLexicon({ lexiconPath: BUNDLED_LEXICON_GZ, userDataDir: dir })

    const { results, chars } = lex.annotateBatch([
      '大学之道，在明明德，在亲民，在止于至善。',
      '大學之道，無為而治，為政以德',
      '人工智能和银行不是你好',
      '【文 · 字与典】无为 (wú wéi) — 「为无为，则无不治。」',
    ])

    assert.deepEqual(
      results[0].spans.map((s) => s.word),
      ['大学之道', '在', '明明德', '在', '亲民', '在', '止于至善'],
    )
    assert.equal(results[0].spans[0].source, 'classical-override')
    assert.match(results[0].spans[0].gloss, /Great Learning/i)
    assert.equal(results[0].spans[0].pinyin, 'dà xué zhī dào')

    // Traditional glyphs match classical overrides while preserving original glyphs
    assert.deepEqual(results[1].spans.map((s) => s.word), ['大學之道', '無為而治', '為政以德'])
    assert.equal(results[1].spans[0].source, 'classical-override')
    assert.equal(results[1].spans[1].source, 'classical-override')
    assert.equal(results[1].spans[2].pinyin, 'wéi zhèng yǐ dé')
    assert.ok(chars['學']?.english?.length > 0)
    assert.ok(chars['為']?.english?.length > 0)

    // Modern Chinese + tone sandhi
    const r2 = results[2]
    assert.deepEqual(r2.spans.find((s) => s.word === '不是')?.charPinyin, ['bú', 'shì'])
    assert.deepEqual(r2.spans.find((s) => s.word === '你好')?.charPinyin, ['ní', 'hǎo'])
    assert.deepEqual(r2.spans.find((s) => s.word === '银行')?.charPinyin, ['yín', 'háng'])
    assert.ok(r2.spans.some((s) => s.word === '人工智能' && s.source === 'CC-CEDICT'))

    // wen card groups 无为 as classical override
    assert.ok(results[3].spans.some((s) => s.word === '无为' && s.source === 'classical-override'))
  } finally {
    rmSync(dir, { recursive: true, force: true })
  }
})

test('tone sandhi and tone detection handle tone-marked and numeric pinyin', () => {
  assert.deepEqual(applyToneSandhi(['你', '好'], ['nǐ', 'hǎo']), ['ní', 'hǎo'])
  assert.deepEqual(applyToneSandhi(['不', '是'], ['bù', 'shì']), ['bú', 'shì'])
  assert.deepEqual(applyToneSandhi(['不', '知'], ['bù', 'zhī']), ['bù', 'zhī'])
  assert.equal(toneOfSyllable('dào'), 4)
  assert.equal(toneOfSyllable('xing2'), 2)
  assert.equal(toneOfSyllable('ma5'), 0)
  assert.equal(toneOf('míng'), 2)
  assert.equal(hasCjk('hello world'), false)
  assert.equal(hasCjk('hello 世界'), true)
  assert.deepEqual(buildRuneToUtf16Offsets('a𠀀b'), [0, 1, 3, 4])
})

test('3-tier provenance: LLM fallback persists offline (0600), never mutates segmentation, Pin promotes to Tier 1', async () => {
  const dir = tempDir()
  try {
    let llmCalls = 0
    const call = createCjkApiHandler({
      lexiconData: {
        version: 1,
        overrides: {},
        pinyinOverrides: {},
        t2s: {},
        words: { 道德: ['dào dé', 'virtue; morality'] },
        chars: {
          玄: [['xuán'], ['dark; mysterious']],
          牝: [['pìn'], ['female (of animals)']],
          道: [['dào'], ['the Way']],
          德: [['dé'], ['virtue']],
        },
      },
      userDataDir: dir,
      resolveCompileRoute: () => ({ provider: 'deepseek', model: 'deepseek-chat' }),
      callModel: async () => {
        llmCalls += 1
        return {
          ok: true,
          text: '```json\n{"pinyin":"xuán pìn","gloss":"the mysterious female (Daoist metaphor)"}\n```',
        }
      },
    })

    const before = await call('annotate', { texts: ['玄牝道德'] })
    assert.deepEqual(before.value.results[0].spans.map((s) => s.word), ['玄', '牝', '道德'])

    // Explicit click fallback persists atomically to Tier 3 cache with 0600 perms
    const fb1 = await call('gloss_fallback', { word: '玄牝', context: '谷神不死，是谓玄牝' })
    assert.equal(fb1.ok, true)
    assert.equal(fb1.value.available, true)
    assert.equal(fb1.value.cached, false)
    assert.equal(fb1.value.source, 'llm')
    assert.equal(fb1.value.model, 'deepseek/deepseek-chat')
    assert.equal(llmCalls, 1)

    const cachePath = join(dir, 'cjk-llm-cache.json')
    assert.equal(statSync(cachePath).mode & 0o777, 0o600)

    // Second lookup reads offline Tier 3 cache with 0 LLM calls
    const fb2 = await call('gloss_fallback', { word: '玄牝' })
    assert.equal(fb2.value.cached, true)
    assert.equal(llmCalls, 1)

    // Tier 3 AI entry must NEVER mutate deterministic word segmentation
    const afterLlm = await call('annotate', { texts: ['玄牝道德'] })
    assert.deepEqual(afterLlm.value.results[0].spans.map((s) => s.word), ['玄', '牝', '道德'])

    // Pin promotes to Tier 1 personal override, clears Tier 3, and drives segmentation
    const pinned = await call('pin_override', {
      word: '玄牝',
      pinyin: 'xuán pìn',
      gloss: 'the mysterious female (Daodejing §6)',
    })
    assert.equal(pinned.ok, true)
    assert.equal(pinned.value.source, 'personal')

    const afterPin = await call('annotate', { texts: ['玄牝道德'] })
    assert.deepEqual(afterPin.value.results[0].spans.map((s) => s.word), ['玄牝', '道德'])
    assert.equal(afterPin.value.results[0].spans[0].source, 'personal')
    assert.equal(JSON.parse(readFileSync(cachePath, 'utf8')).entries['玄牝'], undefined)
  } finally {
    rmSync(dir, { recursive: true, force: true })
  }
})

test('HTTP handler enforces POST, same-origin, JSON, and closed method allowlist', async () => {
  const dir = tempDir()
  try {
    const call = createCjkApiHandler({
      lexiconData: { version: 1, overrides: {}, pinyinOverrides: {}, t2s: {}, words: {}, chars: {} },
      userDataDir: dir,
    })
    const handler = createCjkHttpHandler({ call })

    async function invoke({ method = 'POST', headers = {}, body = '' }) {
      let status = 0
      let responseText = ''
      const req = {
        method,
        headers,
        async *[Symbol.asyncIterator]() {
          if (body) yield Buffer.from(body, 'utf8')
        },
      }
      const res = {
        setHeader() {},
        writeHead(s) { status = s },
        end(txt) { responseText = txt },
      }
      await handler(req, res)
      return { status, json: JSON.parse(responseText) }
    }

    assert.equal((await invoke({ method: 'GET' })).status, 405)
    assert.equal((await invoke({
      headers: { host: '127.0.0.1:3000', origin: 'https://evil.example' },
      body: JSON.stringify({ method: 'annotate', params: { texts: ['你好'] } }),
    })).status, 403)
    const unknown = await invoke({
      headers: { host: '127.0.0.1:3000', origin: 'http://127.0.0.1:3000' },
      body: JSON.stringify({ method: 'drop_table', params: {} }),
    })
    assert.equal(unknown.json.ok, false)
    assert.equal(unknown.json.error.code, 'unknown_method')
    assert.equal(parseLlmGlossReply('not json'), null)
  } finally {
    rmSync(dir, { recursive: true, force: true })
  }
})

test('JSDOM: React <CjkText>, React-safe DOM observer, floating popover, and CM6 inline mark ruby', async () => {
  const dom = new JSDOM('<!doctype html><html><head></head><body><div id="chat"></div><div id="react"></div><div id="cm"></div></body></html>', {
    url: 'http://localhost/',
  })
  const { window } = dom
  const { document } = window
  const rafTimers = new Set()
  window.requestAnimationFrame = (cb) => {
    const id = setTimeout(() => {
      rafTimers.delete(id)
      cb(Date.now())
    }, 1)
    rafTimers.add(id)
    return id
  }
  window.cancelAnimationFrame = (id) => {
    rafTimers.delete(id)
    clearTimeout(id)
  }

  const savedGlobals = {}
  const keys = ['IS_REACT_ACT_ENVIRONMENT', 'window', 'document', 'Window', 'Document', 'Element', 'HTMLElement', 'Node', 'Text', 'Range', 'MutationObserver', 'getComputedStyle', 'requestAnimationFrame', 'cancelAnimationFrame']
  for (const k of keys) savedGlobals[k] = globalThis[k]

  globalThis.IS_REACT_ACT_ENVIRONMENT = true
  globalThis.window = window
  globalThis.document = document
  globalThis.Window = window.Window
  globalThis.Document = window.Document
  globalThis.Element = window.Element
  globalThis.HTMLElement = window.HTMLElement
  globalThis.Node = window.Node
  globalThis.Text = window.Text
  globalThis.Range = window.Range
  globalThis.MutationObserver = window.MutationObserver
  globalThis.getComputedStyle = window.getComputedStyle.bind(window)
  globalThis.requestAnimationFrame = window.requestAnimationFrame
  globalThis.cancelAnimationFrame = window.cancelAnimationFrame

  const dir = tempDir()
  try {
    const { createRoot } = require('react-dom/client')
    const apiCall = createCjkApiHandler({
      lexiconPath: BUNDLED_LEXICON_GZ,
      userDataDir: dir,
    })
    // Pre-warm base lexicon so JSDOM UI timing stays crisp and deterministic
    await apiCall('annotate', { texts: ['热身'] })

    const client = createCjkClient({
      doc: document,
      storage: null,
      batchDelayMs: 5,
      fetchImpl: async (_url, init) => {
        const parsed = JSON.parse(init.body)
        const payload = await apiCall(parsed.method, parsed.params)
        return { ok: true, status: 200, json: async () => payload }
      },
    })
    const popover = createCjkPopoverController({ doc: document, win: window, client })

    // 1. React-safe DOM observer (DSH Chat surface)
    const chat = document.getElementById('chat')
    const p = document.createElement('p')
    const origText = document.createTextNode('大学之道在明明德')
    p.appendChild(origText)
    const code = document.createElement('code')
    code.textContent = '大学之道'
    chat.appendChild(p)
    chat.appendChild(code)

    const obs = installCjkDomObserver({ root: chat, doc: document, client, popover, settleMs: 10 })
    await new Promise((r) => setTimeout(r, 80))

    assert.equal(code.querySelector('.stet-cjk-word'), null)
    assert.equal(origText.parentNode, p)
    assert.equal(origText.data, '')
    const domWords = Array.from(p.querySelectorAll('.stet-cjk-word'))
    assert.deepEqual(domWords.map((el) => el.dataset.cjkWord), ['大学之道', '在', '明明德'])

    // Click opens popover with classical gloss + per-char breakdown + tone toggle
    domWords[0].click()
    assert.equal(popover.isOpen(), true)
    const popEl = document.querySelector('[data-stet-cjk-popover]')
    assert.match(popEl.textContent, /Great Learning/i)
    assert.match(popEl.textContent, /classical \(curated\)/i)
    // Tone colors default to ON (matching the-big-learn palette), and Tones button toggles them
    assert.equal(document.documentElement.dataset.stetCjkTones, 'on')
    Array.from(popEl.querySelectorAll('button')).find((b) => b.textContent === 'Tones').click()
    assert.equal(document.documentElement.dataset.stetCjkTones, 'off')
    Array.from(popEl.querySelectorAll('button')).find((b) => b.textContent === 'Tones').click()
    assert.equal(document.documentElement.dataset.stetCjkTones, 'on')
    popover.close()

    // React unmount of original text node never throws NotFoundError and cleans up mirror
    assert.doesNotThrow(() => p.removeChild(origText))
    await new Promise((r) => setTimeout(r, 20))
    assert.equal(p.querySelector('[data-stet-cjk-mirror]'), null)
    obs.dispose()

    // 2. React <CjkText /> (Stet Console & Workbench surfaces)
    const CjkText = createCjkTextComponent(React, { client, popover })
    const reactHost = document.getElementById('react')
    const root = createRoot(reactHost)
    await React.act(async () => {
      root.render(React.createElement(CjkText, { text: '修身齐家治国平天下' }))
    })
    await React.act(async () => {
      await new Promise((r) => setTimeout(r, 60))
    })
    const reactWords = Array.from(reactHost.querySelectorAll('.stet-cjk-word')).map((el) => el.dataset.cjkWord)
    assert.deepEqual(reactWords, ['修身', '齐家治国', '平天下'])
    await React.act(async () => {
      root.unmount()
    })

    // 3. CodeMirror 6 ViewPlugin (Draft editor: inline mark ruby without doc mutation)
    const docText = 'English intro\n大学之道，在明明德。\nPlain line'
    const view = new EditorView({
      state: EditorState.create({
        doc: docText,
        extensions: [createCjkCm6Extension({ client, popover, hoverDelayMs: 5 })],
      }),
      parent: document.getElementById('cm'),
    })
    await new Promise((r) => setTimeout(r, 120))
    assert.equal(view.state.doc.toString(), docText)
    assert.equal(document.querySelectorAll('.cm-line.stet-cjk-cm-line').length, 1)
    assert.deepEqual(
      Array.from(document.querySelectorAll('.stet-cjk-cm-word')).map((e) => e.getAttribute('data-cjk-word')),
      ['大学之道', '在', '明明德'],
    )
    const cmPy = Array.from(document.querySelectorAll('.stet-cjk-cm-char')).map((e) => e.getAttribute('data-py'))
    assert.equal(cmPy[0], 'dà')
    assert.equal(cmPy[1], 'xué')
    view.destroy()
  } finally {
    for (const id of rafTimers) clearTimeout(id)
    rafTimers.clear()
    await new Promise((r) => setTimeout(r, 20))
    rmSync(dir, { recursive: true, force: true })
    for (const k of keys) {
      if (savedGlobals[k] === undefined) delete globalThis[k]
      else globalThis[k] = savedGlobals[k]
    }
  }
})

test('@stet/dsh-cjk Host and Browser plugin boot standalone without Stet and expose window.__STET_CJK_BRIDGE__', () => {
  const registered = []
  const disposers = []
  const fakeWebServer = {
    register(route) {
      registered.push(route)
      return () => {}
    },
  }
  const fakeCtx = {
    get(key) {
      return key === 'webServer' ? fakeWebServer : null
    },
    inject(deps, fn) {
      if (deps.includes('webServer')) {
        fn({
          webServer: fakeWebServer,
          get: (k) => (k === 'webServer' ? fakeWebServer : null),
          effect: (factory) => {
            const d = factory()
            if (typeof d === 'function') disposers.push(d)
          },
        })
      }
    },
    effect(factory) {
      const d = factory()
      if (typeof d === 'function') disposers.push(d)
    },
  }

  applyCjkHost(fakeCtx, {})
  assert.equal(registered.length, 1)
  assert.equal(registered[0].path, '/api/stet-cjk')
  for (const d of disposers) d()

  const dom = new JSDOM('<!doctype html><html><body><p>Hello</p></body></html>')
  const prevWindow = globalThis.window
  const prevDoc = globalThis.document
  const prevCustomEvent = globalThis.CustomEvent
  const prevMO = globalThis.MutationObserver
  globalThis.window = dom.window
  globalThis.document = dom.window.document
  globalThis.CustomEvent = dom.window.CustomEvent
  globalThis.MutationObserver = dom.window.MutationObserver
  try {
    const browserPlugin = createCjkBrowserPlugin()
    const dispose = browserPlugin.apply({})
    assert.ok(dom.window.__STET_CJK_BRIDGE__)
    assert.equal(typeof dom.window.__STET_CJK_BRIDGE__.renderCjk, 'function')
    assert.equal(typeof dom.window.__STET_CJK_BRIDGE__.createCm6Extension, 'function')
    dispose()
    assert.equal(dom.window.__STET_CJK_BRIDGE__, undefined)
  } finally {
    if (prevWindow === undefined) delete globalThis.window
    else globalThis.window = prevWindow
    if (prevDoc === undefined) delete globalThis.document
    else globalThis.document = prevDoc
    if (prevCustomEvent === undefined) delete globalThis.CustomEvent
    else globalThis.CustomEvent = prevCustomEvent
    if (prevMO === undefined) delete globalThis.MutationObserver
    else globalThis.MutationObserver = prevMO
  }
})
