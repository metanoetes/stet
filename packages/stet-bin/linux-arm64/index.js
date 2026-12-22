import { dirname, join } from 'node:path'
import { fileURLToPath } from 'node:url'

const HERE = dirname(fileURLToPath(import.meta.url))

export function binaryPath(name = 'stet') {
  return join(HERE, 'bin', name)
}
