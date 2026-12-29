import { StateEffect } from '@codemirror/state'
import { Decoration, ViewPlugin } from '@codemirror/view'

import { buildRuneToUtf16Offsets, createCjkCm6ExtensionWith } from './cjk-cm6-factory.js'

export { buildRuneToUtf16Offsets, createCjkCm6ExtensionWith }

export function createCjkCm6Extension(options = {}) {
  return createCjkCm6ExtensionWith({
    StateEffect,
    Decoration,
    ViewPlugin,
    ...options,
  })
}
