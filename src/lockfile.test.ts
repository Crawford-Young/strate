import { readFileSync } from 'node:fs'
import { join } from 'node:path'
import { expect, it } from 'vitest'

const read = (name: string): string => readFileSync(join(import.meta.dirname, '..', name), 'utf8')

// Bun 1.4.2 drops the empty list from bun.lock on any re-lock. Without a list, Bun runs the
// install scripts of its built-in trusted packages. If this fails, put the line back by hand.
it.each(['package.json', 'bun.lock'])('%s trusts no dependency to run install scripts', (name) => {
  expect(read(name)).toMatch(/^ {2}"trustedDependencies": \[\],$/m)
})
