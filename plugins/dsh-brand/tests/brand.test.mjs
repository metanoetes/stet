import test from 'node:test'
import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import { dirname, join } from 'node:path'
import { fileURLToPath } from 'node:url'
import vm from 'node:vm'

import {
  BRAND_NAME,
  FAVICON_VERSION,
  PREPAINT_STYLE_ID,
  STET_PALETTE_TOKENS,
  normalizeDocumentTitle,
  renderCoolSIco,
  renderCoolSPng,
  transformBrandHtml,
} from '../brand-core.js'
import { apply as applyHost } from '../index.js'

const HERE = dirname(fileURLToPath(import.meta.url))
const CLIENT_SRC = readFileSync(join(HERE, '..', 'client.js'), 'utf8')

const SAMPLE_DSH_HTML = `<!doctype html>
<html lang="en">
  <head>
    <meta charset="utf-8" />
    <link rel="manifest" href="./manifest.webmanifest" />
    <link rel="apple-touch-icon" href="./apple-touch-icon.png" />
    <meta name="apple-mobile-web-app-title" content="DSH" />
    <link rel="icon" type="image/svg+xml" href="./favicon-dark.svg" media="(prefers-color-scheme: dark)" />
    <link rel="icon" type="image/svg+xml" href="./favicon.svg" media="(prefers-color-scheme: light)" />
    <title>DeepSeek Harness</title>
  </head>
  <body><div id="root"></div></body>
</html>`

test('transformBrandHtml strips DeepSeek/DSH identity and points all favicons to cache-busted Cool S routes', () => {
  const once = transformBrandHtml(SAMPLE_DSH_HTML)
  assert.match(once, /<title>STET<\/title>/)
  assert.match(once, /content="STET"/)
  assert.ok(!once.includes('DeepSeek'), 'HTML must not contain DeepSeek')
  assert.ok(!once.includes('content="DSH"'), 'meta app title must not remain DSH')
  assert.ok(!once.includes('./apple-touch-icon.png'), 'apple-touch-icon must be replaced')
  assert.ok(once.includes(`./stet-favicon-dark.svg?v=${FAVICON_VERSION}`))
  assert.ok(once.includes(`./stet-favicon-light.svg?v=${FAVICON_VERSION}`))
  assert.ok(once.includes(`./stet-favicon.png?v=${FAVICON_VERSION}`))
  assert.ok(once.includes(`id="${PREPAINT_STYLE_ID}"`))

  const twice = transformBrandHtml(once)
  assert.equal(twice, once, 'transformBrandHtml must be idempotent')
})

test('renderCoolSPng and renderCoolSIco emit valid PNG and ICO binaries', () => {
  const png = renderCoolSPng(64)
  assert.equal(png.subarray(0, 8).toString('hex'), '89504e470d0a1a0a', 'valid PNG signature')
  assert.equal(png.readUInt32BE(16), 64)
  assert.equal(png.readUInt32BE(20), 64)

  const ico = renderCoolSIco()
  assert.equal(ico.readUInt16LE(0), 0)
  assert.equal(ico.readUInt16LE(2), 1, 'ICO type = 1')
  assert.equal(ico.readUInt16LE(4), 1, '1 image in ICO')
  assert.equal(ico.subarray(22, 30).toString('hex'), '89504e470d0a1a0a', 'PNG payload inside ICO')
})

test('normalizeDocumentTitle cleans DeepSeek/DSH labels while preserving session titles', () => {
  assert.equal(normalizeDocumentTitle(''), 'STET')
  assert.equal(normalizeDocumentTitle('DeepSeek Harness'), 'STET')
  assert.equal(normalizeDocumentTitle('DSH'), 'STET')
  assert.equal(normalizeDocumentTitle('Stet'), 'STET')
  assert.equal(normalizeDocumentTitle('Essay Draft - DeepSeek Harness'), 'Essay Draft — STET')
  assert.equal(normalizeDocumentTitle('DSH · Morning Notes'), 'Morning Notes — STET')
  assert.equal(normalizeDocumentTitle('Essay Draft — STET'), 'Essay Draft — STET')
})

test('STET_PALETTE_TOKENS satisfies dsh-client-ui-theme { light, dark } validator', () => {
  const entries = Object.entries(STET_PALETTE_TOKENS)
  assert.ok(entries.length >= 25, 'expected comprehensive palette overrides')
  for (const [token, pair] of entries) {
    assert.ok(token.startsWith('--dsw-'), `token must start with --dsw-: ${token}`)
    assert.equal(typeof pair, 'object')
    assert.equal(typeof pair.light, 'string', `${token}.light must be string`)
    assert.equal(typeof pair.dark, 'string', `${token}.dark must be string`)
    assert.ok(pair.light.trim().length > 0 && pair.dark.trim().length > 0)
  }
  assert.equal(STET_PALETTE_TOKENS['--dsw-alias-label-deep-diving']?.dark, '#D4AF37')
  assert.equal(STET_PALETTE_TOKENS['--dsw-alias-label-deep-diving-shimmer']?.dark, '#F3DC86')
  assert.equal(STET_PALETTE_TOKENS['--dsw-alias-link']?.dark, '#D4AF37')
})

test('host apply() registers tapIndex and anonymous favicon routes and disposes cleanly', () => {
  let registeredTransform = null
  let tapDisposed = false
  const routes = new Map()
  const cleanups = []
  const fakeCtx = {
    inject(deps, cb) {
      assert.deepEqual(deps, ['webServer'])
      cb({
        webServer: {
          tapIndex(fn) {
            registeredTransform = fn
            return () => { tapDisposed = true }
          },
          register(spec) {
            routes.set(spec.path, spec)
            return () => { routes.delete(spec.path) }
          },
        },
        effect(fn) {
          cleanups.push(fn())
        },
      })
    },
  }
  applyHost(fakeCtx)
  assert.equal(typeof registeredTransform, 'function')
  assert.match(registeredTransform(SAMPLE_DSH_HTML), /<title>STET<\/title>/)
  for (const p of ['/favicon.ico', '/favicon.svg', '/favicon-dark.svg', '/apple-touch-icon.png', '/stet-favicon-dark.svg', '/stet-favicon.png']) {
    assert.ok(routes.has(p), `expected route ${p}`)
    assert.equal(routes.get(p).auth, 'anonymous')
  }
  cleanups.forEach((fn) => fn())
  assert.equal(tapDisposed, true)
  assert.equal(routes.size, 0)
})

test('client.js registers all 4 brand slots, overrides theme tokens, syncs favicons, and renders faceted STET wordmark', () => {
  let loadedMod = null
  const fakeReact = {
    createElement(type, props, ...children) {
      return { type, props: props || {}, children }
    },
  }
  const appended = []
  const sandbox = {
    window: {
      __ModuleLoader__: {
        load(def) {
          assert.equal(def.id, '@stet/dsh-brand')
          loadedMod = def.factory((id) => {
            if (id === 'react') return fakeReact
            throw new Error(`unexpected require: ${id}`)
          })
        },
      },
    },
    document: {
      title: 'DeepSeek Harness',
      head: { appendChild(el) { appended.push(el) } },
      getElementById() { return null },
      querySelector() { return null },
      querySelectorAll() { return [] },
      createElement(tag) {
        const attrs = {}
        return {
          tag,
          id: '',
          textContent: '',
          parentNode: null,
          setAttribute(k, v) { attrs[k] = v },
          getAttribute(k) { return attrs[k] },
          attrs,
        }
      },
    },
  }
  vm.runInNewContext(CLIENT_SRC, sandbox)
  assert.ok(loadedMod)
  assert.deepEqual(Array.from(loadedMod.inject), ['slots', 'theme'])
  assert.deepEqual(
    JSON.parse(JSON.stringify(loadedMod.STET_PALETTE_TOKENS)),
    JSON.parse(JSON.stringify(STET_PALETTE_TOKENS)),
    'client.js and brand-core.js palette tokens must stay in sync',
  )

  const registeredSlots = new Map()
  let overridden = null
  let themeDisposed = false
  const cleanups = []
  const fakeClientCtx = {
    effect(fn) {
      cleanups.push(fn())
    },
    theme: {
      overrideTokens(source, tokens) {
        overridden = { source, tokens }
        return () => { themeDisposed = true }
      },
    },
    slots: {
      inject(slotName, fn) {
        const res = fn()
        if (res && typeof res[Symbol.iterator] === 'function') {
          for (const _ of res) { /* exhaust generator */ }
        }
      },
      register(meta, component) {
        registeredSlots.set(meta.name, { meta, component })
        return () => registeredSlots.delete(meta.name)
      },
    },
  }

  loadedMod.apply(fakeClientCtx)

  assert.equal(sandbox.document.title, BRAND_NAME)
  assert.equal(overridden.source, '@stet/dsh-brand')
  assert.ok(appended.some((el) => el.tag === 'link' && el.attrs.rel === 'icon' && el.attrs.href.includes('stet-favicon-dark.svg')))

  for (const slot of [
    'sidebar.brand.mark',
    'sidebar.brand.name',
    'conversation.hero.brand.mark',
    'conversation.hero.frame',
  ]) {
    assert.ok(registeredSlots.has(slot), `missing slot registration: ${slot}`)
  }

  const sideName = registeredSlots.get('sidebar.brand.name').component({})
  assert.equal(sideName.children[0].type, 'svg')
  assert.equal(sideName.children[1].children[0], 'TET')

  cleanups.forEach((fn) => { if (typeof fn === 'function') fn() })
  assert.equal(themeDisposed, true)
})
