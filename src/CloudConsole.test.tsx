import { act, fireEvent, render, screen, within } from '@testing-library/react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { openCloudSession, type CloudAgent, type CloudRoster, type GraphAgent } from './api'
import { CloudConsole } from './CloudConsole'

vi.mock('./api', () => ({ openCloudSession: vi.fn() }))

const openMock = vi.mocked(openCloudSession)

const MIN = 60_000
const WRITTEN = Date.parse('2026-12-03T10:00:00Z')

const info = (over: Partial<CloudAgent> = {}): CloudAgent => ({
  status: 'blocked',
  url: 'https://claude.ai/code/session_lorem2',
  tags: ['lorem', 'ipsum'],
  updatedAt: '2026-12-03T09:50:00Z',
  ...over,
})

const agent = (over: Partial<GraphAgent> = {}): GraphAgent => ({
  id: -2,
  agentId: null,
  kind: 'orchestrator',
  name: 'director_repo_lorem',
  agentType: null,
  description: null,
  model: 'claude-opus-5-5',
  state: 'needs_you',
  costUsd: null,
  contextTokens: null,
  contextPct: null,
  parent: -1,
  sessionId: 'session_lorem2',
  role: 'director',
  lane: 'cloud',
  charge: null,
  chargeKey: null,
  chargeSource: 'unlinked',
  links: [],
  cwd: null,
  gitBranch: null,
  cloud: info(),
  ...over,
})

const roster = (over: Partial<CloudRoster> = {}): CloudRoster => ({
  source: 'lorem/ledger#7',
  writtenAt: '2026-12-03T10:00:00Z',
  writtenAtMs: WRITTEN,
  staleAtMs: WRITTEN + 30 * MIN,
  checkedAtMs: WRITTEN + MIN,
  error: null,
  ...over,
})

/** The value cell of the row whose term is `term`. */
function row(term: string): HTMLElement {
  const dt = screen.getByText(term, { selector: 'dt' })
  return dt.nextElementSibling as HTMLElement
}

beforeEach(() => {
  vi.useFakeTimers({ toFake: ['Date', 'setTimeout', 'clearTimeout'] })
  vi.setSystemTime(WRITTEN + 5 * MIN)
  openMock.mockReset()
})

afterEach(() => {
  vi.useRealTimers()
})

describe('CloudConsole', () => {
  it('shows the title, status, model, tags and when the roster last saw it change', () => {
    render(<CloudConsole agent={agent()} cloud={info()} roster={roster()} labelledBy="h" />)
    const region = screen.getByRole('region')
    expect(region).toHaveAttribute('aria-labelledby', 'h')
    expect(row('Title')).toHaveTextContent('director_repo_lorem')
    expect(row('Status')).toHaveTextContent('blocked')
    expect(row('Model')).toHaveTextContent('claude-opus-5-5')
    expect(row('Tags')).toHaveTextContent('lorem, ipsum')
    const updated = within(row('Updated')).getByText(/\d\d:\d\d:\d\d/)
    expect(updated.tagName).toBe('TIME')
    expect(updated).toHaveAttribute('dateTime', '2026-12-03T09:50:00Z')
  })

  it('sets its times in tabular mono figures', () => {
    render(<CloudConsole agent={agent()} cloud={info()} roster={roster()} labelledBy="h" />)
    expect(within(row('Updated')).getByText(/\d\d:\d\d:\d\d/)).toHaveClass(
      'font-mono',
      'tabular-nums',
    )
    expect(within(row('Roster')).getByText('written 5m ago')).toHaveClass(
      'font-mono',
      'tabular-nums',
    )
  })

  it('scrolls from the keyboard, ringed inside its own box', () => {
    render(<CloudConsole agent={agent()} cloud={info()} roster={roster()} labelledBy="h" />)
    const region = screen.getByRole('region')
    expect(region).toHaveAttribute('tabIndex', '0')
    expect(region).toHaveClass('relative', 'focus-visible:ring-2', 'focus-visible:ring-inset')
  })

  it('says cost, context and transcript are unknown, never 0', () => {
    render(<CloudConsole agent={agent()} cloud={info()} roster={roster()} labelledBy="h" />)
    expect(row('Cost')).toHaveTextContent('unknown')
    expect(row('Context')).toHaveTextContent('unknown')
    expect(row('Transcript')).toHaveTextContent(/unknown/)
    expect(screen.getByRole('region')).not.toHaveTextContent(/\$0|0%/)
  })

  it('reads an unnamed model, no tags and an unnamed session as such', () => {
    render(
      <CloudConsole
        agent={agent({ model: null, name: null })}
        cloud={info({ tags: [] })}
        roster={roster()}
        labelledBy="h"
      />,
    )
    expect(row('Model')).toHaveTextContent('unknown')
    expect(row('Tags')).toHaveTextContent('none')
    expect(row('Title')).toHaveTextContent('untitled')
  })

  it('ages the roster as the minutes pass, and marks it stale from its stale time', () => {
    render(<CloudConsole agent={agent()} cloud={info()} roster={roster()} labelledBy="h" />)
    expect(row('Roster')).toHaveTextContent('written 5m ago')
    expect(within(row('Roster')).queryByText('stale')).toBeNull()
    act(() => vi.advanceTimersByTime(25 * MIN))
    expect(row('Roster')).toHaveTextContent('written 30m ago')
    expect(within(row('Roster')).getByText('stale')).toBeInTheDocument()
  })

  it('says why the last roster read failed, and that none was read yet', () => {
    const { rerender } = render(
      <CloudConsole
        agent={agent()}
        cloud={info()}
        roster={roster({ error: 'gh: lorem down' })}
        labelledBy="h"
      />,
    )
    // The library's Alert, as the Audit's errors are.
    expect(screen.getByRole('alert')).toHaveTextContent('Last roster read failed: gh: lorem down')
    rerender(
      <CloudConsole
        agent={agent()}
        cloud={info()}
        roster={roster({ writtenAt: null, writtenAtMs: null, staleAtMs: null })}
        labelledBy="h"
      />,
    )
    expect(row('Roster')).toHaveTextContent('not read yet')
    rerender(<CloudConsole agent={agent()} cloud={info()} roster={null} labelledBy="h" />)
    expect(row('Roster')).toHaveTextContent('not read yet')
    expect(screen.queryByText(/Last roster read failed/)).toBeNull()
  })

  it('opens the session on claude.ai, and offers no link without a url', async () => {
    openMock.mockResolvedValueOnce()
    const { rerender } = render(
      <CloudConsole agent={agent()} cloud={info()} roster={roster()} labelledBy="h" />,
    )
    const open = screen.getByRole('button', { name: 'Open in claude.ai' })
    await act(async () => fireEvent.click(open))
    expect(openMock).toHaveBeenCalledWith('https://claude.ai/code/session_lorem2')
    expect(screen.queryByRole('alert')).toBeNull()

    rerender(
      <CloudConsole agent={agent()} cloud={info({ url: null })} roster={roster()} labelledBy="h" />,
    )
    expect(screen.queryByRole('button', { name: 'Open in claude.ai' })).toBeNull()
    expect(row('Link')).toHaveTextContent('none in the roster')
  })

  it('says so when the link fails to open', async () => {
    openMock.mockRejectedValueOnce(new Error('denied'))
    render(<CloudConsole agent={agent()} cloud={info()} roster={roster()} labelledBy="h" />)
    await act(async () =>
      fireEvent.click(screen.getByRole('button', { name: 'Open in claude.ai' })),
    )
    expect(screen.getByRole('alert')).toHaveTextContent("Couldn't open the link: Error: denied")
  })

  it('has no control over the session: the link is its only button', () => {
    render(<CloudConsole agent={agent()} cloud={info()} roster={roster()} labelledBy="h" />)
    expect(screen.getAllByRole('button')).toHaveLength(1)
  })
})

describe('CloudConsole for a launch no roster lists', () => {
  const launched = (url: string | null = 'https://claude.ai/code/session_lorem2') => (
    <CloudConsole
      agent={agent({ name: 'Lorem ipsum', model: null, state: 'idle' })}
      cloud={info({ status: null, url, tags: [], updatedAt: null })}
      // Another session of the same graph may be listed, and its last read may have failed.
      roster={roster({ error: 'gh: lorem down' })}
      labelledBy="h"
    />
  )

  it('says what is unknown and where the session came from, and nothing of the roster', () => {
    render(launched())
    expect(row('Title')).toHaveTextContent('Lorem ipsum')
    for (const term of ['Status', 'Model', 'Cost', 'Context'])
      expect(row(term)).toHaveTextContent(/^unknown$/)
    expect(row('Transcript')).toHaveTextContent('unknown: it stays on claude.ai')
    const region = screen.getByRole('region')
    expect(region).toHaveTextContent(
      'Started by an agent on this tab; its state is only on claude.ai.',
    )
    for (const term of ['Tags', 'Updated', 'Roster', 'Link'])
      expect(screen.queryByText(term, { selector: 'dt' })).toBeNull()
    expect(region).not.toHaveTextContent(/roster|idle|done|needs you|—|\$0|0%/i)
    expect(screen.queryByRole('alert')).toBeNull()
  })

  it('opens its page, or says its launch gave no link', async () => {
    openMock.mockResolvedValueOnce()
    const { rerender } = render(launched())
    await act(async () =>
      fireEvent.click(screen.getByRole('button', { name: 'Open in claude.ai' })),
    )
    expect(openMock).toHaveBeenCalledWith('https://claude.ai/code/session_lorem2')
    rerender(launched(null))
    expect(screen.queryByRole('button')).toBeNull()
    expect(row('Link')).toHaveTextContent('none in the launch output')
  })

  it('does not say a listed session was started from here', () => {
    render(<CloudConsole agent={agent()} cloud={info()} roster={roster()} labelledBy="h" />)
    expect(screen.queryByText(/Started by an agent on this tab/)).toBeNull()
  })
})
