#!/usr/bin/env node
/**
 * Launch Stet's DSH daily-driver head (`dsh --profile stet`).
 *
 * Resolves `dsh` in deterministic order:
 *   1. `DSH_BIN` env override
 *   2. Repo-local `node_modules/.bin/dsh` (if `@deepseek-ai/dsh` is installed locally)
 *   3. `dsh` on system `PATH`
 */

import { spawn } from 'node:child_process'
import { existsSync } from 'node:fs'
import { homedir } from 'node:os'
import { delimiter, dirname, join, resolve } from 'node:path'
import { fileURLToPath, pathToFileURL } from 'node:url'

const __dirname = dirname(fileURLToPath(import.meta.url))
const REPO_ROOT = resolve(__dirname, '..')

export function resolveDshBinary({ repoRoot = REPO_ROOT, env = process.env } = {}) {
  if (typeof env.DSH_BIN === 'string' && env.DSH_BIN.trim()) {
    return env.DSH_BIN.trim()
  }
  const exe = process.platform === 'win32' ? 'dsh.cmd' : 'dsh'
  const localBin = join(repoRoot, 'node_modules', '.bin', exe)
  if (existsSync(localBin)) return localBin

  const rawPath = env.PATH ?? env.Path ?? ''
  for (const dir of String(rawPath).split(delimiter)) {
    const trimmed = dir.trim()
    if (!trimmed) continue
    const candidate = join(trimmed, exe)
    if (existsSync(candidate)) return candidate
  }
  return null
}

function main() {
  const userArgs = process.argv.slice(2)
  let profile = 'stet'
  const passArgs = []
  for (let i = 0; i < userArgs.length; i += 1) {
    const arg = userArgs[i]
    if (arg === '--profile' && i + 1 < userArgs.length) {
      profile = userArgs[++i]
    } else {
      passArgs.push(arg)
    }
  }

  const dshBin = resolveDshBinary()
  if (!dshBin) {
    console.error('[stet start] Could not find `dsh` (`@deepseek-ai/dsh`).')
    console.error('Install DeepSeek Harness once:')
    console.error('  npm install -g @deepseek-ai/dsh@0.3.0-rc.4')
    console.error('Or set DSH_BIN=/path/to/dsh and retry.')
    process.exit(1)
  }

  const dshHome = resolve(process.env.DSH_HOME || join(homedir(), '.dsh'))
  const profilePkg = join(dshHome, 'profiles', profile, 'package.json')
  if (!existsSync(profilePkg)) {
    console.error(`[stet start] Profile "${profile}" is not set up yet (${profilePkg} missing).`)
    console.error(`Run: pnpm run setup${profile !== 'stet' ? ` -- --profile ${profile}` : ''}`)
    process.exit(1)
  }

  const child = spawn(dshBin, ['--profile', profile, ...passArgs], {
    stdio: 'inherit',
    env: process.env,
  })
  child.on('exit', (code, signal) => {
    if (signal) process.kill(process.pid, signal)
    process.exit(code ?? 0)
  })
}

if (process.argv[1] && import.meta.url === pathToFileURL(resolve(process.argv[1])).href) {
  main()
}
