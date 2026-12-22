import { dirname, join } from 'node:path'
import { fileURLToPath } from 'node:url'

const HERE = dirname(fileURLToPath(import.meta.url))

export function binaryPath(name = 'stet') {
  const exeName = name.endsWith('.exe') ? name : `${name}.exe`
  return join(HERE, 'bin', exeName)
}
