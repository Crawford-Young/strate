// The live view over cloud sessions (#178): a cloud tab per roster root, its tree on the canvas,
// and a read-only console of roster facts (no transcript, cost or context).
import { act, fireEvent, render, screen, within } from '@testing-library/react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { resetGroups } from '../tests/resizable-mock'
import { resetFlow } from '../tests/xyflow-mock'
import {
  agentTranscript,
  liveGraph,
  needsYou,
  onStoreChanged,
  openCloudSession,
  status,
  tabs,
  type CloudAgent,
  type GraphAgent,
  type LiveGraph,
  type Tab,
} from './api'
import { App } from './App'

vi.mock('./api', () => ({
  agentTranscript: vi.fn(),
  listing: vi.fn(() => Promise.resolve('read')),
  status: vi.fn(),
  tabs: vi.fn(),
  liveGraph: vi.fn(),
  needsYou: vi.fn(),
  notices: vi.fn(() => Promise.resolve([])),
  onStoreChanged: vi.fn(),
  openCloudSession: vi.fn(),
  auditRefresh: vi.fn(),
  auditRollup: vi.fn(),
}))

vi.mock('./elk', async () => {
  const { default: ELK } = await import('elkjs/lib/elk.bundled.js')
  const elk = new ELK()
  return { elk: () => elk }
})

vi.mock('@xyflow/react', async (importOriginal) => ({
  ...(await importOriginal<typeof import('@xyflow/react')>()),
  ...(await import('../tests/xyflow-mock')),
}))

vi.mock('@crawfordyoung/ui', async (importOriginal) => ({
  ...(await importOriginal<typeof import('@crawfordyoung/ui')>()),
  ...(await import('../tests/resizable-mock')),
}))

const MIN = 60_000
const WRITTEN = Date.parse('2026-12-03T10:00:00Z')

const director: Tab = {
  id: -1,
  name: 'Lorem director',
  fallback: false,
  costUsd: null,
  unpriced: 0,
  state: 'needs_you',
  needsYou: 1,
  sessionId: 'session_lorem1',
  live: true,
  startedAt: '2026-12-03T09:59:00Z',
  director: null,
  pid: null,
  startedAtMs: null,
  kind: null,
  bgId: null,
  cloud: true,
}

const info = (status: CloudAgent['status'], url: string | null): CloudAgent => ({
  status,
  url,
  tags: [],
  updatedAt: '2026-12-03T09:50:00Z',
})

function cloudAgent(over: Partial<GraphAgent> & Pick<GraphAgent, 'id' | 'cloud'>): GraphAgent {
  return {
    agentId: null,
    kind: 'orchestrator',
    name: null,
    agentType: null,
    description: null,
    model: null,
    state: 'working',
    costUsd: null,
    contextTokens: null,
    contextPct: null,
    parent: null,
    sessionId: `session_lorem${-over.id}`,
    role: null,
    lane: 'cloud',
    charge: null,
    chargeKey: null,
    chargeSource: 'unlinked',
    links: [],
    cwd: null,
    gitBranch: null,
    ...over,
  }
}

const root = cloudAgent({
  id: -1,
  name: 'Lorem director',
  model: 'claude-opus-5-5',
  cloud: info('working', 'https://claude.ai/code/session_lorem1'),
})
const child = cloudAgent({
  id: -2,
  name: 'Ipsum repo director',
  parent: -1,
  state: 'needs_you',
  cloud: info('blocked', 'https://claude.ai/code/session_lorem2'),
})

const graph: LiveGraph = {
  sessionId: 'session_lorem1',
  live: true,
  sessionCostUsd: null,
  runMs: null,
  pid: null,
  startedAtMs: null,
  agents: [root, child],
  edges: [{ kind: 'directs', parent: -1, child: -2 }],
  roster: {
    source: 'lorem/ledger#7',
    writtenAt: '2026-12-03T10:00:00Z',
    writtenAtMs: WRITTEN,
    staleAtMs: WRITTEN + 30 * MIN,
    checkedAtMs: WRITTEN + MIN,
    error: null,
  },
}

let listeners: (() => void)[] = []
const storeChanged = () => listeners.forEach((listener) => listener())

beforeEach(() => {
  vi.useFakeTimers({ toFake: ['Date', 'setTimeout', 'clearTimeout'] })
  vi.setSystemTime(WRITTEN + 5 * MIN)
  resetFlow()
  localStorage.clear()
  resetGroups()
  listeners = []
  vi.mocked(status).mockReset().mockResolvedValue('live')
  vi.mocked(tabs).mockReset().mockResolvedValue([director])
  vi.mocked(liveGraph).mockReset().mockResolvedValue(graph)
  vi.mocked(needsYou).mockReset().mockResolvedValue([])
  vi.mocked(agentTranscript).mockReset()
  vi.mocked(openCloudSession).mockReset().mockResolvedValue()
  vi.mocked(onStoreChanged)
    .mockReset()
    .mockImplementation((callback) => {
      listeners.push(callback)
      return Promise.resolve(() => {})
    })
})

afterEach(() => {
  vi.useRealTimers()
})

const settle = () => act(() => vi.advanceTimersByTimeAsync(0))
/** Lets the in-process ELK layout land (it runs on timers), a millisecond at a time. */
async function drawn() {
  for (let i = 0; i < 200 && !screen.queryByTestId('node--1'); i++) {
    await act(() => vi.advanceTimersByTimeAsync(1))
  }
}
const consolePanel = () => screen.getByRole('complementary', { name: 'Console' })

describe('a cloud tab', () => {
  it('is marked cloud in the strip and carries no $', async () => {
    render(<App />)
    await settle()
    const tab = screen.getByRole('tab', { name: /Lorem director/ })
    expect(tab).toHaveTextContent('(cloud)')
    expect(tab).toHaveTextContent('$—')
  })

  it('draws each session under its parent with lane, status and model', async () => {
    render(<App />)
    await drawn()
    const top = screen.getByRole('button', { name: /Lorem director/ })
    const under = screen.getByRole('button', { name: /Ipsum repo director/ })
    const y = (id: number) => Number(screen.getByTestId(`node-${id}`).dataset.y)
    expect(y(-1)).toBeLessThan(y(-2))
    expect(screen.getByTestId('edge--1--2')).toBeInTheDocument()
    expect(top).toHaveTextContent('cloud')
    expect(top).toHaveTextContent('working')
    expect(top).toHaveTextContent('claude-opus-5-5')
    expect(under).toHaveTextContent('blocked')
    expect(under).toHaveTextContent('no model')
  })

  it('says how old the roster is over the canvas, never a run time or $', async () => {
    render(<App />)
    await settle()
    expect(screen.getByText('cloud · roster written 5m ago · 1 needs you')).toBeInTheDocument()
    await act(() => vi.advanceTimersByTimeAsync(25 * MIN))
    expect(
      screen.getByText('cloud · roster written 30m ago · stale · 1 needs you'),
    ).toBeInTheDocument()
  })
})

describe("a cloud agent's console", () => {
  it('shows roster facts and the claude.ai link, and reads no transcript', async () => {
    render(<App />)
    await drawn()
    fireEvent.click(screen.getByRole('button', { name: /Ipsum repo director/ }))
    await settle()
    const panel = consolePanel()
    expect(within(panel).getByRole('heading', { name: 'Ipsum repo director' })).toBeVisible()
    expect(within(panel).getByRole('region', { name: 'Ipsum repo director' })).toHaveTextContent(
      /Statusblocked/,
    )
    expect(within(panel).getByText('written 5m ago')).toBeInTheDocument()
    fireEvent.click(within(panel).getByRole('button', { name: 'Open in claude.ai' }))
    expect(openCloudSession).toHaveBeenCalledWith('https://claude.ai/code/session_lorem2')
    expect(agentTranscript).not.toHaveBeenCalled()
  })

  it('says the session is no longer shown once it is no longer drawn', async () => {
    render(<App />)
    await drawn()
    fireEvent.click(screen.getByRole('button', { name: /Ipsum repo director/ }))
    await settle()
    vi.mocked(liveGraph).mockResolvedValue({ ...graph, agents: [root], edges: [] })
    act(() => storeChanged())
    await settle()
    expect(
      within(consolePanel()).getByText('This cloud session is no longer shown here.'),
    ).toBeInTheDocument()
    expect(agentTranscript).not.toHaveBeenCalled()
  })
})

describe('a cloud session launched from a local tab (#113)', () => {
  // The core's id range for a launch: below every roster id.
  const LAUNCHED = -(2 ** 40) - 1
  const lead = cloudAgent({ id: 7, name: 'Local lead', lane: 'interactive', cloud: null })
  const launch = cloudAgent({
    id: LAUNCHED,
    name: 'Lorem task',
    parent: 7,
    state: 'idle',
    cloud: {
      status: null,
      url: 'https://claude.ai/code/session_lorem9',
      tags: [],
      updatedAt: null,
    },
  })
  const local: LiveGraph = {
    ...graph,
    sessionId: 'local',
    agents: [lead, launch],
    edges: [{ kind: 'directs', parent: 7, child: LAUNCHED }],
    roster: null,
  }

  async function openLaunch() {
    vi.mocked(tabs).mockResolvedValue([
      {
        ...director,
        id: 7,
        name: 'Local lead',
        state: 'working',
        needsYou: 0,
        sessionId: 'local',
        cloud: false,
      },
    ])
    vi.mocked(liveGraph).mockResolvedValue(local)
    render(<App />)
    const id = `node-${LAUNCHED}`
    for (let i = 0; i < 200 && !screen.queryByTestId(id); i++)
      await act(() => vi.advanceTimersByTimeAsync(1))
    fireEvent.click(screen.getByRole('button', { name: /Lorem task/ }))
    await settle()
  }

  it('hangs under its launcher, reads as unknown and opens on claude.ai', async () => {
    await openLaunch()
    expect(screen.getByTestId(`edge-7-${LAUNCHED}`)).toBeInTheDocument()
    expect(screen.getByRole('button', { name: /Lorem task/ })).toHaveTextContent('unknown')
    expect(screen.getByRole('tab', { name: /Local lead/ })).not.toHaveTextContent('needs you')
    const panel = consolePanel()
    expect(panel).toHaveTextContent(
      'Started by an agent on this tab; its state is only on claude.ai.',
    )
    fireEvent.click(within(panel).getByRole('button', { name: 'Open in claude.ai' }))
    expect(openCloudSession).toHaveBeenCalledWith('https://claude.ai/code/session_lorem9')
    expect(agentTranscript).not.toHaveBeenCalled()
  })

  it('says it is no longer shown once it is no longer drawn, and blames no roster', async () => {
    await openLaunch()
    vi.mocked(liveGraph).mockResolvedValue({ ...local, agents: [lead], edges: [] })
    act(() => storeChanged())
    await settle()
    const panel = consolePanel()
    expect(within(panel).getByText('This cloud session is no longer shown here.')).toBeVisible()
    expect(panel).not.toHaveTextContent(/roster/)
    expect(agentTranscript).not.toHaveBeenCalled()
  })
})
