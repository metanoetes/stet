/**
 * Pure brand tokens, 90s Cool S SVG/PNG/ICO favicons, web manifest, and HTML/title transforms
 * for `@stet/dsh-brand`.
 * Zero external dependencies — rasterizes anti-aliased PNG & ICO favicons via `node:zlib`.
 */

import { deflateSync } from 'node:zlib'

export const BRAND_NAME = 'STET'
export const BRAND_SOURCE_ID = '@stet/dsh-brand'
export const FAVICON_VERSION = 'cool-s-4'

/** Exact 14-segment 90s Cool S ("Universal S") geometry on a symmetric 32x32 lattice. */
export const COOL_S_PATHS = Object.freeze([
  'M9.5 13.5 V8 L16 3 L22.5 8 V13.5 L19.25 16',
  'M22.5 18.5 V24 L16 29 L9.5 24 V18.5 L12.75 16',
  'M16 8 V13.5 L22.5 18.5',
  'M9.5 13.5 L16 18.5 V24',
])

const COOL_S_SEGMENTS = Object.freeze([
  // Top chevron & upper bars
  [9.5, 13.5, 9.5, 8],
  [9.5, 8, 16, 3],
  [16, 3, 22.5, 8],
  [22.5, 8, 22.5, 13.5],
  [22.5, 13.5, 19.25, 16],
  // Bottom chevron & lower bars
  [22.5, 18.5, 22.5, 24],
  [22.5, 24, 16, 29],
  [16, 29, 9.5, 24],
  [9.5, 24, 9.5, 18.5],
  [9.5, 18.5, 12.75, 16],
  // Center twist ribbons & middle bars
  [16, 8, 16, 13.5],
  [16, 13.5, 22.5, 18.5],
  [9.5, 13.5, 16, 18.5],
  [16, 18.5, 16, 24],
])

const COOL_S_PATH_D = COOL_S_PATHS.join(' ')

/** Pure-black favicon with burnished gold 90s Cool S (used for both dark and light OS schemes). */
export const STET_FAVICON_BLACK_SVG = `<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 32 32" fill="none">
  <rect x="0" y="0" width="32" height="32" fill="#000000"/>
  <path d="${COOL_S_PATH_D}" stroke="#D4AF37" stroke-width="2.2" stroke-linecap="round" stroke-linejoin="round"/>
</svg>`

export const STET_FAVICON_LIGHT_SVG = STET_FAVICON_BLACK_SVG
export const STET_FAVICON_DARK_SVG = STET_FAVICON_BLACK_SVG

function svgToDataUri(svg) {
  return `data:image/svg+xml,${encodeURIComponent(svg.replace(/\s+/g, ' ').trim())}`
}

export const STET_FAVICON_LIGHT_URI = svgToDataUri(STET_FAVICON_LIGHT_SVG)
export const STET_FAVICON_DARK_URI = svgToDataUri(STET_FAVICON_DARK_SVG)

export const STET_MANIFEST_URI = `data:application/manifest+json,${encodeURIComponent(JSON.stringify({
  name: BRAND_NAME,
  short_name: BRAND_NAME,
  display: 'standalone',
  background_color: '#090909',
  theme_color: '#090909',
  icons: [
    { src: `./stet-favicon.png?v=${FAVICON_VERSION}`, sizes: '64x64', type: 'image/png' },
    { src: `./stet-favicon-dark.svg?v=${FAVICON_VERSION}`, sizes: 'any', type: 'image/svg+xml' },
  ],
}))}`

// --- Minimal zero-dependency PNG + ICO rasterizer for universal Chrome/Safari/Arc favicons ---

const CRC_TABLE = (() => {
  const table = new Uint32Array(256)
  for (let n = 0; n < 256; n += 1) {
    let c = n
    for (let k = 0; k < 8; k += 1) {
      c = (c & 1) ? (0xedb88320 ^ (c >>> 1)) : (c >>> 1)
    }
    table[n] = c >>> 0
  }
  return table
})()

function crc32(buf) {
  let c = 0xffffffff
  for (let i = 0; i < buf.length; i += 1) {
    c = CRC_TABLE[(c ^ buf[i]) & 0xff] ^ (c >>> 8)
  }
  return (c ^ 0xffffffff) >>> 0
}

function pngChunk(type, data) {
  const typeBuf = Buffer.from(type, 'ascii')
  const len = Buffer.alloc(4)
  len.writeUInt32BE(data.length, 0)
  const crcBuf = Buffer.alloc(4)
  crcBuf.writeUInt32BE(crc32(Buffer.concat([typeBuf, data])), 0)
  return Buffer.concat([len, typeBuf, data, crcBuf])
}

function distToSegment(px, py, x1, y1, x2, y2) {
  const dx = x2 - x1
  const dy = y2 - y1
  const lenSq = dx * dx + dy * dy
  let t = lenSq === 0 ? 0 : ((px - x1) * dx + (py - y1) * dy) / lenSq
  t = Math.max(0, Math.min(1, t))
  return Math.hypot(px - (x1 + t * dx), py - (y1 + t * dy))
}

function clampByte(v) {
  return Math.max(0, Math.min(255, Math.round(v)))
}

/**
 * Render an anti-aliased RGBA PNG of the gold 90s Cool S on a solid pure-black (#000000) background.
 */
export function renderCoolSPng(size = 64) {
  const raw = Buffer.alloc((size * 4 + 1) * size)
  const scale = 32 / size
  const strokeHalf = 1.2 // in 32x32 coordinate space
  const aa = Math.max(0.45, scale * 0.9)

  for (let y = 0; y < size; y += 1) {
    const rowStart = y * (size * 4 + 1)
    raw[rowStart] = 0 // filter type 0
    const vy = (y + 0.5) * scale
    for (let x = 0; x < size; x += 1) {
      const vx = (x + 0.5) * scale

      // Solid pure black background (#000000)
      let r = 0
      let g = 0
      let b = 0

      // Gold 90s Cool S stroke (#F0D882 top -> #D4AF37 mid -> #B89128 bottom)
      let minSeg = Infinity
      for (const [x1, y1, x2, y2] of COOL_S_SEGMENTS) {
        const d = distToSegment(vx, vy, x1, y1, x2, y2)
        if (d < minSeg) minSeg = d
      }
      const sCov = Math.max(0, Math.min(1, (strokeHalf - minSeg) / aa + 0.5))
      if (sCov > 0) {
        const gradT = Math.max(0, Math.min(1, (vy - 3) / 26))
        const sr = 240 + (184 - 240) * gradT
        const sg = 216 + (145 - 216) * gradT
        const sb = 130 + (40 - 130) * gradT
        r = sr * sCov
        g = sg * sCov
        b = sb * sCov
      }

      const off = rowStart + 1 + x * 4
      raw[off] = clampByte(r)
      raw[off + 1] = clampByte(g)
      raw[off + 2] = clampByte(b)
      raw[off + 3] = 255
    }
  }

  const sig = Buffer.from([137, 80, 78, 71, 13, 10, 26, 10])
  const ihdr = Buffer.alloc(13)
  ihdr.writeUInt32BE(size, 0)
  ihdr.writeUInt32BE(size, 4)
  ihdr[8] = 8 // bit depth
  ihdr[9] = 6 // RGBA
  ihdr[10] = 0
  ihdr[11] = 0
  ihdr[12] = 0

  return Buffer.concat([
    sig,
    pngChunk('IHDR', ihdr),
    pngChunk('IDAT', deflateSync(raw)),
    pngChunk('IEND', Buffer.alloc(0)),
  ])
}

/** Wrap a 32x32 PNG into a standards-compliant `.ico` container. */
export function renderCoolSIco() {
  const png = renderCoolSPng(32)
  const header = Buffer.alloc(22)
  header.writeUInt16LE(0, 0) // reserved
  header.writeUInt16LE(1, 2) // ICO type
  header.writeUInt16LE(1, 4) // 1 image
  header[6] = 32 // width
  header[7] = 32 // height
  header[8] = 0 // palette colors
  header[9] = 0 // reserved
  header.writeUInt16LE(1, 10) // color planes
  header.writeUInt16LE(32, 12) // bits per pixel
  header.writeUInt32LE(png.length, 14) // image byte size
  header.writeUInt32LE(22, 18) // offset to PNG payload
  return Buffer.concat([header, png])
}

/**
 * Alabaster & antique gold (light) / True black & burnished gold (dark) palette overrides.
 */
export const STET_PALETTE_TOKENS = Object.freeze({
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

export const PREPAINT_STYLE_ID = 'stet-brand-prepaint'

export const PREPAINT_STYLE_CSS = `
:root {
  color-scheme: light dark;
  --dsw-radius-xs: 2px;
  --dsw-radius-sm: 4px;
  --dsw-radius-md: 6px;
  --dsw-radius-lg: 8px;
  --dsw-radius-xl: 10px;
  --dsw-radius-panel: 10px;
}
html, body { background-color: #FAF8F4; color: #141413; }
@media (prefers-color-scheme: dark) {
  html, body { background-color: #090909; color: #F6F3EC; }
}
body[data-ds-dark-theme] { background-color: #090909; color: #F6F3EC; }
body:not([data-ds-dark-theme]) { background-color: #FAF8F4; color: #141413; }
`.trim()

/**
 * Strip DeepSeek/DSH brand strings from `<title>` while keeping session titles intact.
 */
export function normalizeDocumentTitle(rawTitle, brandName = BRAND_NAME) {
  const input = typeof rawTitle === 'string' ? rawTitle.trim() : ''
  if (!input) return brandName
  if (/^(deepseek(\s+harness)?|dsh|stet)$/i.test(input)) return brandName
  const stripped = input
    .replace(/\s*[-–—|·]\s*(deepseek(\s+harness)?|dsh)\s*$/i, '')
    .replace(/^(deepseek(\s+harness)?|dsh)\s*[-–—|·]\s*/i, '')
    .trim()
  if (!stripped || stripped.toLowerCase() === brandName.toLowerCase()) return brandName
  if (stripped.endsWith(`— ${brandName}`) || stripped.endsWith(`- ${brandName}`)) return stripped
  return `${stripped} — ${brandName}`
}

/**
 * Pure Host-side `index.html` transform for `webServer.tapIndex()`.
 * Rewrites `<title>`, PWA app title, manifest, apple-touch-icon, and SVG/PNG/ICO favicon links
 * to cache-busted Host-served Cool S assets.
 */
export function transformBrandHtml(html, brandName = BRAND_NAME) {
  if (typeof html !== 'string' || html.length === 0) return html
  let next = html

  next = next.replace(/<title>[^<]*<\/title>/i, `<title>${brandName}</title>`)
  next = next.replace(
    /(<meta\s+name=["']apple-mobile-web-app-title["']\s+content=)["'][^"']*["']/i,
    `$1"${brandName}"`,
  )
  next = next.replace(
    /(<link\s+rel=["']manifest["']\s+href=)["'][^"']*["']/i,
    `$1"${STET_MANIFEST_URI}"`,
  )
  next = next.replace(
    /(<link\s+rel=["']apple-touch-icon["'][^>]*href=)["'][^"']*["']/i,
    `$1"./stet-favicon.png?v=${FAVICON_VERSION}"`,
  )
  next = next.replace(
    /(<link\s+rel=["']icon["'][^>]*href=)["']\.\/favicon-dark\.svg["']/i,
    `$1"./stet-favicon-dark.svg?v=${FAVICON_VERSION}"`,
  )
  next = next.replace(
    /(<link\s+rel=["']icon["'][^>]*href=)["']\.\/favicon\.svg["']/i,
    `$1"./stet-favicon-light.svg?v=${FAVICON_VERSION}"`,
  )

  if (!next.includes(`stet-favicon.png?v=${FAVICON_VERSION}" sizes="64x64"`)) {
    const fallbackIcon = `<link rel="icon" type="image/png" href="./stet-favicon.png?v=${FAVICON_VERSION}" sizes="64x64" />`
    if (next.includes('</head>')) {
      next = next.replace('</head>', `    ${fallbackIcon}\n  </head>`)
    }
  }

  if (!next.includes(`id="${PREPAINT_STYLE_ID}"`)) {
    const tag = `<style id="${PREPAINT_STYLE_ID}">${PREPAINT_STYLE_CSS}</style>`
    if (next.includes('</head>')) {
      next = next.replace('</head>', `    ${tag}\n  </head>`)
    } else {
      next = `${tag}\n${next}`
    }
  }
  return next
}
