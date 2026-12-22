#!/usr/bin/env node
// CLI launcher for `@stet/desktop` (`Stet.app` local runtime supervisor).
//
// Usage:
//   node apps/desktop/src/cli.mjs [--port 0] [--open] [--app-data <dir>] [--standalone] [--json]

import { spawn } from 'node:child_process'
import { fileURLToPath } from 'node:url'
import { resolve } from 'node:path'

import { DesktopSupervisor } from './supervisor.mjs'

export function parseCliArgs(argv = process.argv.slice(2)) {
  const opts = {
    port: 0,
    open: false,
    appDataDir: undefined,
    workspaceDir: undefined,
    stetBin: undefined,
    dshBin: undefined,
    dshProfileDir: undefined,
    preferDsh: true,
    json: false,
    help: false,
  }

  for (let i = 0; i < argv.length; i += 1) {
    const arg = argv[i]
    if (arg === '--help' || arg === '-h') {
      opts.help = true
    } else if (arg === '--open') {
      opts.open = true
    } else if (arg === '--standalone' || arg === '--no-dsh') {
      opts.preferDsh = false
    } else if (arg === '--json') {
      opts.json = true
    } else if (arg === '--port' && i + 1 < argv.length) {
      opts.port = Number(argv[++i]) || 0
    } else if (arg.startsWith('--port=')) {
      opts.port = Number(arg.slice('--port='.length)) || 0
    } else if ((arg === '--app-data' || arg === '--app-data-dir') && i + 1 < argv.length) {
      opts.appDataDir = resolve(argv[++i])
    } else if (arg.startsWith('--app-data=')) {
      opts.appDataDir = resolve(arg.slice('--app-data='.length))
    } else if (arg === '--workspace' && i + 1 < argv.length) {
      opts.workspaceDir = resolve(argv[++i])
    } else if (arg === '--stet-bin' && i + 1 < argv.length) {
      opts.stetBin = resolve(argv[++i])
    } else if (arg === '--dsh-bin' && i + 1 < argv.length) {
      opts.dshBin = resolve(argv[++i])
    } else if (arg === '--dsh-profile' && i + 1 < argv.length) {
      opts.dshProfileDir = resolve(argv[++i])
    }
  }
  return opts
}

function openSystemBrowser(url, platform = process.platform) {
  const command =
    platform === 'darwin'
      ? ['open', [url]]
      : platform === 'win32'
        ? ['cmd', ['/c', 'start', '', url]]
        : ['xdg-open', [url]]
  const child = spawn(command[0], command[1], {
    stdio: 'ignore',
    detached: true,
  })
  child.unref()
}

function printHelp() {
  process.stdout.write(
    [
      'Stet Desktop Runtime Supervisor (@stet/desktop)',
      '',
      'Usage:',
      '  node apps/desktop/src/cli.mjs [options]',
      '',
      'Options:',
      '  --port <n>          Localhost port to bind (default: 0 ephemeral)',
      '  --open              Open launch URL in system browser on startup',
      '  --app-data <dir>    Override application data & vault directory',
      '  --workspace <dir>   Override Markdown essay workspace (default: ~/Documents/Stet)',
      '  --standalone        Force built-in standalone web shell (skip DSH detection)',
      '  --stet-bin <path>   Explicit path to stet or stet-vaultd binary',
      '  --dsh-bin <path>    Explicit path to pinned dsh binary',
      '  --json              Emit machine-readable startup JSON on stdout',
      '  --help, -h          Show this help message',
      '',
    ].join('\n'),
  )
}

export async function runCli(argv = process.argv.slice(2)) {
  const opts = parseCliArgs(argv)
  if (opts.help) {
    printHelp()
    return null
  }

  const supervisor = new DesktopSupervisor({
    port: opts.port,
    appDataDir: opts.appDataDir,
    workspaceDir: opts.workspaceDir,
    stetBin: opts.stetBin,
    dshBin: opts.dshBin,
    dshProfileDir: opts.dshProfileDir,
    preferDsh: opts.preferDsh,
    trapSignals: true,
  })

  const status = await supervisor.start()
  if (opts.json) {
    process.stdout.write(`${JSON.stringify(status)}\n`)
  } else {
    process.stdout.write(
      [
        `Stet Desktop (${status.mode}) listening on ${status.baseUrl}`,
        `  App Data : ${status.appDataDir}`,
        `  Vault IPC: ${status.socketPath}`,
        `  Launch   : ${status.launchUrl}`,
        '',
      ].join('\n'),
    )
  }

  if (opts.open && status.launchUrl) {
    openSystemBrowser(status.launchUrl)
  }

  return supervisor
}

const isMain =
  process.argv[1] && resolve(fileURLToPath(import.meta.url)) === resolve(process.argv[1])

if (isMain) {
  runCli().catch((error) => {
    process.stderr.write(`[stet-desktop] fatal: ${error?.message || String(error)}\n`)
    process.exit(1)
  })
}
