// Vault location and key-file management for the DSH Host plugin.
//
// This module runs only in the Host process. The key hex is passed to the sidecar through its
// process environment; it is never put in argv, a route response, or an error message.

import { randomBytes } from 'node:crypto'
import { chmodSync, mkdirSync, readFileSync, writeFileSync } from 'node:fs'
import { homedir } from 'node:os'
import { dirname, join, resolve } from 'node:path'

const KEY_PATTERN = /^[0-9a-fA-F]{64}$/
const KEYCHAIN_SENTINEL_PATTERN = /^keychain:[^:\r\n]+:[^\r\n]+$/

export function isKeychainSentinel(value) {
  return typeof value === 'string' && KEYCHAIN_SENTINEL_PATTERN.test(value.trim())
}

function normalizeKeyHex(value, source) {
  if (typeof value !== 'string') {
    throw new Error(`${source} must be a 64-character hex string`)
  }
  const key = value.trim()
  if (!KEY_PATTERN.test(key)) {
    throw new Error(`${source} must be a 64-character hex string`)
  }
  return key.toLowerCase()
}

function readOrCreateKeyEntry(keyPath) {
  mkdirSync(dirname(keyPath), { recursive: true, mode: 0o700 })

  let raw
  try {
    raw = readFileSync(keyPath, 'utf8')
  } catch (error) {
    if (error.code !== 'ENOENT') throw error
  }
  if (raw !== undefined) {
    try {
      chmodSync(keyPath, 0o600)
    } catch {
      // Best effort on filesystems without POSIX modes.
    }
    if (isKeychainSentinel(raw)) {
      return { keyHex: null, keychainWrapped: true }
    }
    return {
      keyHex: normalizeKeyHex(raw, `vault key file ${keyPath}`),
      keychainWrapped: false,
    }
  }

  const key = randomBytes(32).toString('hex')
  try {
    writeFileSync(keyPath, `${key}\n`, { encoding: 'utf8', flag: 'wx', mode: 0o600 })
  } catch (error) {
    if (error.code === 'EEXIST') {
      const existing = readFileSync(keyPath, 'utf8')
      try {
        chmodSync(keyPath, 0o600)
      } catch {
        // Best effort on filesystems without POSIX modes.
      }
      if (isKeychainSentinel(existing)) {
        return { keyHex: null, keychainWrapped: true }
      }
      return {
        keyHex: normalizeKeyHex(existing, `vault key file ${keyPath}`),
        keychainWrapped: false,
      }
    }
    throw error
  }
  try {
    chmodSync(keyPath, 0o600)
  } catch {
    // Best effort on filesystems without POSIX modes.
  }
  return { keyHex: key, keychainWrapped: false }
}

/**
 * Read a 32-byte hex key from `keyPath`, or create one with mode 0600 when the file is absent.
 * Existing files are tightened back to 0600. Keychain sentinel files return `null` so callers
 * can pass `STET_VAULT_KEY_FILE` directly to `stet-vaultd`. The returned value is for the Host
 * process only.
 */
export function readOrCreateKey(keyPath) {
  return readOrCreateKeyEntry(keyPath).keyHex
}

/**
 * Resolve where this Host keeps its one encrypted vault.
 *
 * Precedence: explicit config, then STET_* environment overrides, then local app data under the
 * DSH profile (`<profile>/stet/vault.db` and `vault.key`). With no discoverable profile the
 * fallback is `$DSH_HOME/stet` or `~/.dsh/stet`.
 *
 * Canonical config fields: `vaultPath`, `keyPath`, `vaultKeyHex`, `sidecarPath`, `profileDir`.
 */
export function resolveVaultSettings({ config = {}, env = process.env, profileDir } = {}) {
  const cfg = config ?? {}
  const variables = env ?? {}

  let profileBase
  if (typeof profileDir === 'string' && profileDir.length > 0) profileBase = profileDir
  else if (typeof cfg.profileDir === 'string' && cfg.profileDir.length > 0) profileBase = cfg.profileDir
  else if (typeof variables.DSH_PROFILE_DIR === 'string' && variables.DSH_PROFILE_DIR.length > 0) {
    profileBase = variables.DSH_PROFILE_DIR
  } else if (typeof variables.DSH_HOME === 'string' && variables.DSH_HOME.length > 0) {
    profileBase = variables.DSH_HOME
  } else {
    profileBase = join(homedir(), '.dsh')
  }
  const dataDir = join(profileBase, 'stet')

  const vaultPath = resolve(String(cfg.vaultPath ?? variables.STET_VAULT_DB ?? join(dataDir, 'vault.db')))

  let keyHex = null
  let keyPath
  let keychainWrapped = false
  if (cfg.vaultKeyHex !== undefined) {
    keyHex = normalizeKeyHex(String(cfg.vaultKeyHex), 'config.vaultKeyHex')
  } else if (cfg.keyPath !== undefined || cfg.keyFile !== undefined) {
    keyPath = resolve(String(cfg.keyPath ?? cfg.keyFile))
    const entry = readOrCreateKeyEntry(keyPath)
    keyHex = entry.keyHex
    keychainWrapped = entry.keychainWrapped
  } else if (variables.STET_VAULT_KEY_HEX !== undefined) {
    keyHex = normalizeKeyHex(variables.STET_VAULT_KEY_HEX, 'STET_VAULT_KEY_HEX')
  } else {
    keyPath = resolve(String(variables.STET_VAULT_KEY_FILE ?? join(dirname(vaultPath), 'vault.key')))
    const entry = readOrCreateKeyEntry(keyPath)
    keyHex = entry.keyHex
    keychainWrapped = entry.keychainWrapped
  }

  const sidecar = cfg.sidecarPath ?? cfg.hostBin ?? cfg.vaultHostBin ?? variables.STET_VAULT_HOST_BIN
  return {
    vaultPath,
    keyHex,
    keyPath,
    keychainWrapped,
    sidecarPath: typeof sidecar === 'string' && sidecar.length > 0 ? resolve(sidecar) : undefined,
  }
}
