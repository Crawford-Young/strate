import { Tabs, TabsList } from '@crawfordyoung/ui'
import { render, screen } from '@testing-library/react'
import { describe, expect, it } from 'vitest'
import type { Tab } from './api'
import { OrchestratorTab } from './OrchestratorTab'

const tab: Tab = {
  id: 1,
  name: 'ticket-acme-12',
  fallback: false,
  costUsd: 1.5,
  unpriced: 0,
  state: 'working',
  needsYou: 0,
  sessionId: 's-1',
  live: true,
  startedAt: null,
  director: null,
  pid: null,
  startedAtMs: null,
  kind: null,
  bgId: null,
  cloud: false,
}

function renderTab(overrides: Partial<Tab>) {
  render(
    <Tabs value="1">
      <TabsList>
        <OrchestratorTab tab={{ ...tab, ...overrides }} />
      </TabsList>
    </Tabs>,
  )
  return screen.getByRole('tab')
}

const LONG = `very-long-${'lorem-ipsum-'.repeat(20)}`
const HOSTILE = 'abc \u2069\u2029\u202Edef'

// happy-dom has no layout or bidi, so these pin the markup that does the work; the live check in
// WebKit covers the pixels (#274).
describe.each([
  ['named', false],
  ['fallback', true],
])('a %s tab', (_, fallback) => {
  // A box of its own, not only <bdi>: a stray U+2069 or U+2029 in a name escapes an inline isolate.
  it('puts the name alone in an isolated, truncating block', () => {
    const name = renderTab({ name: HOSTILE, fallback }).querySelector('bdi')
    expect(name?.textContent).toBe(HOSTILE)
    expect(name).toHaveClass('block', 'max-w-[32ch]', 'truncate')
  })

  it('keeps the full name in the tooltip, on its own first line', () => {
    const title = renderTab({ name: LONG, fallback }).querySelector('[title]')
    expect(title?.getAttribute('title')?.split('\n')[0]).toBe(LONG)
    expect(title).toContainElement(screen.getByText(LONG))
  })
})

describe('the tooltip', () => {
  // `fallback` is a tab with no charge, whether you named it or its cwd and branch did.
  it.each(['my-own-name', '/work/app @ main'])('says %s is unlinked, not unnamed', (name) => {
    const tab = renderTab({ name, fallback: true })
    expect(tab.querySelector('[title]')?.getAttribute('title')).toBe(
      `${name}\nUnlinked: its orchestrator is charged to no repo, epic, issue, PR or topic`,
    )
    expect(tab).toHaveAccessibleName(expect.stringContaining(`${name} (unlinked)`))
    expect(tab).not.toHaveAccessibleName(/unnamed/)
  })

  it('is just the name otherwise', () => {
    const tab = renderTab({})
    expect(tab.querySelector('[title]')).toHaveAttribute('title', 'ticket-acme-12')
  })
})

it('keeps the cloud note outside the name, so truncation cannot cut it', () => {
  const tab = renderTab({ cloud: true })
  expect(tab.querySelector('bdi')).toHaveTextContent(/^ticket-acme-12$/)
  expect(tab).toHaveTextContent('ticket-acme-12 (cloud)')
})
