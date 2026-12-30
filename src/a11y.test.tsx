// One axe run per surface (#118), each inside its real landmark with its real children. The mocks
// stand in only for what happy-dom cannot do: the store, layout measurement (React Flow, the
// resizable panels) and the ELK worker. happy-dom computes no styles and axe skips page-level rules
// below the document, so contrast and landmark coverage belong to a browser sweep.
import { act, cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/react'
import { axe } from 'jest-axe'
import { beforeEach, describe, expect, it, vi } from 'vitest'
import { audit, headline, node, slice } from '../tests/audit-fixtures'
import { agentRow, performance } from '../tests/performance-fixtures'
import { resetGroups } from '../tests/resizable-mock'
import { searchResult } from '../tests/search-fixtures'
import { resetFlow } from '../tests/xyflow-mock'
import {
  agentTranscript,
  auditPerformance,
  auditRollup,
  auditTimeline,
  listing,
  liveGraph,
  needsYou,
  onStoreChanged,
  search,
  status,
  tabs,
  type GraphAgent,
  type LiveGraph,
  type Tab,
  type TranscriptEntry,
} from './api'
import { App } from './App'
import { AuditView } from './AuditView'
import { LiveShell } from './LiveShell'

vi.mock('./api', () => ({
  agentTranscript: vi.fn(),
  auditPerformance: vi.fn(),
  auditRefresh: vi.fn(),
  auditRollup: vi.fn(),
  auditTimeline: vi.fn(),
  liveGraph: vi.fn(),
  needsYou: vi.fn(),
  notices: vi.fn(() => Promise.resolve([])),
  onStoreChanged: vi.fn(),
  openCloudSession: vi.fn(),
  search: vi.fn(),
  listing: vi.fn(() => Promise.resolve('read')),
  status: vi.fn(),
  tabs: vi.fn(),
  writeExport: vi.fn(),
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

/** The ids of the rules `element` breaks, with the elements that break them. */
async function violations(element: Element) {
  const results = await axe(element)
  // A run that matched no rule would pass on anything.
  expect(results.passes.length).toBeGreaterThan(0)
  return results.violations.map((v) => `${v.id}: ${v.nodes.map((n) => n.html).join(' | ')}`)
}

const makeTab = (over: Partial<Tab> & Pick<Tab, 'id' | 'name'>): Tab => ({
  fallback: false,
  costUsd: 3.1,
  unpriced: 0,
  state: 'working',
  needsYou: 0,
  sessionId: `s-${over.id}`,
  live: true,
  startedAt: '2026-10-12T10:00:00Z',
  director: null,
  pid: null,
  startedAtMs: null,
  kind: null,
  bgId: null,
  cloud: false,
  ...over,
})

const agent = (over: Partial<GraphAgent> & Pick<GraphAgent, 'id'>): GraphAgent => ({
  agentId: `a-${over.id}`,
  kind: 'subagent',
  name: `agent-${over.id}`,
  agentType: null,
  description: null,
  model: 'claude-opus-5-5',
  state: 'working',
  costUsd: 0.12,
  contextTokens: null,
  contextPct: 41.6,
  parent: null,
  sessionId: 's-2',
  role: null,
  lane: 'subagent',
  charge: null,
  chargeKey: null,
  chargeSource: 'unlinked',
  links: [],
  cwd: '/work/demo-app',
  gitBranch: 'main',
  cloud: null,
  ...over,
})

const graph: LiveGraph = {
  sessionId: 's-2',
  live: true,
  sessionCostUsd: 0.42,
  pid: 4242,
  startedAtMs: 1_700_000_000_000,
  roster: {
    source: 'acme/web#1',
    writtenAt: '2026-10-12T10:00:00Z',
    writtenAtMs: 1_700_000_000_000,
    staleAtMs: 1_700_000_000_000,
    checkedAtMs: 1_700_000_000_000,
    error: 'lorem',
  },
  runMs: 60_000,
  agents: [
    agent({ id: 9, kind: 'orchestrator', agentId: null, links: [8, 9], name: 'lead' }),
    agent({ id: 11, parent: 9, state: 'needs_you', name: 'builder' }),
    agent({
      id: 12,
      parent: 9,
      name: 'remote',
      lane: 'cloud',
      cloud: {
        status: 'blocked',
        url: 'https://claude.ai/code/session_x',
        tags: ['lorem'],
        updatedAt: '2026-10-12T10:00:00Z',
      },
    }),
    agent({
      id: -13,
      parent: 9,
      name: 'launched',
      lane: 'cloud',
      model: null,
      state: 'idle',
      cloud: {
        status: null,
        url: 'https://claude.ai/code/session_y',
        tags: [],
        updatedAt: null,
      },
    }),
  ],
  edges: [{ kind: 'dispatch', parent: 9, child: 11 }],
}

const call = { kind: 'tool_call', name: 'Bash', resultAt: null, resultTruncated: false } as const

/** One of every entry the console draws. */
const entries: TranscriptEntry[] = [
  { key: '1', timestamp: '2026-10-12T10:00:00Z', kind: 'user', text: 'lorem', sender: 'lead' },
  { key: '2', timestamp: null, kind: 'text', text: 'ipsum' },
  { key: '3', timestamp: null, kind: 'thinking', text: 'dolor' },
  {
    ...call,
    key: '4',
    timestamp: null,
    id: 't1',
    args: 'Bash(echo sit)',
    status: 'success',
    result: 'sit\namet',
    todos: null,
  },
  {
    ...call,
    key: '5',
    timestamp: null,
    id: 't2',
    args: 'Bash(false)',
    status: 'error',
    result: 'amet',
    todos: null,
  },
  {
    ...call,
    key: '6',
    timestamp: null,
    id: 't3',
    name: 'TodoWrite',
    args: 'TodoWrite(2)',
    status: 'success',
    result: null,
    todos: [
      { content: 'lorem', status: 'completed' },
      { content: 'ipsum', status: 'in_progress' },
    ],
  },
]

const tree = audit(
  [
    node('repo', 'acme/web', { costUsd: 6.5, unpriced: 1, byDay: [slice('2026-10-12', 6.5)] }, [
      node('issue', '11', { costUsd: 4 }, [], { label: '#11 Fix', github: true }),
    ]),
  ],
  {
    repos: ['acme/web'],
    headline: headline({ issuesClosed: 3 }),
    githubErrors: [{ repo: 'acme/web', error: 'lorem' }],
  },
)

// The browser's own rule, which happy-dom lacks: without it axe reads a hidden tab as shown.
const hiddenRule = document.createElement('style')
hiddenRule.textContent = '[hidden]{display:none}'

beforeEach(() => {
  document.head.append(hiddenRule)
  localStorage.clear()
  resetGroups()
  resetFlow()
  vi.mocked(onStoreChanged).mockResolvedValue(() => {})
  vi.mocked(status).mockResolvedValue('live')
  vi.mocked(tabs).mockResolvedValue([
    makeTab({ id: 2, name: 'lead', state: 'needs_you', needsYou: 1 }),
    makeTab({ id: 3, name: '/work/app@main', fallback: true }),
    makeTab({ id: 4, name: 'remote', cloud: true }),
  ])
  vi.mocked(liveGraph).mockResolvedValue(graph)
  vi.mocked(needsYou).mockResolvedValue([
    {
      source: 'registry',
      sessionId: 's-2',
      agentId: null,
      waitingFor: 'permission prompt',
      sinceMs: 1_700_000_000_000,
      tab: 2,
      bgId: 'bg-1',
    },
  ])
  vi.mocked(agentTranscript).mockResolvedValue({ entries, updates: [], cursor: 6 })
  vi.mocked(auditRollup).mockResolvedValue(tree)
  vi.mocked(auditPerformance).mockResolvedValue(
    performance({ agents: [agentRow({ dispatches: 4, completed: 4, costUsd: 2 })] }),
  )
  vi.mocked(auditTimeline).mockResolvedValue([
    {
      day: '2026-10-12',
      spans: [{ startMs: 0, endMs: 3_600_000, kind: 'active' }],
      marks: [{ atMs: 0, label: '#11 closed' }],
    },
  ])
})

async function showLive() {
  render(<LiveShell hidden={false} auditButtonRef={{ current: null }} onOpenAudit={() => {}} />)
  await screen.findByRole('button', { name: /builder/ })
  // ELK and the store both settle before the run.
  await act(() => new Promise<void>((r) => setTimeout(r, 0)))
}

/** Opens the console on the node named `name`. */
async function openNode(name: RegExp) {
  fireEvent.click(screen.getByRole('button', { name }))
  return screen.findByRole('complementary', { name: 'Console' })
}

describe('LiveShell', () => {
  it('has no violations with the console closed', async () => {
    await showLive()
    expect(await violations(document.body)).toEqual([])
  })

  it('has no violations with the needs-you list open', async () => {
    await showLive()
    fireEvent.click(screen.getByRole('button', { name: /^1 needs you$/ }))
    await screen.findByRole('dialog', { name: 'Waiting on you' })
    expect(await violations(document.body)).toEqual([])
  })

  it('has no violations with no live session', async () => {
    vi.mocked(tabs).mockResolvedValue([])
    render(<LiveShell hidden={false} auditButtonRef={{ current: null }} onOpenAudit={() => {}} />)
    await screen.findByText('No live sessions.')
    expect(await violations(document.body)).toEqual([])
  })

  it.each([
    ['waiting', 'Waiting for the list of running sessions…'],
    ['failing', "Can't tell which sessions are live."],
  ] as const)('has no violations with the list of sessions %s', async (state, message) => {
    vi.mocked(listing).mockResolvedValueOnce(state)
    vi.mocked(tabs).mockResolvedValue([])
    render(<LiveShell hidden={false} auditButtonRef={{ current: null }} onOpenAudit={() => {}} />)
    await screen.findByText(message)
    expect(await violations(document.body)).toEqual([])
  })
})

describe('Canvas', () => {
  it('has no violations in the main landmark', async () => {
    await showLive()
    const main = screen.getByRole('main')
    expect(within(main).getByRole('button', { name: /builder/ })).toBeInTheDocument()
    expect(await violations(main)).toEqual([])
  })
})

describe('Console', () => {
  it('has no violations with a transcript of every entry kind', async () => {
    await showLive()
    const panel = await openNode(/lead/)
    await within(panel).findByRole('list', { name: 'Agent transcript' })
    expect(within(panel).getByRole('combobox', { name: 'Chain link' })).toBeInTheDocument()
    expect(await violations(panel)).toEqual([])
  })

  it('has no violations on a cloud session', async () => {
    await showLive()
    const panel = await openNode(/remote/)
    within(panel).getByRole('button', { name: 'Open in claude.ai' })
    expect(await violations(panel)).toEqual([])
  })

  it('has no violations on a cloud launch no roster lists', async () => {
    await showLive()
    const panel = await openNode(/launched/)
    within(panel).getByText(/Started by an agent on this tab/)
    expect(await violations(panel)).toEqual([])
  })

  it('has no violations with no records yet, or a failed read', async () => {
    vi.mocked(agentTranscript).mockResolvedValue({ entries: [], updates: [], cursor: null })
    await showLive()
    const empty = await openNode(/builder/)
    await within(empty).findByText('No transcript records yet.')
    expect(await violations(empty)).toEqual([])
    cleanup()
    localStorage.clear()
    vi.mocked(agentTranscript).mockRejectedValue('lorem')
    await showLive()
    const failed = await openNode(/builder/)
    await within(failed).findByRole('alert')
    expect(await violations(failed)).toEqual([])
  })
})

describe('Search', () => {
  const openPalette = async () => {
    render(<App />)
    await screen.findByRole('button', { name: /builder/ })
    fireEvent.keyDown(document.body, { key: 'k', ctrlKey: true })
    return screen.findByRole('combobox', { name: 'Search agents' })
  }
  const type = (input: HTMLElement) => fireEvent.change(input, { target: { value: 'lorem' } })

  it('has no violations blank, with matches, with none, or on a failed read', async () => {
    const input = await openPalette()
    // Not the body: Radix's focus guards around the dialog are aria-hidden and focusable by design.
    const dialog = screen.getByRole('dialog')
    expect(await violations(dialog)).toEqual([])
    vi.mocked(search).mockResolvedValue([
      searchResult({ id: 40 }),
      searchResult({ id: 41, kind: 'orchestrator', links: [39, 41] }),
    ])
    type(input)
    await screen.findByText('2 matches')
    expect(await violations(dialog)).toEqual([])
    vi.mocked(search).mockResolvedValue([])
    fireEvent.change(input, { target: { value: 'ipsum' } })
    await screen.findByText('No matches')
    expect(await violations(dialog)).toEqual([])
    vi.mocked(search).mockRejectedValue('lorem')
    fireEvent.change(input, { target: { value: 'dolor' } })
    await screen.findByRole('alert')
    expect(await violations(dialog)).toEqual([])
  })

  it('has no violations in the history console', async () => {
    vi.mocked(search).mockResolvedValue([searchResult({ id: 41, links: [39, 41] })])
    type(await openPalette())
    fireEvent.click(await screen.findByRole('option', { name: /lorem-41/ }))
    const panel = await screen.findByRole('complementary', { name: 'Console' })
    await within(panel).findByRole('list', { name: 'Agent transcript' })
    expect(within(panel).getByText('History')).toBeInTheDocument()
    expect(await violations(panel)).toEqual([])
  })
})

describe('AuditView', () => {
  async function showAudit() {
    render(<AuditView hidden={false} onBack={() => {}} />)
    const breakdown = await screen.findByRole('region', { name: 'Breakdown' })
    await waitFor(() => expect(screen.getByRole('main')).toHaveAttribute('aria-busy', 'false'))
    await act(() => new Promise<void>((r) => setTimeout(r, 0)))
    return breakdown
  }

  it('has no violations on Spend with a row detail open', async () => {
    const breakdown = await showAudit()
    fireEvent.click(within(breakdown).getByRole('button', { name: 'acme/web' }))
    await screen.findByRole('button', { name: /close/i })
    await act(() => new Promise<void>((r) => setTimeout(r, 0)))
    expect(screen.getByRole('region', { name: 'Per day' })).toBeVisible()
    expect(within(breakdown).getByRole('row', { name: /acme\/web/ })).toBeVisible()
    expect(await violations(document.body)).toEqual([])
  })

  it('has no violations on Performance', async () => {
    const breakdown = await showAudit()
    fireEvent.mouseDown(screen.getByRole('tab', { name: 'Performance' }), { button: 0 })
    const tab = within(screen.getByRole('tabpanel', { name: 'Performance' }))
    expect(tab.getByRole('heading', { name: 'Outcome' })).toBeVisible()
    expect(tab.getByRole('heading', { name: 'Waste & rework' })).toBeVisible()
    // The Spend tab stays mounted; the rule above is what keeps it out of the run.
    const spend = breakdown.closest('[role="tabpanel"]') as HTMLElement
    expect(getComputedStyle(spend).display).toBe('none')
    expect(await violations(document.body)).toEqual([])
  })

  it('has no violations with the repo filter and the custom range open', async () => {
    await showAudit()
    fireEvent.click(screen.getByRole('radio', { name: 'Custom' }))
    fireEvent.click(screen.getByRole('button', { name: /^Repos/ }))
    const repos = await screen.findByRole('group', { name: 'Repos' })
    await act(() => new Promise<void>((r) => setTimeout(r, 0)))
    expect(within(repos).getByRole('button', { name: 'acme/web' })).toBeVisible()
    expect(await violations(document.body)).toEqual([])
  })
})
