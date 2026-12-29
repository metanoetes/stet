import assert from 'node:assert/strict'
import { existsSync, lstatSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import test from 'node:test'

import {
  REPO_ROOT,
  buildProfilePackageJson,
  resolveDefaultVaultPaths,
  setupStetProfile,
} from '../setup.mjs'

test('setupStetProfile provisions full modular `stet` daily-driver profile offline and preserves user cordis.patch.yml', () => {
  const root = mkdtempSync(join(tmpdir(), 'stet-setup-test-'))
  try {
    const fakeHome = join(root, 'home')
    const fakeDshHome = join(fakeHome, '.dsh')
    const plan = setupStetProfile({
      profile: 'stet',
      dshHome: fakeDshHome,
      home: fakeHome,
      env: {},
      skipRust: true,
      skipClient: true,
    })

    assert.equal(plan.targetName, 'stet')
    assert.equal(plan.vaultPaths.dbPath, join(fakeHome, '.stet', 'vault.db'))
    assert.deepEqual(
      plan.pluginLinks.map((p) => p.name),
      [
        '@stet/dsh-core',
        '@stet/dsh-draft',
        '@stet/dsh-console',
        '@stet/dsh-focus-monitor',
        '@stet/dsh-brand',
        '@stet/dsh-cjk',
      ],
    )

    const pkg = JSON.parse(readFileSync(join(plan.profileDir, 'package.json'), 'utf8'))
    assert.ok(pkg.dsh.profile.bundles.includes('@deepseek-ai/dsh-base'))
    assert.ok(pkg.dsh.profile.bundles.includes('@deepseek-ai/dsh-web-app'))
    assert.ok(pkg.dsh.profile.bundles.includes('@stet/dsh-core'))
    assert.ok(pkg.dsh.profile.bundles.includes('@stet/dsh-draft'))
    assert.ok(pkg.dsh.profile.bundles.includes('@stet/dsh-console'))
    assert.ok(pkg.dsh.profile.bundles.includes('@stet/dsh-cjk'))
    assert.ok(pkg.dsh.profile.bundles.includes('@stet/dsh-brand'))
    assert.ok(pkg.dsh.profile.bundles.includes('@stet/dsh-focus-monitor'))

    for (const { name } of plan.pluginLinks) {
      const linkPath = join(plan.profileDir, 'node_modules', ...name.split('/'))
      assert.equal(lstatSync(linkPath).isSymbolicLink(), true, `${name} symlink exists`)
      assert.equal(existsSync(join(linkPath, 'package.json')), true, `${name} target package.json resolves`)
    }

    const patchPath = join(plan.profileDir, 'cordis.patch.yml')
    const initialPatch = readFileSync(patchPath, 'utf8')
    assert.match(initialPatch, /id: stet-core/)
    assert.ok(initialPatch.includes(plan.vaultPaths.dbPath))

    // Customize cordis.patch.yml and re-run setup: user overrides must never be overwritten.
    writeFileSync(patchPath, `${initialPatch}# user-custom-sentinel\n`, 'utf8')
    setupStetProfile({
      profile: 'stet',
      dshHome: fakeDshHome,
      home: fakeHome,
      env: {},
      withCjk: false,
      withBrand: false,
      skipRust: true,
      skipClient: true,
    })
    assert.match(readFileSync(patchPath, 'utf8'), /# user-custom-sentinel/)
    const updatedPkg = JSON.parse(readFileSync(join(plan.profileDir, 'package.json'), 'utf8'))
    assert.equal(updatedPkg.dsh.profile.bundles.includes('@stet/dsh-cjk'), false)
    assert.equal(updatedPkg.dsh.profile.bundles.includes('@stet/dsh-brand'), false)
    assert.equal(updatedPkg.dsh.profile.bundles.includes('@stet/dsh-core'), true)
  } finally {
    rmSync(root, { recursive: true, force: true })
  }
})

test('setupStetProfile supports `stet-minimal` preset (Host-only @stet/dsh-core, zero browser bundles)', () => {
  const preset = JSON.parse(readFileSync(join(REPO_ROOT, 'profiles', 'stet-minimal', 'profile.json'), 'utf8'))
  const { manifest, pluginLinks } = buildProfilePackageJson({
    repoRoot: REPO_ROOT,
    profilePreset: preset,
    targetName: 'stet-minimal',
  })
  assert.deepEqual(pluginLinks.map((p) => p.name), ['@stet/dsh-core'])
  assert.deepEqual(manifest.dsh.profile.bundles, [
    '@deepseek-ai/dsh-base',
    '@deepseek-ai/dsh-web-app',
    '@stet/dsh-core',
  ])
})

test('resolveDefaultVaultPaths defaults to ~/.stet/vault.db on fresh homes and honors explicit overrides', () => {
  const root = mkdtempSync(join(tmpdir(), 'stet-vault-paths-'))
  try {
    const fresh = resolveDefaultVaultPaths({ home: root, env: {} })
    assert.equal(fresh.dbPath, join(root, '.stet', 'vault.db'))
    assert.equal(fresh.keyPath, join(root, '.stet', 'vault.key'))
    assert.equal(fresh.socketPath, join(root, '.stet', 'vault.sock'))

    const explicit = resolveDefaultVaultPaths({ vaultOverride: join(root, 'custom'), home: root, env: {} })
    assert.equal(explicit.dbPath, join(root, 'custom', 'vault.db'))
  } finally {
    rmSync(root, { recursive: true, force: true })
  }
})
