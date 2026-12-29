window.__ModuleLoader__.load({
  id: '@stet/dsh-brand',
  factory(require) {
    const React = require('react')
    const h = React.createElement

    const BRAND_NAME = 'STET'
    const BRAND_SOURCE_ID = '@stet/dsh-brand'
    const STYLE_ID = 'stet-brand-client-css'
    const FAVICON_VERSION = 'cool-s-4'

    const STET_PALETTE_TOKENS = Object.freeze({
      '--dsw-alias-bg-base': Object.freeze({ light: '#FAF8F4', dark: '#090909' }),
      '--dsw-alias-bg-layer-1': Object.freeze({ light: '#F4F1EA', dark: '#111110' }),
      '--dsw-alias-bg-layer-2': Object.freeze({ light: '#EDE8DE', dark: '#171614' }),
      '--dsw-alias-bg-layer-3': Object.freeze({ light: '#E4DEC2', dark: '#201E1A' }),
      '--dsw-alias-bg-module-platform': Object.freeze({ light: '#F1EDE4', dark: '#0E0E0D' }),
      '--dsw-alias-bg-overlay': Object.freeze({ light: '#E8E3D8', dark: '#1A1916' }),
      '--dsw-alias-card-fill': Object.freeze({ light: '#F5F2EB', dark: '#11110F' }),
      '--dsw-alias-card-fill-hover': Object.freeze({ light: '#EDE8DE', dark: '#191815' }),
      '--dsw-specific-input-major': Object.freeze({ light: '#FFFFFF', dark: '#0F0F0E' }),
      '--dsw-specific-menu': Object.freeze({
        light: 'rgba(250, 248, 244, 0.96)',
        dark: 'rgba(14, 14, 13, 0.96)',
      }),
      '--dsw-menu-surface-fill': Object.freeze({
        light: 'rgba(250, 248, 244, 0.94)',
        dark: 'rgba(14, 14, 13, 0.94)',
      }),
      '--dsw-specific-sidebar-fill': Object.freeze({ light: '#F2EFE8', dark: '#0D0D0C' }),
      '--dsw-specific-sidebar-nav-item-active': Object.freeze({ light: '#E7E2D6', dark: '#1A1814' }),
      '--dsw-specific-sidebar-nav-item-active-accent': Object.freeze({
        light: 'rgba(158, 123, 30, 0.13)',
        dark: 'rgba(212, 175, 55, 0.16)',
      }),
      '--dsw-specific-sidebar-tint': Object.freeze({
        light: 'rgba(242, 239, 232, 0.72)',
        dark: 'rgba(13, 13, 12, 0.78)',
      }),
      '--dsw-alias-label-primary': Object.freeze({ light: '#141413', dark: '#F6F3EC' }),
      '--dsw-alias-label-primary-bluish': Object.freeze({ light: '#141413', dark: '#F6F3EC' }),
      '--dsw-alias-label-primary-dimmed': Object.freeze({ light: '#262420', dark: '#E7E2D6' }),
      '--dsw-alias-label-primary-foreground': Object.freeze({ light: '#FAF8F4', dark: '#090909' }),
      '--dsw-alias-label-primary-inverted': Object.freeze({ light: '#FAF8F4', dark: '#141413' }),
      '--dsw-alias-label-secondary': Object.freeze({ light: '#57534A', dark: '#B4AEA0' }),
      '--dsw-alias-label-tertiary': Object.freeze({ light: '#7A7469', dark: '#7F796D' }),
      '--dsw-alias-label-deep-diving': Object.freeze({ light: '#8E6D18', dark: '#D4AF37' }),
      '--dsw-alias-label-deep-diving-shimmer': Object.freeze({ light: '#CFA93B', dark: '#F3DC86' }),
      '--dsw-alias-link': Object.freeze({ light: '#9E7B1E', dark: '#D4AF37' }),
      '--dsw-alias-bg-document-selection': Object.freeze({
        light: 'rgba(158, 123, 30, 0.24)',
        dark: 'rgba(212, 175, 55, 0.28)',
      }),
      '--dsw-alias-trajectory-accent': Object.freeze({ light: '#9E7B1E', dark: '#D4AF37' }),
      '--dsw-alias-border-l1': Object.freeze({ light: 'rgba(20, 20, 19, 0.06)', dark: 'rgba(212, 175, 55, 0.10)' }),
      '--dsw-alias-border-l2': Object.freeze({ light: 'rgba(20, 20, 19, 0.11)', dark: 'rgba(212, 175, 55, 0.18)' }),
      '--dsw-alias-border-l2-darkmode-thin': Object.freeze({
        light: 'rgba(20, 20, 19, 0.10)',
        dark: 'rgba(212, 175, 55, 0.13)',
      }),
      '--dsw-alias-border-l3': Object.freeze({ light: 'rgba(158, 123, 30, 0.22)', dark: 'rgba(212, 175, 55, 0.28)' }),
      '--dsw-alias-border-l4': Object.freeze({ light: 'rgba(158, 123, 30, 0.34)', dark: 'rgba(212, 175, 55, 0.42)' }),
      '--dsw-alias-border-selected': Object.freeze({ light: '#9E7B1E', dark: '#D4AF37' }),
      '--dsw-alias-brand-primary': Object.freeze({ light: '#141413', dark: '#D4AF37' }),
      '--dsw-alias-brand-primary-invert': Object.freeze({ light: '#141413', dark: '#F6F3EC' }),
      '--dsw-alias-brand-primary-new-colorprimary-new-color': Object.freeze({ light: '#9E7B1E', dark: '#D4AF37' }),
      '--dsw-alias-brand-text': Object.freeze({ light: '#141413', dark: '#F6F3EC' }),
      '--dsw-alias-state-business-primary': Object.freeze({ light: '#9E7B1E', dark: '#D4AF37' }),
      '--dsw-alias-state-business-tertiary': Object.freeze({
        light: 'rgba(158, 123, 30, 0.12)',
        dark: 'rgba(212, 175, 55, 0.16)',
      }),
      '--dsw-focus-ring-color': Object.freeze({ light: '#9E7B1E', dark: '#D4AF37' }),
      '--dsw-alias-button-primary-fill': Object.freeze({ light: '#141413', dark: '#D4AF37' }),
      '--dsw-alias-button-primary-hover': Object.freeze({ light: '#2E2A22', dark: '#E2C258' }),
      '--dsw-alias-button-contrast-fill': Object.freeze({ light: '#141413', dark: '#D4AF37' }),
      '--dsw-alias-button-elevated-fill': Object.freeze({ light: '#FAF8F4', dark: '#171614' }),
      '--dsw-alias-button-floating-fill': Object.freeze({ light: '#FAF8F4', dark: '#171614' }),
      '--dsw-alias-button-floating-hover': Object.freeze({ light: '#EDE8DE', dark: '#211F1B' }),
      '--dsw-alias-button-info-fill': Object.freeze({ light: '#9E7B1E', dark: '#D4AF37' }),
      '--dsw-alias-button-info-hover': Object.freeze({ light: '#826415', dark: '#E2C258' }),
      '--dsw-alias-interactive-bg-hover': Object.freeze({
        light: 'rgba(20, 20, 19, 0.055)',
        dark: 'rgba(212, 175, 55, 0.09)',
      }),
      '--dsw-alias-interactive-bg-hover-solid': Object.freeze({ light: '#ECE7DC', dark: '#1E1C17' }),
      '--dsw-alias-interactive-bg-active': Object.freeze({
        light: 'rgba(158, 123, 30, 0.12)',
        dark: 'rgba(212, 175, 55, 0.16)',
      }),
      '--dsw-alias-interactive-bg-hover-accent': Object.freeze({
        light: 'rgba(158, 123, 30, 0.15)',
        dark: 'rgba(212, 175, 55, 0.22)',
      }),
    })

    const CLIENT_CSS = `
/* Tighter architectural border-radius scale across DSH & Stet surfaces */
:root,
body,
body[data-ds-dark-theme],
body:not([data-ds-dark-theme]) {
  --dsw-radius-xs: 2px;
  --dsw-radius-sm: 4px;
  --dsw-radius-md: 6px;
  --dsw-radius-lg: 8px;
  --dsw-radius-xl: 10px;
  --dsw-radius-panel: 10px;
}
.stet-brand-wordmark {
  display: inline-flex;
  align-items: center;
  gap: 0;
  margin-left: -9.5px;
  line-height: 1;
  color: var(--dsw-alias-label-primary);
  user-select: none;
}
.stet-brand-wordmark-svg {
  display: block;
  height: 12.5px;
  width: auto;
  overflow: visible;
}
.stet-brand-srOnly {
  position: absolute;
  width: 1px;
  height: 1px;
  padding: 0;
  margin: -1px;
  overflow: hidden;
  clip: rect(0, 0, 0, 0);
  white-space: nowrap;
  border: 0;
}
.stet-brand-heroWrap {
  display: contents;
}
.stet-brand-heroBackdrop {
  position: absolute;
  inset: 0;
  z-index: -1;
  pointer-events: none;
  overflow: hidden;
  background:
    radial-gradient(62% 44% at 50% 24%, color-mix(in srgb, var(--dsw-alias-state-business-primary) 7%, transparent) 0%, transparent 72%),
    linear-gradient(180deg, color-mix(in srgb, var(--dsw-alias-border-l1) 70%, transparent) 0%, transparent 180px);
}
.stet-brand-heroBackdrop::after {
  content: "";
  position: absolute;
  left: 50%;
  top: 0;
  width: min(760px, 88%);
  height: 1px;
  transform: translateX(-50%);
  background: linear-gradient(90deg, transparent, var(--dsw-alias-border-l2), transparent);
  opacity: 0.65;
}
.stet-brand-heroMark {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  color: var(--dsw-alias-label-primary);
}
::selection {
  background: color-mix(in srgb, var(--dsw-alias-state-business-primary) 24%, transparent);
}
/* Harmonize Focus Monitor HUD pill with black/gold theme and keep it clear of the Send button */
[data-dsh-focus-monitor-hud] {
  top: 10px !important;
  right: 52px !important;
  bottom: auto !important;
  color: var(--dsw-alias-label-primary) !important;
}
[data-dsh-focus-monitor-hud] .dshFocusMonitor-pill {
  border-radius: var(--dsw-radius-sm, 4px) !important;
  background: color-mix(in srgb, var(--dsw-alias-bg-layer-1) 92%, transparent) !important;
  border-color: var(--dsw-alias-border-l2) !important;
  color: var(--dsw-alias-label-secondary) !important;
  box-shadow: 0 2px 12px rgba(0, 0, 0, 0.35) !important;
}
[data-dsh-focus-monitor-hud] .dshFocusMonitor-pill:hover {
  border-color: var(--dsw-alias-state-business-primary) !important;
  color: var(--dsw-alias-label-primary) !important;
}
[data-dsh-focus-monitor-hud] .dshFocusMonitor-panel {
  top: 36px !important;
  bottom: auto !important;
  border-radius: var(--dsw-radius-md, 6px) !important;
  background: var(--dsw-alias-bg-layer-1) !important;
  border-color: var(--dsw-alias-border-l2) !important;
  color: var(--dsw-alias-label-primary) !important;
}
[data-dsh-focus-monitor-hud] .dshFocusMonitor-memeChip {
  color: var(--dsw-alias-label-primary) !important;
  background: var(--dsw-alias-state-business-tertiary) !important;
}
/* Subtle black & gold polish for Stet Essay Workbench margin rail */
body[data-ds-dark-theme] .stet-wb-marginRail {
  background: rgba(12, 12, 11, 0.82);
}
`.trim()

    function normalizeDocumentTitle(rawTitle) {
      const input = typeof rawTitle === 'string' ? rawTitle.trim() : ''
      if (!input) return BRAND_NAME
      if (/^(deepseek(\s+harness)?|dsh|stet)$/i.test(input)) return BRAND_NAME
      const stripped = input
        .replace(/\s*[-–—|·]\s*(deepseek(\s+harness)?|dsh)\s*$/i, '')
        .replace(/^(deepseek(\s+harness)?|dsh)\s*[-–—|·]\s*/i, '')
        .trim()
      if (!stripped || stripped.toLowerCase() === BRAND_NAME.toLowerCase()) return BRAND_NAME
      if (stripped.endsWith(`— ${BRAND_NAME}`) || stripped.endsWith(`- ${BRAND_NAME}`)) return stripped
      return `${stripped} — ${BRAND_NAME}`
    }

    const COOL_S_PATHS = Object.freeze([
      'M9.5 13.5 V8 L16 3 L22.5 8 V13.5 L19.25 16',
      'M22.5 18.5 V24 L16 29 L9.5 24 V18.5 L12.75 16',
      'M16 8 V13.5 L22.5 18.5',
      'M9.5 13.5 L16 18.5 V24',
    ])

    /**
     * Classic 90s "Cool S" (Universal S) rendered in burnished gold on a symmetric 3-column lattice.
     */
    function StetMarkSvg({ size = 24, medallion = false }) {
      const dim = Number.isFinite(size) && size > 0 ? size : 24
      const children = []
      if (medallion) {
        children.push(
          h('rect', {
            key: 'frame',
            x: '1.2',
            y: '1.2',
            width: '29.6',
            height: '29.6',
            rx: '8.5',
            fill: 'var(--dsw-alias-bg-layer-1)',
            stroke: 'var(--dsw-alias-border-l2)',
            strokeWidth: '1',
          }),
        )
      }
      const strokeW = medallion ? '1.65' : '2.05'
      const gradId = medallion ? 'stet-gold-mark-hero' : 'stet-gold-mark-side'
      children.push(
        h(
          'defs',
          { key: 'defs' },
          h(
            'linearGradient',
            { id: gradId, x1: '0', y1: '3', x2: '0', y2: '29', gradientUnits: 'userSpaceOnUse' },
            h('stop', { offset: '0%', stopColor: '#F3DF96' }),
            h('stop', { offset: '55%', stopColor: 'var(--dsw-alias-state-business-primary)' }),
            h('stop', { offset: '100%', stopColor: '#B58D24' }),
          ),
        ),
      )
      const inner = COOL_S_PATHS.map((d, idx) =>
        h('path', {
          key: `s${idx}`,
          d,
          stroke: `url(#${gradId})`,
          strokeWidth: strokeW,
          strokeLinecap: 'round',
          strokeLinejoin: 'round',
        }),
      )
      if (medallion) {
        children.push(h('g', { key: 'cool-s', transform: 'translate(16 16) scale(0.82) translate(-16 -16)' }, ...inner))
      } else {
        children.push(...inner)
      }
      return h(
        'svg',
        {
          width: dim,
          height: dim,
          viewBox: '0 0 32 32',
          fill: 'none',
          xmlns: 'http://www.w3.org/2000/svg',
          'aria-label': BRAND_NAME,
          'data-stet-brand-mark': medallion ? 'hero' : 'sidebar',
        },
        ...children,
      )
    }

    function StetSidebarMark({ size }) {
      return h(StetMarkSvg, { size: size ?? 22, medallion: false })
    }

    /**
     * Compact condensed architectural "TET" tail nestled right against the 90s Cool S waist
     * with matched 1.55px screen stroke weight and identical metallic gold luster -> "STET".
     */
    const WORDMARK_TAIL_PATHS = Object.freeze([
      // Condensed architectural T
      'M1 2 H10 M5.5 2 V16',
      // Condensed architectural E
      'M21.5 2 H13.5 V16 H21.5 M13.5 9 H20',
      // Condensed architectural T
      'M25 2 H34 M29.5 2 V16',
    ])

    function StetSidebarName() {
      return h(
        'span',
        { className: 'stet-brand-wordmark', 'data-stet-brand-name': '' },
        h(
          'svg',
          {
            className: 'stet-brand-wordmark-svg',
            viewBox: '0 0 35 18',
            fill: 'none',
            xmlns: 'http://www.w3.org/2000/svg',
            'aria-hidden': 'true',
          },
          h(
            'defs',
            null,
            h(
              'linearGradient',
              { id: 'stet-gold-wordmark', x1: '0', y1: '2', x2: '0', y2: '16', gradientUnits: 'userSpaceOnUse' },
              h('stop', { offset: '0%', stopColor: '#F3DF96' }),
              h('stop', { offset: '55%', stopColor: 'var(--dsw-alias-state-business-primary)' }),
              h('stop', { offset: '100%', stopColor: '#B58D24' }),
            ),
          ),
          ...WORDMARK_TAIL_PATHS.map((d, idx) =>
            h('path', {
              key: `w${idx}`,
              d,
              stroke: 'url(#stet-gold-wordmark)',
              strokeWidth: '2.25',
              strokeLinecap: 'round',
              strokeLinejoin: 'round',
            }),
          ),
        ),
        h('span', { className: 'stet-brand-srOnly' }, 'TET'),
      )
    }

    function StetHeroMark({ size }) {
      return h(
        'span',
        { className: 'stet-brand-heroMark' },
        h(StetMarkSvg, { size: size ?? 44, medallion: true }),
      )
    }

    function StetHeroFrame({ hero, children }) {
      return h(
        'div',
        { className: 'stet-brand-heroWrap', 'data-stet-hero-frame': hero ? 'active' : 'inactive' },
        hero ? h('div', { className: 'stet-brand-heroBackdrop', 'aria-hidden': 'true' }) : null,
        children,
      )
    }

    const CHROME_COPY_REPLACEMENTS = Object.freeze({
      'Signed in to DeepSeek': 'Settings',
      'Into the Unknown': 'Let it stand.',
    })

    const USER_CONTENT_SELECTOR =
      '[data-composer-input], [data-chat-turn], [data-stet-workbench-host], textarea, input, [contenteditable="true"], pre, code'

    function scrubChromeLabels(root) {
      if (!root || typeof document === 'undefined' || typeof document.createTreeWalker !== 'function') return
      const filter = typeof NodeFilter !== 'undefined' ? NodeFilter.SHOW_TEXT : 4
      const walker = document.createTreeWalker(root, filter)
      let node = walker.nextNode()
      while (node) {
        const raw = node.nodeValue
        if (raw) {
          const trimmed = raw.trim()
          const replacement = CHROME_COPY_REPLACEMENTS[trimmed]
          if (replacement) {
            const parent = node.parentElement
            const inUserContent = parent && typeof parent.closest === 'function' && parent.closest(USER_CONTENT_SELECTOR)
            if (!inUserContent) {
              node.nodeValue = raw.replace(trimmed, replacement)
            }
          }
        }
        node = walker.nextNode()
      }
    }

    function installDocumentIdentity() {
      if (typeof document === 'undefined') return () => {}
      let styleEl = document.getElementById(STYLE_ID)
      let createdStyle = false
      if (!styleEl && document.head) {
        styleEl = document.createElement('style')
        styleEl.id = STYLE_ID
        styleEl.textContent = CLIENT_CSS
        document.head.appendChild(styleEl)
        createdStyle = true
      }

      const syncFavicons = () => {
        if (!document.head || typeof document.querySelectorAll !== 'function') return
        const existing = Array.from(document.querySelectorAll('link[rel~="icon"], link[rel="apple-touch-icon"]'))
        for (const el of existing) {
          if (el.getAttribute && el.getAttribute('data-stet-favicon') === FAVICON_VERSION) return
          if (el.parentNode) el.parentNode.removeChild(el)
        }
        const defs = [
          { rel: 'icon', type: 'image/svg+xml', href: `./stet-favicon-dark.svg?v=${FAVICON_VERSION}` },
          { rel: 'icon', type: 'image/png', sizes: '64x64', href: `./stet-favicon.png?v=${FAVICON_VERSION}` },
          { rel: 'shortcut icon', href: `./favicon.ico?v=${FAVICON_VERSION}` },
          { rel: 'apple-touch-icon', href: `./stet-favicon.png?v=${FAVICON_VERSION}` },
        ]
        for (const def of defs) {
          const link = document.createElement('link')
          link.setAttribute('data-stet-favicon', FAVICON_VERSION)
          for (const [k, v] of Object.entries(def)) link.setAttribute(k, v)
          document.head.appendChild(link)
        }
      }

      const syncTitle = () => {
        const next = normalizeDocumentTitle(document.title)
        if (document.title !== next) document.title = next
      }
      syncTitle()
      syncFavicons()
      if (document.body) scrubChromeLabels(document.body)

      let observer = null
      let bodyObserver = null
      if (typeof MutationObserver === 'function' && document.head) {
        observer = new MutationObserver(() => syncTitle())
        const titleEl = document.querySelector('title')
        observer.observe(titleEl || document.head, {
          childList: true,
          characterData: true,
          subtree: true,
        })
      }
      if (typeof MutationObserver === 'function' && document.body) {
        bodyObserver = new MutationObserver((records) => {
          for (const rec of records) {
            if (rec.type === 'characterData' && rec.target?.parentElement) {
              scrubChromeLabels(rec.target.parentElement)
            } else if (rec.addedNodes) {
              for (const added of rec.addedNodes) {
                if (added && added.nodeType === 1) scrubChromeLabels(added)
                else if (added && added.nodeType === 3 && added.parentElement) scrubChromeLabels(added.parentElement)
              }
            }
          }
        })
        bodyObserver.observe(document.body, { childList: true, characterData: true, subtree: true })
      }

      return () => {
        if (observer) observer.disconnect()
        if (bodyObserver) bodyObserver.disconnect()
        if (createdStyle && styleEl && styleEl.parentNode) {
          styleEl.parentNode.removeChild(styleEl)
        }
      }
    }

    const inject = ['slots', 'theme']

    function apply(ctx) {
      if (typeof ctx.effect === 'function') {
        if (ctx.theme && typeof ctx.theme.overrideTokens === 'function') {
          ctx.effect(
            () => ctx.theme.overrideTokens(BRAND_SOURCE_ID, STET_PALETTE_TOKENS),
            'stet-brand: theme palette',
          )
        }
        ctx.effect(() => installDocumentIdentity(), 'stet-brand: document identity')
      } else {
        if (ctx.theme && typeof ctx.theme.overrideTokens === 'function') {
          ctx.theme.overrideTokens(BRAND_SOURCE_ID, STET_PALETTE_TOKENS)
        }
        installDocumentIdentity()
      }

      if (ctx.slots && typeof ctx.slots.inject === 'function') {
        ctx.slots.inject('conversation.hero.frame', () =>
          ctx.slots.register({ name: 'conversation.hero.frame', id: 'stet-hero-frame' }, StetHeroFrame),
        )
        ctx.slots.inject('conversation.hero.brand.mark', () =>
          ctx.slots.register({ name: 'conversation.hero.brand.mark' }, StetHeroMark),
        )
        ctx.slots.inject('sidebar.brand.mark', () =>
          ctx.slots.inject('sidebar.brand.name', function* () {
            yield ctx.slots.register({ name: 'sidebar.brand.mark' }, StetSidebarMark)
            yield ctx.slots.register({ name: 'sidebar.brand.name' }, StetSidebarName)
          }),
        )
      }
    }

    return {
      inject,
      apply,
      BRAND_NAME,
      STET_PALETTE_TOKENS,
      normalizeDocumentTitle,
      StetSidebarMark,
      StetSidebarName,
      StetHeroMark,
      StetHeroFrame,
    }
  },
})
