import { readFileSync } from 'node:fs'
import { join } from 'node:path'
import { describe, expect, it } from 'vitest'

// Read as text: vitest blanks a `?raw` import of a .css file.
const css = readFileSync(join(import.meta.dirname, 'index.css'), 'utf8')

/** The text between the braces opened at `open`, braces matched. */
function braced(text: string, open: number): string {
  let depth = 0
  for (let i = open; i < text.length; i++) {
    if (text[i] === '{') depth++
    if (text[i] === '}' && --depth === 0) return text.slice(open + 1, i)
  }
  return ''
}

/** The bodies of every `@media (prefers-reduced-motion: reduce)` block, joined. */
function reduced(): string {
  const blocks: string[] = []
  const media = /@media\s*\(prefers-reduced-motion:\s*reduce\)\s*\{/g
  for (const m of css.matchAll(media)) blocks.push(braced(css, m.index + m[0].length - 1))
  return blocks.join('\n')
}

/** The declarations of the first rule in `text` whose selector list names `selector`. */
function rule(text: string, selector: string): string {
  for (const m of text.matchAll(/([^{}]+)\{([^{}]*)\}/g)) {
    const names = (m[1] as string).split(',').map((s) => s.trim())
    if (names.includes(selector)) return m[2] as string
  }
  return ''
}

/** The body of `@keyframes name`. */
function keyframes(name: string): string {
  const at = css.search(new RegExp(`@keyframes\\s+${name}\\s*\\{`))
  return at < 0 ? '' : braced(css, css.indexOf('{', at))
}

describe('canvas motion in index.css', () => {
  it('flows the edge dots parent to child: an infinite dash-offset animation on the edge path', () => {
    const frames = keyframes('agent-edge-flow')
    // The dash pattern runs forward along the path (source to target) as the offset falls.
    expect(frames).toMatch(/stroke-dashoffset:\s*-\d/)
    const path = rule(css, '.agent-edge-flow .react-flow__edge-path')
    expect(path).toMatch(/animation:[^;]*agent-edge-flow/)
    expect(path).toMatch(/infinite/)
    expect(path).toMatch(/linear/)
  })

  it('fades a joining node in and scales it up over 600 ms, ease-out, once', () => {
    const frames = keyframes('agent-node-join')
    expect(frames).toMatch(/opacity:\s*0/)
    expect(frames).toMatch(/scale\(/)
    const decls = rule(css, '.agent-node-join')
    expect(decls).toMatch(/animation:[^;]*agent-node-join/)
    expect(decls).toMatch(/600ms/)
    expect(decls).toMatch(/cubic-bezier\(\s*0?\.25,\s*1,\s*0?\.5,\s*1\s*\)/)
    expect(decls).not.toMatch(/infinite/)
  })

  it('fades a leaving node out over 600 ms, holding the end, and makes it inert to the pointer', () => {
    const frames = keyframes('agent-node-leave')
    expect(frames).toMatch(/opacity:\s*0/)
    const decls = rule(css, '.agent-node-leave')
    expect(decls).toMatch(/animation:[^;]*agent-node-leave/)
    expect(decls).toMatch(/600ms/)
    expect(decls).toMatch(/forwards/)
    expect(decls).toMatch(/pointer-events:\s*none/)
  })

  it('glides a staying node: a transform transition on the node wrapper', () => {
    expect(rule(css, '.agent-node')).toMatch(/transition:[^;]*transform/)
  })

  it('fades the dot grid toward the canvas edges with a radial mask on the background layer', () => {
    const decls = rule(css, '.react-flow__background')
    expect(decls).toMatch(/mask-image:\s*radial-gradient\(/)
  })

  it('stops the edge flow, join, leave and glide under reduced motion, and keeps the grid fade', () => {
    const block = reduced()
    expect(rule(block, '.agent-edge-flow .react-flow__edge-path')).toMatch(/animation:\s*none/)
    expect(rule(block, '.agent-node-join')).toMatch(/animation:\s*none/)
    expect(rule(block, '.agent-node-leave')).toMatch(/animation:\s*none/)
    expect(rule(block, '.agent-node')).toMatch(/transition:\s*none/)
    expect(block).not.toMatch(/mask-image/)
  })
})

describe('the React Flow attribution in index.css', () => {
  it('is muted text on an opaque surface, a pair tokens.test.ts holds to AA', () => {
    expect(rule(css, '.react-flow .react-flow__attribution')).toMatch(
      /background:\s*rgb\(var\(--surface\)\);/,
    )
    expect(rule(css, '.react-flow .react-flow__attribution a')).toMatch(
      /color:\s*rgb\(var\(--muted-foreground\)\);/,
    )
  })
})
