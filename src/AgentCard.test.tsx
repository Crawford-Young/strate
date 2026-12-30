import { fireEvent, render, screen, within } from '@testing-library/react'
import { readFileSync } from 'node:fs'
import { join } from 'node:path'
import { describe, expect, it, vi } from 'vitest'
import { AgentCard, splitPath } from './AgentCard'
import type { GraphAgent } from './api'

// Read as text: vitest blanks a `?raw` import of a .css file.
const css = readFileSync(join(import.meta.dirname, 'index.css'), 'utf8')

function agent(over: Partial<GraphAgent> = {}): GraphAgent {
  return {
    id: 7,
    agentId: 'a-7',
    kind: 'subagent',
    name: 'agent-7',
    agentType: null,
    description: null,
    model: null,
    state: 'working',
    costUsd: 1.5,
    contextTokens: null,
    contextPct: 42.4,
    parent: null,
    sessionId: 's-1',
    role: null,
    lane: 'subagent',
    charge: null,
    chargeKey: 'issue_demo-12',
    chargeSource: 'branch',
    links: [],
    cwd: '/work/demo-app/.worktrees/demo-12-search',
    gitBranch: 'feat/12-search',
    cloud: null,
    ...over,
  }
}

const dot = (c: HTMLElement) => c.querySelector('[data-slot="dot"]') as HTMLElement

describe('splitPath', () => {
  it('splits at the last forward slash, the head keeping its separator', () => {
    expect(splitPath('/work/demo-app/src')).toEqual({ head: '/work/demo-app/', leaf: 'src' })
  })

  it('splits at the last backslash too', () => {
    expect(splitPath('C:\\work\\demo-app')).toEqual({ head: 'C:\\work\\', leaf: 'demo-app' })
  })

  it('splits at whichever separator comes last in a mixed path', () => {
    expect(splitPath('C:\\work/demo-app')).toEqual({ head: 'C:\\work/', leaf: 'demo-app' })
  })

  it('ignores a trailing separator', () => {
    expect(splitPath('/work/demo-app/')).toEqual({ head: '/work/', leaf: 'demo-app' })
    expect(splitPath('C:\\work\\demo-app\\')).toEqual({ head: 'C:\\work\\', leaf: 'demo-app' })
  })

  it('gives a bare leaf an empty head', () => {
    expect(splitPath('demo-app')).toEqual({ head: '', leaf: 'demo-app' })
  })

  it('keeps a root-only path whole as the leaf', () => {
    expect(splitPath('/')).toEqual({ head: '', leaf: '/' })
    expect(splitPath('\\')).toEqual({ head: '', leaf: '\\' })
  })
})

describe('AgentCard contents', () => {
  it('keeps what the card always carried', () => {
    render(
      <AgentCard
        agent={agent({ role: 'builder', description: 'Builds the search' })}
        selected={false}
      />,
    )
    const card = screen.getByRole('button', { name: /builder/ })
    expect(card).toHaveAttribute('type', 'button')
    expect(card).toHaveAttribute('data-agent', '7')
    expect(card).toHaveAttribute('title', 'Builds the search')
    expect(within(card).getByText('builder')).toBeInTheDocument()
    expect(card).toHaveTextContent('working')
    expect(card.querySelector('[data-slot="cost"]')).toHaveTextContent('$1.50')
    const meta = card.querySelector('[data-slot="meta"]') as HTMLElement
    expect(meta).toHaveTextContent(/^subagent\s*issue_demo-12/)
    expect(meta.querySelector('[data-slot="charge"]')).toBeInTheDocument()
    expect(within(card).getByRole('meter')).toBeInTheDocument()
    expect(card).toHaveTextContent('42%')
  })

  it('names the card by the role, else the agent name', () => {
    const { rerender } = render(<AgentCard agent={agent({ role: 'builder' })} selected={false} />)
    expect(screen.getByText('builder')).toBeInTheDocument()
    rerender(<AgentCard agent={agent({ role: null, name: 'helper' })} selected={false} />)
    expect(screen.getByText('helper')).toBeInTheDocument()
  })

  it('shows the state as words for each state', () => {
    const { rerender } = render(
      <AgentCard agent={agent({ state: 'needs_you' })} selected={false} />,
    )
    expect(screen.getByRole('button')).toHaveTextContent('needs you')
    rerender(<AgentCard agent={agent({ state: 'idle' })} selected={false} />)
    expect(screen.getByRole('button')).toHaveTextContent('idle')
  })

  it('has no gauge and no % label while the context is unknown', () => {
    render(<AgentCard agent={agent({ contextPct: null })} selected={false} />)
    expect(screen.queryByRole('meter')).not.toBeInTheDocument()
    expect(screen.getByRole('button')).not.toHaveTextContent('%')
  })

  it('reflects selection as aria-pressed', () => {
    const { rerender } = render(<AgentCard agent={agent()} selected={false} />)
    expect(screen.getByRole('button')).toHaveAttribute('aria-pressed', 'false')
    rerender(<AgentCard agent={agent()} selected />)
    expect(screen.getByRole('button')).toHaveAttribute('aria-pressed', 'true')
  })

  it('passes focus and click through to its owner', () => {
    const onFocus = vi.fn()
    const onClick = vi.fn()
    render(<AgentCard agent={agent()} selected={false} onFocus={onFocus} onClick={onClick} />)
    fireEvent.focus(screen.getByRole('button'))
    fireEvent.click(screen.getByRole('button'))
    expect(onFocus).toHaveBeenCalledTimes(1)
    expect(onClick).toHaveBeenCalledTimes(1)
  })

  it('is 232 px wide, the layout footprint', () => {
    render(<AgentCard agent={agent()} selected={false} />)
    expect(screen.getByRole('button')).toHaveClass('w-[232px]')
  })
})

describe('AgentCard chips row', () => {
  it('shows the path chip: folder icon, head and leaf, the full path as its title', () => {
    render(<AgentCard agent={agent()} selected={false} />)
    const chip = screen.getByRole('button').querySelector('[data-slot="path-chip"]') as HTMLElement
    expect(chip).toHaveAttribute('title', '/work/demo-app/.worktrees/demo-12-search')
    expect(chip.querySelector('svg')).toHaveAttribute('aria-hidden', 'true')
    expect(chip.querySelector('[data-slot="path-head"]')).toHaveTextContent(
      '/work/demo-app/.worktrees/',
    )
    expect(chip.querySelector('[data-slot="path-leaf"]')).toHaveTextContent('demo-12-search')
    expect(chip).toHaveClass('rounded-full', 'border', 'min-w-0')
    expect(chip.querySelector('[data-slot="path-head"]')).toHaveClass('truncate')
    expect(chip.querySelector('[data-slot="path-leaf"]')).toHaveClass('text-foreground')
  })

  it('shows the branch chip: icon, end-truncating text, the full branch as its title', () => {
    render(<AgentCard agent={agent()} selected={false} />)
    const chip = screen
      .getByRole('button')
      .querySelector('[data-slot="branch-chip"]') as HTMLElement
    expect(chip).toHaveAttribute('title', 'feat/12-search')
    expect(chip).toHaveTextContent('feat/12-search')
    expect(chip.querySelector('svg')).toHaveAttribute('aria-hidden', 'true')
    expect(chip.querySelector('.truncate')).toHaveTextContent('feat/12-search')
    expect(chip).toHaveClass('rounded-full', 'border')
  })

  it('puts the chips row between the lane/charge row and the gauge, path before branch', () => {
    render(<AgentCard agent={agent()} selected={false} />)
    const card = screen.getByRole('button')
    const meta = card.querySelector('[data-slot="meta"]') as HTMLElement
    const chips = card.querySelector('[data-slot="chips"]') as HTMLElement
    const gauge = within(card).getByRole('meter')
    expect(meta.nextElementSibling).toBe(chips)
    expect(chips.children[0]).toHaveAttribute('data-slot', 'path-chip')
    expect(chips.children[1]).toHaveAttribute('data-slot', 'branch-chip')
    // The gauge is the chips row's next sibling, or sits directly inside it.
    const next = chips.nextElementSibling as HTMLElement
    expect(next === gauge || next.contains(gauge)).toBe(true)
    expect(chips.contains(gauge)).toBe(false)
  })

  it('wraps head and leaf in one span, so the chip gap separates only the icon and the path', () => {
    render(<AgentCard agent={agent()} selected={false} />)
    const chip = screen.getByRole('button').querySelector('[data-slot="path-chip"]') as HTMLElement
    expect(chip.children).toHaveLength(2)
    expect((chip.children[0] as Element).tagName.toLowerCase()).toBe('svg')
    const mid = chip.children[1] as HTMLElement
    expect(mid.children).toHaveLength(2)
    expect(mid.children[0]).toHaveAttribute('data-slot', 'path-head')
    expect(mid.children[1]).toHaveAttribute('data-slot', 'path-leaf')
    expect(mid).toHaveClass('min-w-0')
    expect(mid.className).not.toMatch(/\bgap-/)
  })

  it('shows a dashed "no path" chip for a null cwd, with no leaf', () => {
    render(<AgentCard agent={agent({ cwd: null })} selected={false} />)
    const chip = screen.getByRole('button').querySelector('[data-slot="path-chip"]') as HTMLElement
    expect(chip).toHaveTextContent('no path')
    expect(chip).toHaveClass('border-dashed', 'italic', 'font-normal', 'opacity-70')
    expect(chip.querySelector('[data-slot="path-leaf"]')).toBeNull()
  })

  it('shows a dashed "none" chip for a null branch', () => {
    render(<AgentCard agent={agent({ gitBranch: null })} selected={false} />)
    const chip = screen
      .getByRole('button')
      .querySelector('[data-slot="branch-chip"]') as HTMLElement
    expect(chip).toHaveTextContent('none')
    expect(chip).toHaveClass('border-dashed', 'italic', 'font-normal', 'opacity-70')
  })

  it('does not dash a chip that has a value', () => {
    render(<AgentCard agent={agent()} selected={false} />)
    const card = screen.getByRole('button')
    expect(card.querySelector('[data-slot="path-chip"]')).not.toHaveClass('border-dashed')
    expect(card.querySelector('[data-slot="branch-chip"]')).not.toHaveClass('border-dashed')
  })

  it('shows a bare-leaf path with an empty head', () => {
    render(<AgentCard agent={agent({ cwd: 'demo-app' })} selected={false} />)
    const chip = screen.getByRole('button').querySelector('[data-slot="path-chip"]') as HTMLElement
    expect(chip.querySelector('[data-slot="path-leaf"]')).toHaveTextContent('demo-app')
    expect(chip.querySelector('[data-slot="path-head"]')).toHaveTextContent(/^$/)
  })
})

describe('AgentCard effects', () => {
  it('colours the state label with the text tone tokens', () => {
    const tones = {
      working: 'text-success-text',
      needs_you: 'text-warning-text',
      idle: 'text-muted-foreground',
      done: 'text-muted-foreground',
    } as const
    for (const state of Object.keys(tones) as (keyof typeof tones)[]) {
      const { unmount } = render(<AgentCard agent={agent({ state })} selected={false} />)
      const cost = screen.getByRole('button').querySelector('[data-slot="cost"]') as HTMLElement
      expect(cost.parentElement).toHaveClass(tones[state])
      unmount()
    }
  })

  it('breathes the dot of a working agent only', () => {
    const { rerender } = render(<AgentCard agent={agent({ state: 'working' })} selected={false} />)
    expect(dot(screen.getByRole('button'))).toHaveClass('agent-dot-breathe')
    for (const state of ['idle', 'needs_you', 'done'] as const) {
      rerender(<AgentCard agent={agent({ state })} selected={false} />)
      expect(dot(screen.getByRole('button'))).not.toHaveClass('agent-dot-breathe')
    }
  })

  it('glows a needs-you card only', () => {
    const { rerender } = render(
      <AgentCard agent={agent({ state: 'needs_you' })} selected={false} />,
    )
    expect(screen.getByRole('button')).toHaveClass('agent-card-glow')
    for (const state of ['working', 'idle', 'done'] as const) {
      rerender(<AgentCard agent={agent({ state })} selected={false} />)
      expect(screen.getByRole('button')).not.toHaveClass('agent-card-glow')
    }
  })

  it('keeps the selection and keyboard focus rings on a selected needs-you card', () => {
    render(<AgentCard agent={agent({ state: 'needs_you' })} selected />)
    const card = screen.getByRole('button')
    expect(card).toHaveClass('agent-card-glow', 'ring-2', 'ring-accent')
    expect(card).toHaveClass('focus-visible:ring-2', 'focus-visible:ring-ring')
  })
})

/** The body of the first `@media (prefers-reduced-motion: reduce)` block, braces matched. */
function reducedBlock(): string {
  const start = css.search(/@media\s*\(prefers-reduced-motion:\s*reduce\)\s*\{/)
  if (start < 0) return ''
  let depth = 0
  const open = css.indexOf('{', start)
  for (let i = open; i < css.length; i++) {
    if (css[i] === '{') depth++
    if (css[i] === '}' && --depth === 0) return css.slice(open + 1, i)
  }
  return ''
}

describe('index.css effects', () => {
  it('defines both keyframes', () => {
    expect(css).toMatch(/@keyframes\s+agent-breathe\s*\{/)
    expect(css).toMatch(/@keyframes\s+agent-glow\s*\{/)
  })

  it('animates the breathing dot with agent-breathe on a slow infinite loop', () => {
    const rule = css.match(/\.agent-dot-breathe\s*\{([^}]*)\}/)?.[1] ?? ''
    expect(rule).toMatch(/animation:[^;]*agent-breathe/)
    expect(rule).toMatch(/infinite/)
  })

  it('leaves the card element box-shadow to the ring utilities', () => {
    const rule = css.match(/\.agent-card-glow\s*\{([^}]*)\}/)?.[1] ?? ''
    expect(rule).not.toMatch(/box-shadow/)
    // No keyframes the card element runs may animate box-shadow.
    const names = [...rule.matchAll(/animation(?:-name)?:\s*([\w-]+)/g)].map((m) => m[1])
    for (const name of names) {
      const frames =
        css.match(new RegExp(`@keyframes\\s+${name}\\s*\\{[\\s\\S]*?\\n\\}`))?.[0] ?? ''
      expect(frames).not.toMatch(/box-shadow/)
    }
  })

  it('draws the needs-you glow on a ::after pseudo-element from the warning token', () => {
    const rule = css.match(/\.agent-card-glow::after\s*\{([^}]*)\}/)?.[1] ?? ''
    expect(rule).toMatch(/box-shadow:[^;]*--warning/)
    expect(rule).toMatch(/pointer-events:\s*none/)
    expect(rule).toMatch(/position:\s*absolute/)
    const card = css.match(/\.agent-card-glow\s*\{([^}]*)\}/)?.[1] ?? ''
    expect(card).toMatch(/position:\s*relative/)
  })

  it('pulses the glow pseudo-element by opacity, not box-shadow', () => {
    const rule = css.match(/\.agent-card-glow::after\s*\{([^}]*)\}/)?.[1] ?? ''
    expect(rule).toMatch(/animation:[^;]*agent-glow/)
    const frames = css.match(/@keyframes\s+agent-glow\s*\{[\s\S]*?\n\}/)?.[0] ?? ''
    expect(frames).toMatch(/opacity/)
    expect(frames).not.toMatch(/box-shadow/)
  })

  it('stops both animations under prefers-reduced-motion: reduce, keeping the static glow', () => {
    const block = reducedBlock()
    expect(block).toMatch(/\.agent-dot-breathe\b/)
    expect(block).toMatch(/\.agent-card-glow::after\b/)
    expect(block).toMatch(/animation:\s*none/)
    expect(block).not.toMatch(/box-shadow:\s*none/)
    expect(block).not.toMatch(/opacity:\s*0/)
  })
})

describe('AgentCard for a cloud session', () => {
  const cloudAgent = (over: Partial<GraphAgent> = {}) =>
    agent({
      id: -3,
      agentId: null,
      kind: 'orchestrator',
      name: 'Lorem director',
      lane: 'cloud',
      state: 'idle',
      costUsd: null,
      contextPct: null,
      cwd: null,
      gitBranch: null,
      chargeKey: null,
      chargeSource: 'unlinked',
      model: 'claude-opus-5-5',
      cloud: {
        status: 'review_ready',
        url: 'https://claude.ai/code/session_lorem1',
        tags: [],
        updatedAt: '2026-12-03T09:59:00Z',
      },
      ...over,
    })

  it('shows its lane, roster status and model, and an unknown cost', () => {
    render(<AgentCard agent={cloudAgent()} selected={false} />)
    const card = screen.getByRole('button', { name: /Lorem director/ })
    expect(card).toHaveAttribute('data-agent', '-3')
    expect(card.querySelector('[data-slot="meta"]')).toHaveTextContent(/^cloud/)
    expect(card).toHaveTextContent('review ready')
    expect(card).not.toHaveTextContent(/\bidle\b/)
    expect(card.querySelector('[data-slot="cost"]')).toHaveTextContent('$—')
    const model = card.querySelector('[data-slot="model-chip"]') as HTMLElement
    expect(model).toHaveTextContent('claude-opus-5-5')
    expect(model).toHaveAttribute('title', 'claude-opus-5-5')
    expect(screen.queryByRole('meter')).not.toBeInTheDocument()
  })

  it('has no path or branch chip: a cloud session runs nowhere local', () => {
    render(<AgentCard agent={cloudAgent()} selected={false} />)
    expect(document.querySelector('[data-slot="path-chip"]')).toBeNull()
    expect(document.querySelector('[data-slot="branch-chip"]')).toBeNull()
  })

  it('shows a dashed "no model" chip when the roster names none', () => {
    render(<AgentCard agent={cloudAgent({ model: null })} selected={false} />)
    const model = document.querySelector('[data-slot="model-chip"]') as HTMLElement
    expect(model).toHaveTextContent('no model')
    expect(model).toHaveClass('border-dashed')
    expect(model).not.toHaveAttribute('title')
  })

  it('names each roster status on the card', () => {
    const { rerender } = render(<AgentCard agent={cloudAgent()} selected={false} />)
    for (const [status, words] of [
      ['working', 'working'],
      ['blocked', 'blocked'],
      ['completed', 'completed'],
      ['failed', 'failed'],
    ] as const) {
      rerender(
        <AgentCard
          agent={cloudAgent({
            cloud: { status, url: null, tags: [], updatedAt: '2026-12-03T09:59:00Z' },
          })}
          selected={false}
        />,
      )
      expect(screen.getByRole('button')).toHaveTextContent(words)
    }
  })

  it('says a launch no roster lists has an unknown status and model, never idle or done', () => {
    render(
      <AgentCard
        agent={cloudAgent({
          model: null,
          cloud: { status: null, url: null, tags: [], updatedAt: null },
        })}
        selected={false}
      />,
    )
    const card = screen.getByRole('button', { name: /Lorem director/ })
    expect(card).toHaveTextContent(/\$— unknown/)
    expect(card).not.toHaveTextContent(/idle|done|needs you|no model/)
    expect(card).not.toHaveClass('agent-card-glow')
    expect(card.querySelector('[data-slot="dot"]')).not.toHaveClass('agent-dot-breathe')
    const model = card.querySelector('[data-slot="model-chip"]') as HTMLElement
    expect(model).toHaveTextContent('model unknown')
    expect(model).toHaveClass('border-dashed')
    expect(screen.queryByRole('meter')).not.toBeInTheDocument()
  })
})
