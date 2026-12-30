import { readFileSync } from 'node:fs'
import { join } from 'node:path'
import { describe, expect, it } from 'vitest'

const tokens = readFileSync(
  join(import.meta.dirname, '../node_modules/@crawfordyoung/ui/src/styles/tokens.css'),
  'utf8',
)
const dark = tokens.slice(tokens.indexOf('.dark {'))

function luminance(token: string): number {
  const rgb = new RegExp(`--${token}:\\s*(\\d+) (\\d+) (\\d+);`).exec(dark) ?? []
  const [r = NaN, g = NaN, b = NaN] = rgb.slice(1).map((channel) => {
    const c = Number(channel) / 255
    return c <= 0.04045 ? c / 12.92 : ((c + 0.055) / 1.055) ** 2.4
  })
  return 0.2126 * r + 0.7152 * g + 0.0722 * b
}

describe('dark text tokens', () => {
  it.each(['success-text', 'warning-text', 'destructive-text', 'muted-foreground'])(
    '%s clears AA on the background and surface',
    (token) => {
      for (const behind of ['background', 'surface']) {
        const ratio = (luminance(token) + 0.05) / (luminance(behind) + 0.05)
        expect(ratio).toBeGreaterThanOrEqual(4.5)
      }
    },
  )
})
