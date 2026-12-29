#!/usr/bin/env node
/**
 * DSH compatibility policy validator and lockstep range bumper for `@stet/dsh-plugin-stet`
 * and its sibling local DSH companion bundles.
 *
 * Policy (see `docs/DSH_COMPATIBILITY.md`):
 * - `engines.dsh` is the single compatibility source of truth (no `@deepseek-ai/dsh*` deps/peers).
 * - On pre-1.0 DSH (`0.x`), `engines.dsh` must be minor-locked (`^0.M.P[-pre]`, `~0.M.P[-pre]`,
 *   or `>=0.M.P[-pre] <0.(M+1).0[-0]`): allows same-minor RC/patch updates while blocking cross-minor
 *   breaking changes.
 * - On `>=1.0`, `engines.dsh` must be major-locked (`^M.m.p[-pre]` or `>=M.m.p[-pre] <(M+1).0.0[-0]`).
 * - Exact pins (`0.3.0-rc.4`), wildcards (`*`), unbounded ranges (`>=0.3.0`), cross-minor pre-1.0
 *   ranges (`>=0.3.0 <0.5.0`), and `workspace:` specifiers are rejected.
 */

import { execFileSync } from 'node:child_process'
import { existsSync, readdirSync, readFileSync, renameSync, writeFileSync } from 'node:fs'
import { homedir } from 'node:os'
import { dirname, join, resolve } from 'node:path'
import { fileURLToPath, pathToFileURL } from 'node:url'

const __dirname = dirname(fileURLToPath(import.meta.url))
export const DEFAULT_PLUGIN_MANIFEST = resolve(__dirname, '../package.json')
export const DEFAULT_COMPANION_BUNDLES_DIR = resolve(__dirname, '../../../../dsh')
export const DEFAULT_PROFILE_MANIFEST = join(homedir(), '.dsh/profiles/web/package.json')

const SEMVER_RE = /^(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)(?:-([0-9A-Za-z-]+(?:\.[0-9A-Za-z-]+)*))?(?:\+([0-9A-Za-z-]+(?:\.[0-9A-Za-z-]+)*))?$/
const NUMERIC_ID_RE = /^(0|[1-9]\d*)$/
const ZERO_PRERELEASE = Object.freeze(['0'])

/** Parse a strict SemVer 2.0 version string, or return null when invalid. */
export function parseSemver(raw) {
  if (typeof raw !== 'string') return null
  const trimmed = raw.trim()
  const match = SEMVER_RE.exec(trimmed)
  if (!match) return null
  const prerelease = match[4] ? match[4].split('.') : []
  for (const id of prerelease) {
    if (/^\d+$/.test(id) && !NUMERIC_ID_RE.test(id)) return null
  }
  return {
    raw: trimmed,
    major: Number(match[1]),
    minor: Number(match[2]),
    patch: Number(match[3]),
    prerelease,
    build: match[5] ? match[5].split('.') : [],
  }
}

/** Compare two parsed (or string) SemVer versions per SemVer 2.0 §11. */
export function compareSemver(leftRaw, rightRaw) {
  const left = typeof leftRaw === 'string' ? parseSemver(leftRaw) : leftRaw
  const right = typeof rightRaw === 'string' ? parseSemver(rightRaw) : rightRaw
  if (!left || !right) {
    throw new TypeError(`Invalid SemVer comparison: ${String(leftRaw)} vs ${String(rightRaw)}`)
  }
  if (left.major !== right.major) return left.major < right.major ? -1 : 1
  if (left.minor !== right.minor) return left.minor < right.minor ? -1 : 1
  if (left.patch !== right.patch) return left.patch < right.patch ? -1 : 1

  const lp = left.prerelease
  const rp = right.prerelease
  if (lp.length === 0 && rp.length === 0) return 0
  if (lp.length === 0) return 1
  if (rp.length === 0) return -1

  const len = Math.max(lp.length, rp.length)
  for (let i = 0; i < len; i += 1) {
    if (i >= lp.length) return -1
    if (i >= rp.length) return 1
    const a = lp[i]
    const b = rp[i]
    if (a === b) continue
    const aNum = NUMERIC_ID_RE.test(a)
    const bNum = NUMERIC_ID_RE.test(b)
    if (aNum && bNum) return Number(a) < Number(b) ? -1 : 1
    if (aNum !== bNum) return aNum ? -1 : 1
    return a < b ? -1 : 1
  }
  return 0
}

function makeVersion(major, minor, patch, prerelease = []) {
  return { major, minor, patch, prerelease, build: [] }
}

/**
 * Validate and parse a policy-compliant `engines.dsh` range.
 *
 * Returns `{ ok: true, range, lower, upperExclusive, line }` or `{ ok: false, reason }`.
 */
export function parseMinorLockedDshRange(rawRange) {
  if (typeof rawRange !== 'string' || rawRange.trim() === '') {
    return { ok: false, reason: 'engines.dsh must be a non-empty SemVer range string' }
  }
  const range = rawRange.trim()
  if (range.startsWith('workspace:')) {
    return { ok: false, reason: `workspace: range "${range}" is rejected by DSH engines.dsh compatibility checks` }
  }
  if (range === '*' || range.includes('||') || /[xX*]/.test(range)) {
    return { ok: false, reason: `range "${range}" is too wide; pin to one minor line (e.g. "^0.3.0-rc.4" or "^0.3.0")` }
  }

  // Case 1: Caret or tilde range (`^0.3.0-rc.4`, `^0.3.0`, `~0.3.0`, `^1.0.0`).
  if (range.startsWith('^') || range.startsWith('~')) {
    const op = range[0]
    const base = parseSemver(range.slice(1))
    if (!base) {
      return { ok: false, reason: `invalid SemVer base in "${range}"` }
    }
    if (base.major === 0) {
      if (base.minor === 0) {
        return { ok: false, reason: `range "${range}" locks inside 0.0.x; target a 0.minor line (>=0.1.0)` }
      }
      return {
        ok: true,
        range,
        lower: base,
        upperExclusive: makeVersion(0, base.minor + 1, 0, ZERO_PRERELEASE),
        line: `0.${base.minor}.x`,
      }
    }
    if (op === '^') {
      return {
        ok: true,
        range,
        lower: base,
        upperExclusive: makeVersion(base.major + 1, 0, 0, ZERO_PRERELEASE),
        line: `${base.major}.x`,
      }
    }
    return {
      ok: true,
      range,
      lower: base,
      upperExclusive: makeVersion(base.major, base.minor + 1, 0, ZERO_PRERELEASE),
      line: `${base.major}.${base.minor}.x`,
    }
  }

  // Case 2: Explicit bounded comparator pair (`>=0.3.0-rc.4 <0.4.0` or `>=0.3.0 <0.4.0-0`).
  const pairMatch = /^>=\s*(\S+)\s+<\s*(\S+)$/.exec(range)
  if (pairMatch) {
    const lower = parseSemver(pairMatch[1])
    const upper = parseSemver(pairMatch[2])
    if (!lower || !upper) {
      return { ok: false, reason: `invalid SemVer comparator in "${range}"` }
    }
    if (compareSemver(lower, upper) >= 0) {
      return { ok: false, reason: `empty range "${range}" (lower bound >= upper bound)` }
    }
    if (lower.major === 0) {
      const expectedUpper = makeVersion(0, lower.minor + 1, 0, ZERO_PRERELEASE)
      const sameMinorCeiling = upper.major === 0
        && upper.minor === lower.minor + 1
        && upper.patch === 0
        && (upper.prerelease.length === 0 || (upper.prerelease.length === 1 && upper.prerelease[0] === '0'))
      if (!sameMinorCeiling) {
        return {
          ok: false,
          reason: `pre-1.0 range "${range}" must bound strictly within 0.${lower.minor}.x (upper bound <0.${lower.minor + 1}.0)`,
        }
      }
      return {
        ok: true,
        range,
        lower,
        upperExclusive: expectedUpper,
        line: `0.${lower.minor}.x`,
      }
    }
    const sameMajorCeiling = upper.major === lower.major + 1
      && upper.minor === 0
      && upper.patch === 0
      && (upper.prerelease.length === 0 || (upper.prerelease.length === 1 && upper.prerelease[0] === '0'))
    if (!sameMajorCeiling) {
      return {
        ok: false,
        reason: `range "${range}" must bound strictly within ${lower.major}.x (upper bound <${lower.major + 1}.0.0)`,
      }
    }
    return {
      ok: true,
      range,
      lower,
      upperExclusive: makeVersion(lower.major + 1, 0, 0, ZERO_PRERELEASE),
      line: `${lower.major}.x`,
    }
  }

  // Reject bare exact versions and unbounded comparators explicitly with clear guidance.
  if (parseSemver(range)) {
    return {
      ok: false,
      reason: `exact pin "${range}" blocks same-minor RC/patch fixes; use "^${range}" instead`,
    }
  }
  return {
    ok: false,
    reason: `unbounded or unsupported engines.dsh range "${range}"; use a minor-locked range like "^0.3.0-rc.4"`,
  }
}

/**
 * Evaluate whether `runtimeVersion` satisfies a policy-compliant `engines.dsh` range
 * using DSH's `includePrerelease: true` semantics (`dsh-app-boot` line 1425).
 */
export function satisfiesDshRange(runtimeVersion, range) {
  const version = parseSemver(runtimeVersion)
  const parsed = parseMinorLockedDshRange(range)
  if (!version || !parsed.ok) return false
  return compareSemver(version, parsed.lower) >= 0 && compareSemver(version, parsed.upperExclusive) < 0
}

function findDshPackagesInMap(record) {
  if (!record || typeof record !== 'object' || Array.isArray(record)) return []
  return Object.keys(record).filter((key) => key === '@deepseek-ai/dsh' || key.startsWith('@deepseek-ai/dsh-'))
}

/** Validate one bundle `package.json` against the DSH compatibility policy. */
export function inspectBundleManifest(manifestPath, { forbidDshDeps = false } = {}) {
  const rawText = readFileSync(manifestPath, 'utf8')
  const manifest = JSON.parse(rawText)
  const name = typeof manifest.name === 'string' ? manifest.name : manifestPath
  const dshRange = manifest?.engines && typeof manifest.engines === 'object' ? manifest.engines.dsh : undefined
  const parsed = parseMinorLockedDshRange(dshRange)
  const errors = []
  if (!parsed.ok) {
    errors.push(parsed.reason)
  }
  if (forbidDshDeps) {
    const conflictingDeps = findDshPackagesInMap(manifest.dependencies)
    const conflictingPeers = findDshPackagesInMap(manifest.peerDependencies)
    if (conflictingDeps.length > 0) {
      errors.push(`unexpected @deepseek-ai/dsh* runtime dependencies: ${conflictingDeps.join(', ')}`)
    }
    if (conflictingPeers.length > 0) {
      errors.push(`unexpected @deepseek-ai/dsh* peerDependencies (keep engines.dsh as sole contract): ${conflictingPeers.join(', ')}`)
    }
  }
  return {
    ok: errors.length === 0,
    path: manifestPath,
    name,
    dshRange: typeof dshRange === 'string' ? dshRange : null,
    parsed: parsed.ok ? parsed : null,
    errors,
  }
}

/** Discover sibling local companion bundle `package.json` paths (excluding primary). */
export function discoverCompanionManifests({
  primaryManifestPath = DEFAULT_PLUGIN_MANIFEST,
  bundlesDir = DEFAULT_COMPANION_BUNDLES_DIR,
  profileManifestPath = DEFAULT_PROFILE_MANIFEST,
} = {}) {
  const primaryResolved = resolve(primaryManifestPath)
  const seen = new Set([primaryResolved])
  const results = []

  const addIfBundle = (pkgPath) => {
    const abs = resolve(pkgPath)
    if (seen.has(abs) || !existsSync(abs)) return
    try {
      const pkg = JSON.parse(readFileSync(abs, 'utf8'))
      if (pkg?.dsh?.bundle) {
        seen.add(abs)
        results.push(abs)
      }
    } catch {
      // Ignore unreadable or non-JSON files during discovery.
    }
  }

  if (bundlesDir && existsSync(bundlesDir)) {
    for (const entry of readdirSync(bundlesDir, { withFileTypes: true })) {
      if (!entry.isDirectory()) continue
      addIfBundle(join(bundlesDir, entry.name, 'package.json'))
    }
  }

  if (profileManifestPath && existsSync(profileManifestPath)) {
    try {
      const profilePkg = JSON.parse(readFileSync(profileManifestPath, 'utf8'))
      const deps = profilePkg?.dependencies && typeof profilePkg.dependencies === 'object'
        ? profilePkg.dependencies
        : {}
      for (const spec of Object.values(deps)) {
        if (typeof spec !== 'string') continue
        if (spec.startsWith('link:') || spec.startsWith('file:')) {
          const targetDir = spec.slice(spec.indexOf(':') + 1)
          const resolvedDir = resolve(dirname(profileManifestPath), targetDir)
          addIfBundle(join(resolvedDir, 'package.json'))
        }
      }
    } catch {
      // Ignore malformed profile manifests.
    }
  }

  return results.sort()
}

/** Detect locally installed `dsh` CLI version via `dsh --version`, or null if unavailable. */
export function detectLocalDshVersion() {
  try {
    const out = execFileSync('dsh', ['--version'], {
      encoding: 'utf8',
      stdio: ['ignore', 'pipe', 'ignore'],
      timeout: 5000,
    }).trim()
    const firstLine = out.split(/\r?\n/)[0]?.trim() || ''
    return parseSemver(firstLine) ? firstLine : null
  } catch {
    return null
  }
}

/** Check primary bundle policy, companion bundle lockstep, and optional local runtime compatibility. */
export function checkCompatibilitySync({
  primaryManifestPath = DEFAULT_PLUGIN_MANIFEST,
  companionManifestPaths = null,
  bundlesDir = DEFAULT_COMPANION_BUNDLES_DIR,
  profileManifestPath = DEFAULT_PROFILE_MANIFEST,
  runtimeVersion = undefined,
} = {}) {
  const primary = inspectBundleManifest(primaryManifestPath, { forbidDshDeps: true })
  const companionsToCheck = Array.isArray(companionManifestPaths)
    ? companionManifestPaths
    : discoverCompanionManifests({ primaryManifestPath, bundlesDir, profileManifestPath })

  const companions = companionsToCheck.map((pkgPath) => {
    const info = inspectBundleManifest(pkgPath, { forbidDshDeps: false })
    const inSync = primary.dshRange !== null && info.dshRange === primary.dshRange
    if (!inSync) {
      info.errors.push(
        `engines.dsh drift: expected "${primary.dshRange ?? '<unset>'}" (from ${primary.name}), got "${info.dshRange ?? '<unset>'}"`,
      )
      info.ok = false
    }
    return { ...info, inSync }
  })

  const runtimeCheck = runtimeVersion === undefined || runtimeVersion === null
    ? null
    : {
        version: runtimeVersion,
        compatible: primary.dshRange ? satisfiesDshRange(runtimeVersion, primary.dshRange) : false,
      }

  const ok = primary.ok
    && companions.every((c) => c.ok)
    && (runtimeCheck === null || runtimeCheck.compatible)

  return { ok, primary, companions, runtimeCheck }
}

/** Atomically update `engines.dsh` across the primary manifest and all companion manifests. */
export function bumpDshEngine({
  nextRange,
  primaryManifestPath = DEFAULT_PLUGIN_MANIFEST,
  companionManifestPaths = null,
  bundlesDir = DEFAULT_COMPANION_BUNDLES_DIR,
  profileManifestPath = DEFAULT_PROFILE_MANIFEST,
  dryRun = false,
} = {}) {
  const validated = parseMinorLockedDshRange(nextRange)
  if (!validated.ok) {
    throw new Error(`Refusing invalid target engines.dsh: ${validated.reason}`)
  }
  const targets = [
    resolve(primaryManifestPath),
    ...(Array.isArray(companionManifestPaths)
      ? companionManifestPaths.map((p) => resolve(p))
      : discoverCompanionManifests({ primaryManifestPath, bundlesDir, profileManifestPath })),
  ]

  const changes = []
  for (const pkgPath of targets) {
    const raw = readFileSync(pkgPath, 'utf8')
    const pkg = JSON.parse(raw)
    const prevRange = pkg?.engines?.dsh ?? null
    const changed = prevRange !== validated.range
    changes.push({ path: pkgPath, name: pkg.name ?? pkgPath, prevRange, nextRange: validated.range, changed })
    if (changed && !dryRun) {
      if (!pkg.engines || typeof pkg.engines !== 'object' || Array.isArray(pkg.engines)) {
        pkg.engines = {}
      }
      pkg.engines.dsh = validated.range
      const trailingNewline = raw.endsWith('\n') ? '\n' : ''
      const nextText = JSON.stringify(pkg, null, 2) + trailingNewline
      const tmpPath = `${pkgPath}.tmp.${process.pid}`
      writeFileSync(tmpPath, nextText, 'utf8')
      renameSync(tmpPath, pkgPath)
    }
  }
  return { range: validated.range, line: validated.line, dryRun, changes }
}

function parseCliArgs(argv) {
  const opts = {
    bump: null,
    dryRun: false,
    skipRuntime: false,
    bundlesDir: DEFAULT_COMPANION_BUNDLES_DIR,
    profileManifestPath: DEFAULT_PROFILE_MANIFEST,
    primaryManifestPath: DEFAULT_PLUGIN_MANIFEST,
  }
  for (let i = 0; i < argv.length; i += 1) {
    const arg = argv[i]
    if (arg === '--bump' && i + 1 < argv.length) {
      opts.bump = argv[++i]
    } else if (arg === '--dry-run') {
      opts.dryRun = true
    } else if (arg === '--skip-runtime') {
      opts.skipRuntime = true
    } else if (arg === '--bundles-dir' && i + 1 < argv.length) {
      opts.bundlesDir = resolve(argv[++i])
    } else if (arg === '--no-companions') {
      opts.bundlesDir = null
      opts.profileManifestPath = null
    } else if (arg === '--help' || arg === '-h') {
      console.log([
        'Usage: check-dsh-compat.mjs [options]',
        '',
        'Options:',
        '  --bump <range>        Update engines.dsh across @stet/dsh-plugin-stet and all companion bundles',
        '  --dry-run             Preview --bump changes without modifying files',
        '  --bundles-dir <dir>   Override sibling companion bundles directory (default: ../../dsh)',
        '  --no-companions       Check only @stet/dsh-plugin-stet',
        '  --skip-runtime        Skip checking locally installed `dsh --version`',
      ].join('\n'))
      process.exit(0)
    } else {
      throw new Error(`Unknown argument: ${arg}`)
    }
  }
  return opts
}

function runCli() {
  const opts = parseCliArgs(process.argv.slice(2))
  if (opts.bump !== null) {
    const result = bumpDshEngine({
      nextRange: opts.bump,
      primaryManifestPath: opts.primaryManifestPath,
      bundlesDir: opts.bundlesDir,
      profileManifestPath: opts.profileManifestPath,
      dryRun: opts.dryRun,
    })
    const prefix = result.dryRun ? '[dry-run] ' : ''
    console.log(`${prefix}Target engines.dsh: ${result.range} (line ${result.line})`)
    for (const c of result.changes) {
      const marker = c.changed ? `${c.prevRange ?? '<unset>'} -> ${c.nextRange}` : `unchanged (${c.nextRange})`
      console.log(`  - ${c.name}: ${marker} (${c.path})`)
    }
    return
  }

  const runtimeVersion = opts.skipRuntime ? null : detectLocalDshVersion()
  const report = checkCompatibilitySync({
    primaryManifestPath: opts.primaryManifestPath,
    bundlesDir: opts.bundlesDir,
    profileManifestPath: opts.profileManifestPath,
    runtimeVersion,
  })

  console.log(`Primary: ${report.primary.name} engines.dsh="${report.primary.dshRange}" (${report.primary.ok ? 'OK' : 'FAIL'})`)
  for (const err of report.primary.errors) {
    console.error(`  ! ${err}`)
  }
  if (report.companions.length > 0) {
    console.log(`Companions (${report.companions.length}):`)
    for (const c of report.companions) {
      console.log(`  - ${c.name}: engines.dsh="${c.dshRange}" (${c.ok ? 'in sync' : 'DRIFT'})`)
      for (const err of c.errors) {
        console.error(`    ! ${err}`)
      }
    }
  } else {
    console.log('Companions: none discovered')
  }
  if (report.runtimeCheck) {
    const status = report.runtimeCheck.compatible ? 'COMPATIBLE' : 'INCOMPATIBLE'
    console.log(`Local dsh runtime: ${report.runtimeCheck.version} (${status})`)
  } else if (!opts.skipRuntime) {
    console.log('Local dsh runtime: not found on PATH (skipped)')
  }

  if (!report.ok) {
    process.exitCode = 1
  }
}

if (process.argv[1] && import.meta.url === pathToFileURL(resolve(process.argv[1])).href) {
  runCli()
}
