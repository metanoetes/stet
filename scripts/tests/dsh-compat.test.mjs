import test from 'node:test'
import assert from 'node:assert/strict'
import { mkdtempSync, mkdirSync, readFileSync, rmSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'

import {
  DEFAULT_PLUGIN_MANIFEST,
  bumpDshEngine,
  checkCompatibilitySync,
  compareSemver,
  inspectBundleManifest,
  parseMinorLockedDshRange,
  satisfiesDshRange,
} from '../check-dsh-compat.mjs'

test('all 6 modular @stet/dsh-* plugins declare lockstep minor-locked engines.dsh as their sole DSH contract', () => {
  const report = inspectBundleManifest(DEFAULT_PLUGIN_MANIFEST, { forbidDshDeps: true })
  assert.equal(report.ok, true, `unexpected manifest policy errors: ${report.errors.join('; ')}`)
  assert.ok(report.dshRange, 'engines.dsh must be present')
  assert.ok(report.parsed, 'engines.dsh must parse under the minor-lock policy')

  const sync = checkCompatibilitySync({ runtimeVersion: '0.3.0-rc.4' })
  assert.equal(sync.ok, true, `plugin lockstep check failed: ${JSON.stringify(sync, null, 2)}`)
  assert.equal(sync.primary.name, '@stet/dsh-core')
  assert.deepEqual(
    sync.companions.map((c) => c.name).sort(),
    [
      '@stet/dsh-brand',
      '@stet/dsh-cjk',
      '@stet/dsh-console',
      '@stet/dsh-draft',
      '@stet/dsh-focus-monitor',
    ],
  )

  // Current 0.3.x range accepts same-minor RC/final/patch fixes and blocks 0.4.0 breaking upgrades.
  if (report.parsed.line === '0.3.x') {
    assert.equal(satisfiesDshRange('0.3.0-rc.3', report.dshRange), false)
    assert.equal(satisfiesDshRange('0.3.0-rc.4', report.dshRange), true)
    assert.equal(satisfiesDshRange('0.3.0-rc.5', report.dshRange), true)
    assert.equal(satisfiesDshRange('0.3.0', report.dshRange), true)
    assert.equal(satisfiesDshRange('0.3.1', report.dshRange), true)
    assert.equal(satisfiesDshRange('0.4.0-alpha.1', report.dshRange), false)
    assert.equal(satisfiesDshRange('0.4.0-rc.1', report.dshRange), false)
    assert.equal(satisfiesDshRange('0.4.0', report.dshRange), false)
  }
})

test('SemVer precedence and pre-1.0 minor-lock boundaries match DSH includePrerelease semantics', () => {
  assert.equal(compareSemver('0.3.0-rc.4', '0.3.0-rc.5'), -1)
  assert.equal(compareSemver('0.3.0-rc.5', '0.3.0'), -1)
  assert.equal(compareSemver('0.4.0-0', '0.4.0-alpha.1'), -1)
  assert.equal(compareSemver('0.4.0-alpha.1', '0.4.0-rc.1'), -1)
  assert.equal(compareSemver('0.4.0-rc.1', '0.4.0'), -1)

  for (const valid of ['^0.3.0-rc.4', '^0.3.0', '~0.3.0', '>=0.3.0-rc.4 <0.4.0', '>=0.3.0 <0.4.0-0', '^1.0.0']) {
    const parsed = parseMinorLockedDshRange(valid)
    assert.equal(parsed.ok, true, `expected "${valid}" to be accepted, got: ${parsed.reason}`)
  }

  for (const invalid of [
    '',
    '*',
    '0.3.x',
    '>=0.3.0',
    '>=0.3.0 <0.5.0',
    '^0.3.0 || ^0.4.0',
    'workspace:^',
    '0.3.0-rc.4',
    '^0.0.4',
    'not-a-range',
  ]) {
    const parsed = parseMinorLockedDshRange(invalid)
    assert.equal(parsed.ok, false, `expected "${invalid}" to be rejected`)
  }

  assert.equal(satisfiesDshRange('0.3.1-rc.1', '^0.3.0-rc.4'), true)
  assert.equal(satisfiesDshRange('0.4.0-rc.1', '>=0.3.0-rc.4 <0.4.0'), false)
  assert.equal(satisfiesDshRange('1.2.0-rc.1', '^1.0.0'), true)
  assert.equal(satisfiesDshRange('2.0.0-rc.1', '^1.0.0'), false)
})

test('checkCompatibilitySync detects companion bundle drift and bumpDshEngine updates in lockstep', () => {
  const root = mkdtempSync(join(tmpdir(), 'stet-dsh-compat-'))
  try {
    const primaryPath = join(root, 'stet-plugin', 'package.json')
    const compAPath = join(root, 'bundles', 'a', 'package.json')
    const compBPath = join(root, 'bundles', 'b', 'package.json')
    mkdirSync(join(root, 'stet-plugin'), { recursive: true })
    mkdirSync(join(root, 'bundles', 'a'), { recursive: true })
    mkdirSync(join(root, 'bundles', 'b'), { recursive: true })

    writeFileSync(primaryPath, JSON.stringify({
      name: '@stet/dsh-plugin-stet',
      engines: { node: '>=20', dsh: '^0.3.0-rc.4' },
      dsh: { bundle: { patch: './cordis.patch.yml' } },
    }, null, 2) + '\n')
    writeFileSync(compAPath, JSON.stringify({
      name: '@local/bundle-a',
      engines: { dsh: '^0.3.0-rc.4' },
      dsh: { bundle: { patch: './cordis.patch.yml' } },
    }, null, 2) + '\n')
    writeFileSync(compBPath, JSON.stringify({
      name: '@local/bundle-b',
      engines: { dsh: '^0.3.0-rc.2' },
      dsh: { bundle: { patch: './cordis.patch.yml' } },
    }, null, 2) + '\n')

    const drifted = checkCompatibilitySync({
      primaryManifestPath: primaryPath,
      bundlesDir: join(root, 'bundles'),
      profileManifestPath: null,
      runtimeVersion: '0.3.0-rc.5',
    })
    assert.equal(drifted.ok, false)
    assert.equal(drifted.primary.ok, true)
    assert.equal(drifted.runtimeCheck.compatible, true)
    assert.equal(drifted.companions.find((c) => c.name === '@local/bundle-a').ok, true)
    assert.equal(drifted.companions.find((c) => c.name === '@local/bundle-b').ok, false)

    // Invalid bump target refuses without modifying any manifest.
    assert.throws(() => bumpDshEngine({
      nextRange: '>=0.3.0',
      primaryManifestPath: primaryPath,
      bundlesDir: join(root, 'bundles'),
      profileManifestPath: null,
    }), /Refusing invalid target engines\.dsh/)

    // Dry-run reports all planned changes without writing to disk.
    const preview = bumpDshEngine({
      nextRange: '^0.4.0',
      primaryManifestPath: primaryPath,
      bundlesDir: join(root, 'bundles'),
      profileManifestPath: null,
      dryRun: true,
    })
    assert.equal(preview.changes.length, 3)
    assert.equal(JSON.parse(readFileSync(primaryPath, 'utf8')).engines.dsh, '^0.3.0-rc.4')

    // Real bump updates all three manifests in lockstep.
    bumpDshEngine({
      nextRange: '^0.4.0',
      primaryManifestPath: primaryPath,
      bundlesDir: join(root, 'bundles'),
      profileManifestPath: null,
      dryRun: false,
    })

    const syncedRc = checkCompatibilitySync({
      primaryManifestPath: primaryPath,
      bundlesDir: join(root, 'bundles'),
      profileManifestPath: null,
      runtimeVersion: '0.4.0-rc.1',
    })
    assert.equal(syncedRc.ok, false, 'incompatible runtimeVersion must fail checkCompatibilitySync')
    assert.equal(syncedRc.primary.dshRange, '^0.4.0')
    assert.equal(syncedRc.companions.every((c) => c.inSync), true)
    assert.equal(syncedRc.runtimeCheck.compatible, false, '0.4.0-rc.1 < 0.4.0 must fail ^0.4.0')

    const syncedFinal = checkCompatibilitySync({
      primaryManifestPath: primaryPath,
      bundlesDir: join(root, 'bundles'),
      profileManifestPath: null,
      runtimeVersion: '0.4.0',
    })
    assert.equal(syncedFinal.ok, true)
    assert.equal(syncedFinal.runtimeCheck.compatible, true)

    // Conflicting @deepseek-ai/dsh* peerDependencies are rejected when forbidDshDeps is enabled.
    const badPeerPath = join(root, 'bad-peer-package.json')
    writeFileSync(badPeerPath, JSON.stringify({
      name: '@stet/dsh-plugin-stet',
      engines: { dsh: '^0.3.0-rc.4' },
      peerDependencies: { '@deepseek-ai/dsh-tools': '^0.3.0-rc.4' },
    }, null, 2) + '\n')
    const badPeer = inspectBundleManifest(badPeerPath, { forbidDshDeps: true })
    assert.equal(badPeer.ok, false)
    assert.match(badPeer.errors.join(' '), /peerDependencies/)
  } finally {
    rmSync(root, { recursive: true, force: true })
  }
})
