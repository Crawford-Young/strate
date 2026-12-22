import { readFileSync } from 'node:fs'
import { join } from 'node:path'
import { describe, expect, it } from 'vitest'

// Read as text: vitest blanks a `?raw` import of a .css file.
const css = readFileSync(join(import.meta.dirname, 'index.css'), 'utf8')

describe('bundled fonts', () => {
  it.each([
    ['--font-sans', '@fontsource-variable/geist', 'Geist Variable'],
    ['--font-mono', '@fontsource-variable/geist-mono', 'Geist Mono Variable'],
  ])('points %s at a locally bundled face', (token, pkg, family) => {
    expect(css).toContain(`@import '${pkg}';`)
    expect(css).toMatch(new RegExp(`${token}:\\s*'${family}',`))
    // The name must be the one the package's @font-face rules declare.
    const faces = readFileSync(
      join(import.meta.dirname, '../node_modules', pkg, 'index.css'),
      'utf8',
    )
    expect(faces).toContain(`font-family: '${family}';`)
    expect(faces).not.toMatch(/https?:/)
  })
})
