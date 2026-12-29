import assert from 'node:assert/strict'
import { chmodSync, mkdirSync, mkdtempSync, realpathSync, rmSync, statSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { dirname, join, resolve } from 'node:path'
import test from 'node:test'
import { fileURLToPath } from 'node:url'

import {
  buildDshMcpServerConfig,
  platformPackageName,
  resolveDaemonCommand,
  resolveMcpCommand,
  SUPPORTED_PLATFORMS,
} from '../host/binary-resolver.js'
import {
  PLATFORM_PACKAGES,
  resolveTargetKey,
  stagePlatformBinaries,
  verifyPlatformPackage,
} from '../../../packages/stet-bin/stage-binaries.mjs'

const HERE = dirname(fileURLToPath(import.meta.url))
const STET_BIN_ROOT = resolve(HERE, '..', '..', '..', 'packages', 'stet-bin')

function touchExe(filePath, content = '#!/bin/sh\nexit 0\n') {
  mkdirSync(dirname(filePath), { recursive: true })
  writeFileSync(filePath, content, { encoding: 'utf8', mode: 0o755 })
  chmodSync(filePath, 0o755)
  return filePath
}

test('SUPPORTED_PLATFORMS covers the 5 distributable OS/CPU targets', () => {
  assert.deepEqual(SUPPORTED_PLATFORMS, [
    'darwin-arm64',
    'darwin-x64',
    'linux-x64',
    'linux-arm64',
    'win32-x64',
  ])
  assert.equal(platformPackageName('darwin', 'arm64'), '@stet/bin-darwin-arm64')
  assert.equal(platformPackageName('win32', 'x64'), '@stet/bin-win32-x64')
  assert.equal(platformPackageName('freebsd', 'x64'), null)
})

test('precedence 1: explicit config and STET_* env overrides resolve unified and standalone binaries', (t) => {
  const root = mkdtempSync(join(tmpdir(), 'stet-bin-prec1-'))
  t.after(() => rmSync(root, { recursive: true, force: true }))

  const pkgDir = join(root, 'packages', 'dsh-plugin-stet')
  mkdirSync(pkgDir, { recursive: true })
  writeFileSync(join(pkgDir, 'package.json'), '{"name":"@stet/dsh-plugin-stet"}')

  const unifiedConfig = touchExe(join(root, 'custom', 'stet'))
  const vaultdConfig = touchExe(join(root, 'custom', 'stet-vaultd'))
  const mcpConfig = touchExe(join(root, 'custom', 'stet-mcp'))
  const unifiedEnv = touchExe(join(root, 'env', 'stet'))
  const vaultdEnv = touchExe(join(root, 'env', 'stet-vaultd'))
  const mcpEnv = touchExe(join(root, 'env', 'stet-mcp'))

  // config.stetBin wins over everything and passes ['daemon'] / ['mcp'].
  assert.deepEqual(
    resolveDaemonCommand({
      packageDir: pkgDir,
      config: { stetBin: unifiedConfig, vaultdPath: vaultdConfig },
      env: { STET_BIN: unifiedEnv, STET_VAULTD_BIN: vaultdEnv, PATH: '' },
    }),
    { command: unifiedConfig, args: ['daemon'] },
  )
  assert.deepEqual(
    resolveMcpCommand({
      packageDir: pkgDir,
      config: { stetBin: unifiedConfig, mcpPath: mcpConfig },
      env: { STET_BIN: unifiedEnv, STET_MCP_BIN: mcpEnv, PATH: '' },
    }),
    { command: unifiedConfig, args: ['mcp'] },
  )

  // config.vaultdPath / config.mcpPath win over env and pass [].
  assert.deepEqual(
    resolveDaemonCommand({
      packageDir: pkgDir,
      config: { vaultdPath: vaultdConfig },
      env: { STET_BIN: unifiedEnv, STET_VAULTD_BIN: vaultdEnv, PATH: '' },
    }),
    { command: vaultdConfig, args: [] },
  )
  assert.deepEqual(
    resolveMcpCommand({
      packageDir: pkgDir,
      config: { mcpPath: mcpConfig },
      env: { STET_BIN: unifiedEnv, STET_MCP_BIN: mcpEnv, PATH: '' },
    }),
    { command: mcpConfig, args: [] },
  )

  // env.STET_BIN passes ['daemon'] / ['mcp']; env.STET_VAULTD_BIN / env.STET_MCP_BIN pass [].
  assert.deepEqual(
    resolveDaemonCommand({
      packageDir: pkgDir,
      config: {},
      env: { STET_BIN: unifiedEnv, STET_VAULTD_BIN: vaultdEnv, PATH: '' },
    }),
    { command: unifiedEnv, args: ['daemon'] },
  )
  assert.deepEqual(
    resolveDaemonCommand({
      packageDir: pkgDir,
      config: {},
      env: { STET_VAULTD_BIN: vaultdEnv, PATH: '' },
    }),
    { command: vaultdEnv, args: [] },
  )
  assert.deepEqual(
    resolveMcpCommand({
      packageDir: pkgDir,
      config: {},
      env: { STET_MCP_BIN: mcpEnv, PATH: '' },
    }),
    { command: mcpEnv, args: [] },
  )
})

test('precedence 2–5: platform package -> bundled bin -> Cargo target -> PATH -> null (including win32 .exe)', (t) => {
  const root = realpathSync(mkdtempSync(join(tmpdir(), 'stet-bin-prec25-')))
  t.after(() => rmSync(root, { recursive: true, force: true }))

  const workspaceDir = join(root, 'workspace')
  const pkgDir = join(workspaceDir, 'packages', 'dsh-plugin-stet')
  mkdirSync(pkgDir, { recursive: true })
  writeFileSync(join(pkgDir, 'package.json'), '{"name":"@stet/dsh-plugin-stet"}')

  const pathDir = join(root, 'sys-bin')
  const baseOpts = {
    packageDir: pkgDir,
    platform: 'linux',
    arch: 'x64',
    config: {},
    env: { PATH: pathDir },
  }

  // Nothing exists -> null.
  assert.equal(resolveDaemonCommand(baseOpts), null)
  assert.equal(resolveMcpCommand(baseOpts), null)

  // Level 5: System PATH standalone, then unified on PATH.
  const pathStandalone = touchExe(join(pathDir, 'stet-vaultd'))
  const pathMcpStandalone = touchExe(join(pathDir, 'stet-mcp'))
  assert.deepEqual(resolveDaemonCommand(baseOpts), { command: pathStandalone, args: [] })
  assert.deepEqual(resolveMcpCommand(baseOpts), { command: pathMcpStandalone, args: [] })

  const pathUnified = touchExe(join(pathDir, 'stet'))
  assert.deepEqual(resolveDaemonCommand(baseOpts), { command: pathUnified, args: ['daemon'] })
  assert.deepEqual(resolveMcpCommand(baseOpts), { command: pathUnified, args: ['mcp'] })

  // Level 4: Ancestor Cargo target/{release,debug} beats PATH.
  const cargoDebugDaemon = touchExe(join(workspaceDir, 'target', 'debug', 'stet-vaultd'))
  assert.deepEqual(resolveDaemonCommand(baseOpts), { command: cargoDebugDaemon, args: [] })
  const cargoReleaseUnified = touchExe(join(workspaceDir, 'target', 'release', 'stet'))
  assert.deepEqual(resolveDaemonCommand(baseOpts), { command: cargoReleaseUnified, args: ['daemon'] })
  assert.deepEqual(resolveMcpCommand(baseOpts), { command: cargoReleaseUnified, args: ['mcp'] })

  // Level 3: Bundled packages/dsh-plugin-stet/bin/ beats Cargo target.
  const bundledUnified = touchExe(join(pkgDir, 'bin', 'stet'))
  assert.deepEqual(resolveDaemonCommand(baseOpts), { command: bundledUnified, args: ['daemon'] })
  assert.deepEqual(resolveMcpCommand(baseOpts), { command: bundledUnified, args: ['mcp'] })

  // Level 2: Platform npm package @stet/bin-linux-x64 beats bundled bin/.
  const npmPkgDir = join(pkgDir, 'node_modules', '@stet', 'bin-linux-x64')
  mkdirSync(npmPkgDir, { recursive: true })
  writeFileSync(join(npmPkgDir, 'package.json'), JSON.stringify({ name: '@stet/bin-linux-x64' }))
  const npmUnified = touchExe(join(npmPkgDir, 'bin', 'stet'))
  assert.deepEqual(resolveDaemonCommand(baseOpts), { command: npmUnified, args: ['daemon'] })
  assert.deepEqual(resolveMcpCommand(baseOpts), { command: npmUnified, args: ['mcp'] })

  // Windows win32-x64 resolves stet.exe inside @stet/bin-win32-x64/bin/stet.exe.
  const winPkgDir = join(pkgDir, 'node_modules', '@stet', 'bin-win32-x64')
  mkdirSync(winPkgDir, { recursive: true })
  writeFileSync(join(winPkgDir, 'package.json'), JSON.stringify({ name: '@stet/bin-win32-x64' }))
  const winExe = touchExe(join(winPkgDir, 'bin', 'stet.exe'))
  assert.deepEqual(
    resolveDaemonCommand({ ...baseOpts, platform: 'win32', arch: 'x64' }),
    { command: winExe, args: ['daemon'] },
  )
  assert.deepEqual(
    resolveMcpCommand({ ...baseOpts, platform: 'win32', arch: 'x64' }),
    { command: winExe, args: ['mcp'] },
  )
})

test('buildDshMcpServerConfig builds a zero-key @deepseek-ai/dsh-mcp-client entry', (t) => {
  const root = mkdtempSync(join(tmpdir(), 'stet-mcp-cfg-'))
  t.after(() => rmSync(root, { recursive: true, force: true }))

  const pkgDir = join(root, 'pkg')
  mkdirSync(pkgDir, { recursive: true })
  writeFileSync(join(pkgDir, 'package.json'), '{"name":"@stet/dsh-plugin-stet"}')
  const stetExe = touchExe(join(pkgDir, 'bin', 'stet'))
  const profileDir = join(root, 'dsh-profile')

  const serverConfig = buildDshMcpServerConfig({
    packageDir: pkgDir,
    profileDir,
    config: {},
    env: { STET_VAULT_KEY_HEX: 'ff'.repeat(32), PATH: '' },
  })

  assert.deepEqual(serverConfig, {
    serverName: 'stet',
    transport: 'stdio',
    command: stetExe,
    args: ['mcp'],
    env: {
      STET_VAULT_DB: join(profileDir, 'stet', 'vault.db'),
      STET_VAULT_KEY_FILE: join(profileDir, 'stet', 'vault.key'),
      STET_IPC_SOCKET: join(profileDir, 'stet', 'vault.sock'),
    },
  })
  // Never leaks STET_VAULT_KEY_HEX into MCP config env or args.
  assert.equal(JSON.stringify(serverConfig).includes('ff'.repeat(32)), false)
})

test('packages/stet-bin scaffolds verify cleanly and stage-binaries.mjs stages 0o755 executables', async (t) => {
  // Verify all 5 committed platform package scaffolds in packages/stet-bin/.
  for (const targetKey of Object.keys(PLATFORM_PACKAGES)) {
    const verified = await verifyPlatformPackage(join(STET_BIN_ROOT, targetKey), {
      expectedTarget: targetKey,
      requireBinaries: false,
    })
    assert.equal(verified.packageName, `@stet/bin-${targetKey}`)
  }

  // Test Rust target triple mapping.
  assert.equal(resolveTargetKey({ target: 'aarch64-apple-darwin' }), 'darwin-arm64')
  assert.equal(resolveTargetKey({ target: 'x86_64-unknown-linux-musl' }), 'linux-x64')
  assert.equal(resolveTargetKey({ target: 'x86_64-pc-windows-msvc' }), 'win32-x64')

  // Stage compiled binaries into a temporary copy of @stet/bin-darwin-arm64 and @stet/bin-win32-x64.
  const tempRoot = realpathSync(mkdtempSync(join(tmpdir(), 'stet-stage-test-')))
  t.after(() => rmSync(tempRoot, { recursive: true, force: true }))

  const fakePackagesRoot = join(tempRoot, 'stet-bin')
  for (const targetKey of ['darwin-arm64', 'win32-x64']) {
    const srcPkg = join(STET_BIN_ROOT, targetKey)
    const dstPkg = join(fakePackagesRoot, targetKey)
    mkdirSync(join(dstPkg, 'bin'), { recursive: true })
    writeFileSync(
      join(dstPkg, 'package.json'),
      (await import('node:fs')).readFileSync(join(srcPkg, 'package.json'), 'utf8'),
    )
    writeFileSync(
      join(dstPkg, 'index.js'),
      (await import('node:fs')).readFileSync(join(srcPkg, 'index.js'), 'utf8'),
    )
  }

  const buildOut = join(tempRoot, 'target', 'release')
  mkdirSync(buildOut, { recursive: true })
  // Write with non-executable 0o644 first to prove stagePlatformBinaries sets 0o755.
  writeFileSync(join(buildOut, 'stet'), '#!/bin/sh\necho stet\n', { mode: 0o644 })
  writeFileSync(join(buildOut, 'stet.exe'), 'MZ-fake-win32-binary', { mode: 0o644 })

  const stagedMac = await stagePlatformBinaries({
    sourceDir: buildOut,
    target: 'aarch64-apple-darwin',
    packagesRoot: fakePackagesRoot,
    requireUnified: true,
  })
  assert.equal(stagedMac.packageName, '@stet/bin-darwin-arm64')
  assert.equal(stagedMac.staged.length, 1)
  assert.equal(stagedMac.staged[0].name, 'stet')
  assert.equal(statSync(stagedMac.staged[0].path).mode & 0o777, 0o755)
  assert.match(stagedMac.staged[0].sha256, /^[0-9a-f]{64}$/)

  const stagedWin = await stagePlatformBinaries({
    sourceDir: buildOut,
    target: 'win32-x64',
    packagesRoot: fakePackagesRoot,
    requireUnified: true,
  })
  assert.equal(stagedWin.packageName, '@stet/bin-win32-x64')
  assert.equal(stagedWin.staged[0].name, 'stet.exe')
})
