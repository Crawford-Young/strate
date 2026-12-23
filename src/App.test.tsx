import { act, cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { audit } from '../tests/audit-fixtures'
import { defaultLayoutOf, dragTo, pressHitMargin, resetGroups } from '../tests/resizable-mock'
import { fitView, resetFlow, setViewport } from '../tests/xyflow-mock'
import {
  agentTranscript,
  auditRollup,
  listing,
  liveGraph,
  needsYou,
  notices,
  onStoreChanged,
  status,
  tabs,
  type GraphAgent,
  type LiveGraph,
  type NeedsYou,
  type Tab,
  type TranscriptEntry,
  type TranscriptPage,
} from './api'
import { App } from './App'
import { PREFS_KEY } from './layout'
import { scrollBoxes, unpositioned } from '../tests/scroll-boxes'

vi.mock('./api', () => ({
  agentTranscript: vi.fn(),
  listing: vi.fn(() => Promise.resolve('read')),
  status: vi.fn(),
  tabs: vi.fn(),
  liveGraph: vi.fn(),
  needsYou: vi.fn(),
  notices: vi.fn(() => Promise.resolve([])),
  onStoreChanged: vi.fn(),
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

const statusMock = vi.mocked(status)
const listingMock = vi.mocked(listing)
const tabsMock = vi.mocked(tabs)
const liveGraphMock = vi.mocked(liveGraph)
const needsYouMock = vi.mocked(needsYou)
const onStoreChangedMock = vi.mocked(onStoreChanged)
const auditRollupMock = vi.mocked(auditRollup)
const transcriptMock = vi.mocked(agentTranscript)

function makeTab(over: Partial<Tab> & Pick<Tab, 'id' | 'name'>): Tab {
  return {
    fallback: false,
    costUsd: null,
    unpriced: 0,
    state: 'idle',
    needsYou: 0,
    sessionId: `s-${over.id}`,
    live: false,
    startedAt: null,
    director: null,
    pid: null,
    startedAtMs: null,
    kind: null,
    bgId: null,
    cloud: false,
    ...over,
  }
}

const finished = makeTab({ id: 1, name: 'docs-cleanup', costUsd: 1.5, state: 'done' })
const shell = makeTab({
  id: 2,
  name: 'strate-17',
  costUsd: 3.1,
  state: 'needs_you',
  needsYou: 2,
  live: true,
  startedAt: '2026-10-12T10:00:00Z',
})
const unnamed = makeTab({
  id: 3,
  name: '/work/app@main',
  fallback: true,
  state: 'working',
  live: true,
})

function agent(over: Partial<GraphAgent> & Pick<GraphAgent, 'id'>): GraphAgent {
  return {
    agentId: `a-${over.id}`,
    kind: 'subagent',
    name: null,
    agentType: null,
    description: null,
    model: null,
    state: 'working',
    costUsd: null,
    contextTokens: null,
    contextPct: null,
    parent: null,
    sessionId: 's-2',
    role: null,
    lane: 'subagent',
    charge: null,
    chargeKey: null,
    chargeSource: 'unlinked',
    links: [],
    cwd: null,
    gitBranch: null,
    cloud: null,
    ...over,
  }
}

const shellGraph: LiveGraph = {
  sessionId: 's-2',
  live: true,
  sessionCostUsd: 0.42,
  pid: 4242,
  startedAtMs: 1_700_000_000_000,
  roster: null,
  // As read at 11:02:30, the clock the session line test starts on.
  runMs: 62 * 60_000 + 30_000,
  agents: [
    agent({
      id: 10,
      agentId: null,
      kind: 'orchestrator',
      name: 'strate-17',
      lane: 'interactive',
      links: [10],
      cwd: '/work/demo-app',
      gitBranch: 'main',
      model: 'claude-opus-5-5',
      costUsd: 0.3,
      contextPct: 41.6,
    }),
    agent({
      id: 11,
      agentType: 'implementer',
      description: 'Build the shell',
      state: 'needs_you',
      costUsd: 0.12,
      parent: 10,
    }),
    agent({ id: 12, kind: 'teammate' }),
  ],
  edges: [{ kind: 'dispatch', parent: 10, child: 11 }],
}

const unnamedGraph: LiveGraph = {
  sessionId: 's-3',
  live: true,
  sessionCostUsd: null,
  pid: null,
  startedAtMs: null,
  roster: null,
  runMs: null,
  agents: [
    agent({
      id: 20,
      agentId: null,
      kind: 'orchestrator',
      name: 'app-main',
      sessionId: 's-3',
      lane: 'interactive',
    }),
  ],
  edges: [],
}

// Every view listens; the event reaches them all.
let listeners: (() => void)[] = []
const storeChanged = () => listeners.forEach((listener) => listener())
const unlisten = vi.fn()

function deferred<T>() {
  let resolve!: (value: T) => void
  const promise = new Promise<T>((r) => (resolve = r))
  return { promise, resolve }
}

beforeEach(() => {
  resetFlow()
  localStorage.clear()
  resetGroups()
  unlisten.mockReset()
  statusMock.mockReset().mockResolvedValue('live')
  listingMock.mockReset().mockResolvedValue('read')
  tabsMock.mockReset().mockResolvedValue([finished, shell, unnamed])
  liveGraphMock
    .mockReset()
    .mockImplementation((id) =>
      Promise.resolve(id === 2 ? shellGraph : id === 3 ? unnamedGraph : null),
    )
  needsYouMock.mockReset().mockResolvedValue([])
  listeners = []
  auditRollupMock.mockReset().mockResolvedValue(audit([]))
  transcriptMock.mockReset().mockResolvedValue({ entries: [], updates: [], cursor: null })
  onStoreChangedMock.mockReset().mockImplementation((callback) => {
    listeners.push(callback)
    return Promise.resolve(unlisten)
  })
})

afterEach(() => {
  vi.useRealTimers()
  vi.unstubAllGlobals()
})

const tab = (name: RegExp) => screen.getByRole('tab', { name })
const selectTab = (name: RegExp) => fireEvent.mouseDown(tab(name), { button: 0 })

describe('loading states', () => {
  it('shows Indexing… while the initial scan runs', async () => {
    statusMock.mockResolvedValue('indexing')
    render(<App />)
    expect(await screen.findByText('Indexing…')).toBeInTheDocument()
    expect(screen.queryByRole('img', { name: /indexing/i })).not.toBeInTheDocument()
    // The line itself is the one status; its spinner adds no second.
    expect(within(screen.getByRole('main')).getByRole('status')).toHaveTextContent('Indexing…')
  })

  it('keeps a notice on screen over both views', async () => {
    const notice = {
      id: 'hooks',
      title: 'Hooks are off.',
      place: null,
      detail: 'Port 47615 is taken.',
    }
    vi.mocked(notices).mockResolvedValueOnce([notice])
    render(<App />)
    const title = await screen.findByText('Hooks are off.')
    fireEvent.click(await screen.findByRole('button', { name: 'Open audit' }))
    await screen.findByRole('button', { name: /back/i })
    expect(title).toBeVisible()
  })

  it('titles the window strate', async () => {
    render(<App />)
    expect(screen.getByRole('heading', { level: 1, name: 'strate' })).toBeInTheDocument()
    await act(async () => {})
  })

  it('shows an empty state with no tabs', async () => {
    tabsMock.mockResolvedValue([])
    render(<App />)
    expect(await screen.findByText('No live sessions.')).toBeInTheDocument()
    expect(screen.queryByRole('tab')).not.toBeInTheDocument()
  })

  it('says it waits, not that nothing runs, until the sessions were listed', async () => {
    listingMock.mockResolvedValue('waiting')
    tabsMock.mockResolvedValue([])
    render(<App />)
    const line = await screen.findByText('Waiting for the list of running sessions…')
    expect(line).toHaveRole('status')
    expect(screen.queryByText('No live sessions.')).not.toBeInTheDocument()
  })

  it("claims nothing while the sessions can't be listed, and says none once they are", async () => {
    listingMock.mockResolvedValue('failing')
    tabsMock.mockResolvedValue([])
    render(<App />)
    expect(await screen.findByText("Can't tell which sessions are live.")).toBeInTheDocument()
    expect(screen.queryByText('No live sessions.')).not.toBeInTheDocument()
    listingMock.mockResolvedValue('read')
    act(() => storeChanged())
    expect(await screen.findByText('No live sessions.')).toBeInTheDocument()
    expect(screen.queryByText("Can't tell which sessions are live.")).not.toBeInTheDocument()
  })

  it("keeps the last known sessions while they can't be listed", async () => {
    listingMock.mockResolvedValue('failing')
    render(<App />)
    expect(await screen.findAllByRole('tab')).not.toHaveLength(0)
    expect(screen.queryByText("Can't tell which sessions are live.")).not.toBeInTheDocument()
  })

  it('reads the listing before the tabs, so none is never said of older ones', async () => {
    let answer: (state: 'read') => void = () => {}
    listingMock.mockReturnValue(new Promise((resolve) => (answer = resolve)))
    render(<App />)
    expect(tabsMock).not.toHaveBeenCalled()
    await act(async () => answer('read'))
    expect(tabsMock).toHaveBeenCalled()
  })

  it('shows the same empty state when every session has stopped', async () => {
    tabsMock.mockResolvedValue([finished])
    render(<App />)
    expect(await screen.findByText('No live sessions.')).toBeInTheDocument()
    expect(screen.queryByRole('tab')).not.toBeInTheDocument()
    expect(liveGraphMock).not.toHaveBeenCalled()
  })

  it('reports a store error as an alert', async () => {
    tabsMock.mockRejectedValue('no such table: agents')
    render(<App />)
    expect(await screen.findByRole('alert')).toHaveTextContent(
      "Couldn't read the store: no such table: agents",
    )
  })
})

describe('orchestrator tabs', () => {
  it('lists one tab per live session with its total $ and a needs-you badge', async () => {
    render(<App />)
    await screen.findByRole('tab', { name: /strate-17/ })
    expect(screen.getAllByRole('tab')).toHaveLength(2)
    expect(within(tab(/strate-17/)).getByText('$3.10')).toBeInTheDocument()
    expect(within(tab(/strate-17/)).getByText('needs you')).toBeInTheDocument()
    expect(within(tab(/app@main/)).queryByText('needs you')).not.toBeInTheDocument()
  })

  it('keeps units nested under a live director off the strip', async () => {
    tabsMock.mockResolvedValue([shell, makeTab({ id: 4, name: 'unit-a', live: true, director: 2 })])
    render(<App />)
    await screen.findByRole('tab', { name: /strate-17/ })
    expect(screen.getAllByRole('tab')).toHaveLength(1)
    expect(screen.queryByRole('tab', { name: /unit-a/ })).not.toBeInTheDocument()
  })

  it('leaves sessions that are no longer live out of the strip', async () => {
    render(<App />)
    await screen.findByRole('tab', { name: /strate-17/ })
    expect(screen.queryByRole('tab', { name: /docs-cleanup/ })).not.toBeInTheDocument()
  })

  it('labels each tab with its state', async () => {
    render(<App />)
    await screen.findByRole('tab', { name: /strate-17/ })
    expect(within(tab(/strate-17/)).getByRole('img', { name: 'needs you' })).toBeInTheDocument()
    expect(within(tab(/app@main/)).getByRole('img', { name: 'working' })).toBeInTheDocument()
  })

  it('says needs you once in the tab name', async () => {
    render(<App />)
    await screen.findByRole('tab', { name: /strate-17/ })
    expect(tab(/strate-17/)).toHaveAccessibleName('needs you strate-17 $3.10')
  })

  it('flags the tabs with no charge as unlinked', async () => {
    render(<App />)
    await screen.findByRole('tab', { name: /app@main/ })
    expect(within(tab(/app@main/)).getByTitle(/Unlinked/)).toHaveTextContent('/work/app@main')
    expect(tab(/app@main/)).toHaveAccessibleName(/\/work\/app@main \(unlinked\)/)
    expect(within(tab(/strate-17/)).queryByTitle(/Unlinked/)).not.toBeInTheDocument()
    expect(tab(/strate-17/)).not.toHaveAccessibleName(/unlinked/)
  })

  it('opens on the first live session', async () => {
    render(<App />)
    await screen.findByRole('tab', { name: /strate-17/ })
    expect(screen.getByRole('tab', { selected: true })).toHaveAccessibleName(/strate-17/)
    expect(liveGraphMock).toHaveBeenCalledWith(2)
  })

  it('opens on the first tab', async () => {
    tabsMock.mockResolvedValue([unnamed, shell])
    render(<App />)
    await screen.findByRole('tab', { name: /app@main/ })
    expect(screen.getByRole('tab', { selected: true })).toHaveAccessibleName(/app@main/)
    expect(liveGraphMock).toHaveBeenCalledWith(3)
  })

  it('switches the canvas to the picked tab', async () => {
    render(<App />)
    await screen.findByRole('button', { name: /implementer/ })
    selectTab(/app@main/)
    expect(await screen.findByRole('button', { name: /app-main/ })).toBeInTheDocument()
    expect(screen.queryByRole('button', { name: /implementer/ })).not.toBeInTheDocument()
    expect(screen.getByRole('heading', { name: '/work/app@main' })).toBeInTheDocument()
  })

  it('drops a graph that arrives after its tab was left', async () => {
    const late = deferred<LiveGraph | null>()
    liveGraphMock.mockImplementation((id) =>
      id === 2 ? late.promise : Promise.resolve(unnamedGraph),
    )
    render(<App />)
    await screen.findByRole('tab', { name: /strate-17/ })
    selectTab(/app@main/)
    await screen.findByRole('button', { name: /app-main/ })
    await act(async () => late.resolve(shellGraph))
    expect(screen.queryByRole('button', { name: /implementer/ })).not.toBeInTheDocument()
  })

  it('reports a live-graph error in the canvas', async () => {
    liveGraphMock.mockRejectedValue('database is locked')
    render(<App />)
    expect(await screen.findByRole('alert')).toHaveTextContent(
      "Couldn't read the store: database is locked",
    )
  })
})

describe('tab strip', () => {
  it('scrolls horizontally on a vertical wheel and leaves horizontal deltas alone', async () => {
    render(<App />)
    await screen.findByRole('tab', { name: /strate-17/ })
    const strip = screen.getByRole('tablist', { name: 'Orchestrators' })
    strip.scrollLeft = 10
    fireEvent.wheel(strip, { deltaY: 40 })
    expect(strip.scrollLeft).toBe(50)
    fireEvent.wheel(strip, { deltaX: 30, deltaY: 5 })
    expect(strip.scrollLeft).toBe(50)
  })

  it('scrolls the selected tab into view when it changes', async () => {
    const scrollIntoView = vi.fn(function (this: Element) {})
    Element.prototype.scrollIntoView = scrollIntoView
    render(<App />)
    await screen.findByRole('tab', { name: /strate-17/ })
    expect(scrollIntoView.mock.contexts.at(-1)).toBe(tab(/strate-17/))
    expect(scrollIntoView).toHaveBeenLastCalledWith({ block: 'nearest', inline: 'nearest' })
    selectTab(/app@main/)
    await screen.findByRole('button', { name: /app-main/ })
    expect(scrollIntoView.mock.contexts.at(-1)).toBe(tab(/app@main/))
  })
})

describe('refetching', () => {
  it('lands a slow read even when the store keeps changing, then reruns once', async () => {
    const first = deferred<Tab[]>()
    const second = deferred<Tab[]>()
    tabsMock.mockReturnValueOnce(first.promise).mockReturnValueOnce(second.promise)
    render(<App />)
    await act(async () => {})
    act(() => storeChanged())
    act(() => storeChanged())
    act(() => storeChanged())
    expect(tabsMock).toHaveBeenCalledOnce()
    await act(async () => first.resolve([shell]))
    expect(screen.getByRole('tab', { name: /strate-17/ })).toBeInTheDocument()
    expect(tabsMock).toHaveBeenCalledTimes(2)
    await act(async () => second.resolve([shell, unnamed]))
    expect(screen.getByRole('tab', { name: /app@main/ })).toBeInTheDocument()
    expect(tabsMock).toHaveBeenCalledTimes(2)
  })

  it('refetches on store-changed and keeps the picked tab', async () => {
    render(<App />)
    await screen.findByRole('tab', { name: /strate-17/ })
    selectTab(/app@main/)
    await screen.findByRole('button', { name: /app-main/ })
    tabsMock.mockResolvedValue([finished, shell, { ...unnamed, name: '/work/app@next' }])
    act(() => storeChanged())
    expect(await screen.findByRole('tab', { name: /app@next/ })).toHaveAttribute(
      'aria-selected',
      'true',
    )
    expect(liveGraphMock).toHaveBeenLastCalledWith(3)
    expect(statusMock).toHaveBeenCalledTimes(2)
  })

  it('drops the picked tab when its session stops being live', async () => {
    render(<App />)
    await screen.findByRole('tab', { name: /strate-17/ })
    selectTab(/app@main/)
    await screen.findByRole('button', { name: /app-main/ })
    tabsMock.mockResolvedValue([finished, shell, { ...unnamed, live: false, state: 'done' }])
    act(() => storeChanged())
    await screen.findByRole('button', { name: /implementer/ })
    expect(screen.queryByRole('tab', { name: /app@main/ })).not.toBeInTheDocument()
    expect(screen.getByRole('tab', { selected: true })).toHaveAccessibleName(/strate-17/)
  })

  it('falls back to the first tab when the picked one goes away, and forgets the pick', async () => {
    render(<App />)
    await screen.findByRole('tab', { name: /strate-17/ })
    selectTab(/app@main/)
    fireEvent.click(await screen.findByRole('button', { name: /app-main/ }))
    tabsMock.mockResolvedValue([finished, shell])
    act(() => storeChanged())
    await screen.findByRole('button', { name: /implementer/ })
    expect(screen.getByRole('tab', { selected: true })).toHaveAccessibleName(/strate-17/)

    tabsMock.mockResolvedValue([finished, shell, unnamed])
    act(() => storeChanged())
    await screen.findByRole('tab', { name: /app@main/ })
    expect(screen.getByRole('tab', { selected: true })).toHaveAccessibleName(/strate-17/)
    selectTab(/app@main/)
    await screen.findByRole('button', { name: /app-main/ })
    const console = screen.getByRole('complementary', { name: 'Console' })
    expect(within(console).getByRole('heading', { name: 'Console' })).toBeInTheDocument()
  })

  it('forgets a picked tab that becomes nested, like a gone one', async () => {
    render(<App />)
    await screen.findByRole('tab', { name: /strate-17/ })
    selectTab(/app@main/)
    await screen.findByRole('button', { name: /app-main/ })
    tabsMock.mockResolvedValue([shell, { ...unnamed, director: 2 }])
    act(() => storeChanged())
    await screen.findByRole('button', { name: /implementer/ })
    expect(screen.getByRole('tab', { selected: true })).toHaveAccessibleName(/strate-17/)
    tabsMock.mockResolvedValue([shell, unnamed])
    act(() => storeChanged())
    await screen.findByRole('tab', { name: /app@main/ })
    expect(screen.getByRole('tab', { selected: true })).toHaveAccessibleName(/strate-17/)
  })

  it('stops listening on unmount', async () => {
    const { unmount } = render(<App />)
    await screen.findByRole('tab', { name: /strate-17/ })
    unmount()
    expect(unlisten).toHaveBeenCalledTimes(onStoreChangedMock.mock.calls.length)
  })

  it('stops listening when unmounted before the listener is ready', async () => {
    const ready = deferred<() => void>()
    onStoreChangedMock.mockReturnValue(ready.promise)
    const { unmount } = render(<App />)
    unmount()
    await act(async () => ready.resolve(unlisten))
    expect(unlisten).toHaveBeenCalledTimes(onStoreChangedMock.mock.calls.length)
  })
})

describe('needs-you chip', () => {
  const wait = (over: Partial<NeedsYou>): NeedsYou => ({
    source: 'registry',
    sessionId: null,
    agentId: null,
    waitingFor: null,
    sinceMs: null,
    tab: null,
    bgId: null,
    ...over,
  })
  // A background session blocked with no tab, and a permission prompt on a tabbed one.
  const blocked = wait({ sessionId: 's-1', tab: 1 })
  const prompt = wait({ source: 'hook', sessionId: 's-3', waitingFor: 'Bash', tab: 3 })
  const chip = () => screen.queryByRole('button', { name: /^\d+ needs? you$/ })

  it('takes no space when nothing waits', async () => {
    render(<App />)
    await screen.findByRole('tab', { name: /strate-17/ })
    expect(chip()).not.toBeInTheDocument()
  })

  it('sits on the header line, before the Audit button', async () => {
    needsYouMock.mockResolvedValue([blocked])
    render(<App />)
    await screen.findByRole('button', { name: '1 needs you' })
    const header = screen.getByRole('banner')
    const buttons = within(header).getAllByRole('button')
    expect(buttons.map((b) => b.textContent)).toEqual(['1 needs you', 'Open audit'])
  })

  it('lists every wait, a session with no tab too, and goes to a tabbed one', async () => {
    needsYouMock.mockResolvedValue([blocked, prompt])
    render(<App />)
    fireEvent.click(await screen.findByRole('button', { name: '2 need you' }))
    const list = screen.getByRole('dialog', { name: 'Waiting on you' })
    expect(within(list).getByText('docs-cleanup')).toBeInTheDocument()
    expect(within(list).getByRole('button', { name: 'Copy resume for docs-cleanup' })).toBeVisible()
    fireEvent.click(within(list).getByRole('button', { name: 'Go to tab for /work/app@main' }))
    expect(tab(/app@main/)).toHaveAttribute('aria-selected', 'true')
    expect(screen.queryByRole('dialog')).not.toBeInTheDocument()
  })

  it("counts a wait deep in a tab's tree, in any lane, on that tab and goes to it", async () => {
    // strate-17's own chain is at work. A session it spawned (unit-run) spawned a --bg session
    // (bg-run) two levels down, and only bg-run waits. Both chains nest under the root tab
    // (director = 2), and the store folds bg-run's wait into the root's row.
    const root = makeTab({ ...shell, state: 'needs_you', needsYou: 1 })
    const unit = makeTab({ id: 5, name: 'unit-run', live: true, state: 'working', director: 2 })
    const spawned = makeTab({ id: 6, name: 'bg-run', live: true, state: 'needs_you', director: 2 })
    tabsMock.mockResolvedValue([root, unnamed, unit, spawned])
    needsYouMock.mockResolvedValue([
      wait({ source: 'hook', sessionId: 's-6', waitingFor: 'Bash', tab: 6 }),
    ])
    const orchestrator = (id: number, name: string, parent: number | null, sessionId: string) =>
      agent({ id, agentId: null, kind: 'orchestrator', name, parent, sessionId })
    const tree: LiveGraph = {
      ...shellGraph,
      agents: [
        { ...orchestrator(10, 'strate-17', null, 's-2'), lane: 'interactive' },
        { ...orchestrator(50, 'unit-run', 10, 's-5'), lane: 'interactive' },
        {
          ...orchestrator(60, 'bg-run', 50, 's-6'),
          lane: 'background-session',
          state: 'needs_you',
        },
      ],
      edges: [
        { kind: 'directs', parent: 10, child: 50 },
        { kind: 'directs', parent: 50, child: 60 },
      ],
    }
    liveGraphMock.mockImplementation((id) =>
      Promise.resolve(id === 2 ? tree : id === 3 ? unnamedGraph : null),
    )
    render(<App />)
    await screen.findByRole('tab', { name: /app@main/ })
    selectTab(/app@main/)
    fireEvent.click(await screen.findByRole('button', { name: '1 needs you' }))
    // Neither nested chain gets a tab of its own; the root's carries the wait.
    expect(screen.getAllByRole('tab')).toHaveLength(2)
    expect(within(tab(/strate-17/)).getByText('needs you')).toBeInTheDocument()
    const list = screen.getByRole('dialog', { name: 'Waiting on you' })
    // Named for the chain that waits, not the root or the session between.
    expect(within(list).getByText('bg-run')).toBeInTheDocument()
    expect(within(list).queryByText('unit-run')).not.toBeInTheDocument()
    fireEvent.click(within(list).getByRole('button', { name: 'Go to tab for bg-run' }))
    expect(tab(/strate-17/)).toHaveAttribute('aria-selected', 'true')
    // And it is on that tab's canvas, in its own lane.
    const waiting = await screen.findByRole('button', { name: /^bg-run/ })
    expect(waiting).toHaveTextContent('background')
    expect(waiting).toHaveTextContent('needs you')
  })

  it('follows the store, leaving when the last wait is answered and returning closed', async () => {
    needsYouMock.mockResolvedValue([blocked])
    render(<App />)
    fireEvent.click(await screen.findByRole('button', { name: '1 needs you' }))
    expect(screen.getByRole('dialog', { name: 'Waiting on you' })).toBeInTheDocument()
    needsYouMock.mockResolvedValue([])
    await act(async () => storeChanged())
    expect(chip()).not.toBeInTheDocument()
    expect(screen.queryByRole('dialog')).not.toBeInTheDocument()
    needsYouMock.mockResolvedValue([blocked, prompt])
    await act(async () => storeChanged())
    expect(chip()).toHaveTextContent('2 need you')
    expect(chip()).toHaveAttribute('aria-expanded', 'false')
    expect(needsYouMock).toHaveBeenCalledTimes(3)
  })
})

describe('session line', () => {
  it('shows running time, session $, total $ and needs-you, ticking on the minute', async () => {
    vi.useFakeTimers({ toFake: ['Date', 'setTimeout', 'clearTimeout'] })
    vi.setSystemTime(new Date('2026-10-12T11:02:30Z'))
    render(<App />)
    await act(() => vi.advanceTimersByTimeAsync(0))
    const line = (time: string) =>
      screen.queryByText(`running ${time} · $0.42 this session · $3.10 total · 2 needs you`)
    expect(line('1h 2m')).toBeInTheDocument()
    await act(() => vi.advanceTimersByTimeAsync(29_999))
    expect(line('1h 2m')).toBeInTheDocument()
    await act(() => vi.advanceTimersByTimeAsync(1))
    expect(line('1h 3m')).toBeInTheDocument()
    await act(() => vi.advanceTimersByTimeAsync(60_000))
    expect(line('1h 4m')).toBeInTheDocument()
    expect(tabsMock).toHaveBeenCalledOnce()
    expect(liveGraphMock).toHaveBeenCalledOnce()
  })
})

describe('canvas', () => {
  it('draws the live graph in tiers, orchestrator on top', async () => {
    render(<App />)
    const orchestrator = await screen.findByRole('button', { name: /strate-17/ })
    const y = (id: number) => Number(screen.getByTestId(`node-${id}`).dataset.y)
    expect(y(10)).toBeLessThan(y(11))
    expect(screen.getByTestId('edge-10-11')).toBeInTheDocument()
    expect(orchestrator).toHaveTextContent('interactive')
    expect(orchestrator).toHaveTextContent('$0.30')
    expect(orchestrator).toHaveTextContent('42%')
    const worker = screen.getByRole('button', { name: /implementer/ })
    expect(worker).toHaveAttribute('title', 'Build the shell')
    expect(worker).toHaveTextContent('subagent')
    expect(worker).toHaveTextContent('unlinked')
    expect(worker).toHaveTextContent('$0.12')
    expect(worker).toHaveTextContent('needs you')
    expect(screen.getByRole('button', { name: /teammate/ })).toBeInTheDocument()
  })
})

describe('console', () => {
  const said = (text: string, key = text): TranscriptEntry => ({
    key,
    kind: 'text',
    text,
    timestamp: null,
  })
  const pageOf = (entries: TranscriptEntry[], cursor: number): TranscriptPage => ({
    entries,
    updates: [],
    cursor,
  })
  const consolePanel = () => screen.getByRole('complementary', { name: 'Console' })

  it("shows the selected agent's transcript, read-only", async () => {
    transcriptMock.mockImplementation((id) =>
      Promise.resolve(
        pageOf(
          [
            {
              key: `${id}:0`,
              kind: 'user',
              text: `brief for ${id}`,
              sender: null,
              timestamp: null,
            },
            {
              key: `${id}:1`,
              kind: 'tool_call',
              id: 'toolu_1',
              name: 'Bash',
              args: 'Bash(bun test)',
              status: 'success',
              result: 'ok',
              resultTruncated: false,
              resultAt: null,
              todos: null,
              timestamp: null,
            },
          ],
          id,
        ),
      ),
    )
    render(<App />)
    fireEvent.click(await screen.findByRole('button', { name: /implementer/ }))
    const transcript = await within(consolePanel()).findByRole('list', { name: 'Agent transcript' })
    expect(transcript).toHaveTextContent('brief for 11')
    expect(transcript).toHaveTextContent('Bash(bun test)')
    expect(transcriptMock).toHaveBeenCalledWith(11, null)
    // The scroll stop is named by the console's visible heading, not left a nameless tab stop.
    expect(within(consolePanel()).getByRole('region', { name: 'implementer' })).toContainElement(
      transcript,
    )
    expect(within(consolePanel()).queryByRole('textbox')).not.toBeInTheDocument()
    fireEvent.click(screen.getByRole('button', { name: /teammate/ }))
    expect(await within(consolePanel()).findByText('brief for 12')).toBeInTheDocument()
    expect(within(consolePanel()).queryByText('brief for 11')).not.toBeInTheDocument()
    // Another agent starts from the start, not from the last one's cursor.
    expect(transcriptMock).toHaveBeenLastCalledWith(12, null)
  })

  it('shows an unanswered call as running only while its agent works', async () => {
    transcriptMock.mockResolvedValue(
      pageOf(
        [
          {
            key: '1:0',
            kind: 'tool_call',
            id: 'toolu_1',
            name: 'Bash',
            args: 'Bash(bun test)',
            status: 'pending',
            result: null,
            resultTruncated: false,
            resultAt: null,
            todos: null,
            timestamp: null,
          },
        ],
        1,
      ),
    )
    render(<App />)
    // The implementer waits on the user; the teammate works.
    fireEvent.click(await screen.findByRole('button', { name: /implementer/ }))
    expect(await within(consolePanel()).findByText('Pending:')).toBeInTheDocument()
    fireEvent.click(screen.getByRole('button', { name: /teammate/ }))
    expect(await within(consolePanel()).findByText('Running:')).toBeInTheDocument()
  })

  it('reads what follows the open transcript on a store change', async () => {
    transcriptMock.mockResolvedValue(pageOf([said('first')], 4))
    render(<App />)
    fireEvent.click(await screen.findByRole('button', { name: /implementer/ }))
    await within(consolePanel()).findByText('first')
    transcriptMock.mockResolvedValue(pageOf([said('second')], 5))
    act(() => storeChanged())
    expect(await within(consolePanel()).findByText('second')).toBeInTheDocument()
    expect(transcriptMock).toHaveBeenLastCalledWith(11, 4)
    expect(within(consolePanel()).getByText('first')).toBeInTheDocument()
  })

  it('reads the transcript afresh when the console reopens', async () => {
    transcriptMock.mockResolvedValue(pageOf([said('first')], 4))
    render(<App />)
    fireEvent.click(await screen.findByRole('button', { name: /implementer/ }))
    await within(consolePanel()).findByText('first')
    fireEvent.click(within(consolePanel()).getByRole('button', { name: 'Close console' }))
    // Nothing tells the closed console the store changed; reopening must read again anyway.
    transcriptMock.mockResolvedValue(pageOf([said('first'), said('later')], 6))
    fireEvent.click(screen.getByRole('button', { name: /implementer/ }))
    expect(await within(consolePanel()).findByText('later')).toBeInTheDocument()
    expect(within(consolePanel()).getAllByText('first')).toHaveLength(1)
    expect(transcriptMock.mock.calls).toEqual([
      [11, null],
      [11, null],
    ])
  })

  it('reads no transcript while Audit hides the live view', async () => {
    render(<App />)
    fireEvent.click(await screen.findByRole('button', { name: /implementer/ }))
    await within(consolePanel()).findByText('No transcript records yet.')
    fireEvent.click(screen.getByRole('button', { name: 'Open audit' }))
    act(() => storeChanged())
    await act(async () => {})
    expect(transcriptMock).toHaveBeenCalledOnce()
  })

  it('keeps naming the agent whose transcript shows after it leaves the canvas', async () => {
    transcriptMock
      .mockResolvedValueOnce(pageOf([said('first')], 4))
      .mockResolvedValue(pageOf([], 4))
    render(<App />)
    fireEvent.click(await screen.findByRole('button', { name: /implementer/ }))
    await within(consolePanel()).findByText('first')
    liveGraphMock.mockResolvedValue({
      ...shellGraph,
      agents: shellGraph.agents.filter((a) => a.id !== 11),
    })
    act(() => storeChanged())
    await waitFor(() =>
      expect(screen.queryByRole('button', { name: /implementer/ })).not.toBeInTheDocument(),
    )
    expect(within(consolePanel()).getByRole('heading', { name: 'implementer' })).toBeInTheDocument()
    expect(within(consolePanel()).getByText('first')).toBeInTheDocument()
  })

  it("follows a /clear to the chain's latest link: its name, charge and transcript (#133)", async () => {
    // A paged read: the entry on the first page (null cursor), nothing after it.
    transcriptMock.mockImplementation((id, cursor) =>
      Promise.resolve(pageOf(cursor === null ? [said(`transcript of ${id}`)] : [], 1)),
    )
    render(<App />)
    fireEvent.click(await screen.findByRole('button', { name: /strate-17/ }))
    await within(consolePanel()).findByText('transcript of 10')
    // The /clear: the chain now draws its next link, a new orchestrator row, renamed.
    const next = agent({
      id: 15,
      agentId: null,
      kind: 'orchestrator',
      name: 'strate-18',
      lane: 'interactive',
      links: [10, 15],
      chargeKey: 'issue_strate-18',
      chargeSource: 'name',
    })
    liveGraphMock.mockResolvedValue({
      ...shellGraph,
      agents: [next, ...shellGraph.agents.filter((a) => a.id !== 10)],
      edges: [{ kind: 'dispatch', parent: 15, child: 11 }],
    })
    act(() => storeChanged())
    const panel = consolePanel()
    expect(await within(panel).findByRole('heading', { name: 'strate-18' })).toBeInTheDocument()
    expect(within(panel).getByText('charge issue_strate-18 from name')).toBeInTheDocument()
    expect(await within(panel).findByText('transcript of 15')).toBeInTheDocument()
    expect(within(panel).queryByText('transcript of 10')).not.toBeInTheDocument()
    expect(await screen.findByRole('button', { name: /strate-18/ })).toHaveAttribute(
      'aria-pressed',
      'true',
    )
    // Should the chain then leave the canvas, the console stays on its latest link.
    liveGraphMock.mockResolvedValue({ ...shellGraph, agents: [] })
    act(() => storeChanged())
    await waitFor(() =>
      expect(screen.queryByRole('button', { name: /strate-18/ })).not.toBeInTheDocument(),
    )
    expect(within(panel).getByRole('heading', { name: 'strate-18' })).toBeInTheDocument()
    expect(within(panel).getByText('transcript of 15')).toBeInTheDocument()
    expect(transcriptMock.mock.lastCall?.[0]).toBe(15)
  })

  describe('link picker (#133)', () => {
    const chain = (links: number[]): LiveGraph => {
      const latest = links[links.length - 1] as number
      return {
        ...shellGraph,
        agents: [
          agent({
            id: latest,
            agentId: null,
            kind: 'orchestrator',
            name: 'strate-17',
            lane: 'interactive',
            links,
          }),
          ...shellGraph.agents.filter((a) => a.id !== 10),
        ],
        edges: [{ kind: 'dispatch', parent: latest, child: 11 }],
      }
    }
    const savedCapture = Element.prototype.hasPointerCapture
    const savedScroll = Element.prototype.scrollIntoView
    afterEach(() => {
      Element.prototype.hasPointerCapture = savedCapture
      Element.prototype.scrollIntoView = savedScroll
    })
    beforeEach(() => {
      // The first page (null cursor) holds the one entry; nothing follows.
      transcriptMock.mockImplementation((id, cursor) =>
        Promise.resolve(pageOf(cursor === null ? [said(`transcript of ${id}`)] : [], 1)),
      )
      // Radix Select reads these; happy-dom has neither.
      Element.prototype.hasPointerCapture = () => false
      Element.prototype.scrollIntoView = () => {}
    })
    const picker = () => within(consolePanel()).getByRole('combobox', { name: 'Chain link' })
    const choose = async (name: string) => {
      const trigger = picker()
      trigger.focus()
      fireEvent.keyDown(trigger, { key: 'Enter' })
      fireEvent.click(await screen.findByRole('option', { name }))
    }
    const openChain = async (links: number[]) => {
      liveGraphMock.mockImplementation((id) =>
        Promise.resolve(id === 3 ? unnamedGraph : chain(links)),
      )
      render(<App />)
      fireEvent.click(await screen.findByRole('button', { name: /strate-17/ }))
      await within(consolePanel()).findByText(`transcript of ${links[links.length - 1]}`)
    }

    it('shows the latest link as N/N for a chain of several, and none for one link', async () => {
      await openChain([10, 15])
      expect(picker()).toHaveTextContent('2/2')
      cleanup()
      liveGraphMock.mockResolvedValue(chain([10]))
      render(<App />)
      fireEvent.click(await screen.findByRole('button', { name: /strate-17/ }))
      await within(consolePanel()).findByText('transcript of 10')
      expect(within(consolePanel()).queryByRole('combobox')).not.toBeInTheDocument()
    })

    it('shows no picker for a non-orchestrator', async () => {
      liveGraphMock.mockResolvedValue(chain([10, 15]))
      render(<App />)
      fireEvent.click(await screen.findByRole('button', { name: /implementer/ }))
      await within(consolePanel()).findByText('transcript of 11')
      expect(within(consolePanel()).queryByRole('combobox')).not.toBeInTheDocument()
    })

    it('swaps the transcript to a picked earlier link and back, keeping the chain heading', async () => {
      await openChain([10, 15])
      await choose('1/2')
      const panel = consolePanel()
      expect(await within(panel).findByText('transcript of 10')).toBeInTheDocument()
      expect(within(panel).queryByText('transcript of 15')).not.toBeInTheDocument()
      expect(transcriptMock).toHaveBeenLastCalledWith(10, null)
      expect(picker()).toHaveTextContent('1/2')
      expect(within(panel).getByRole('heading', { name: 'strate-17' })).toBeInTheDocument()
      await choose('2/2 latest')
      expect(await within(panel).findByText('transcript of 15')).toBeInTheDocument()
      expect(within(panel).queryByText('transcript of 10')).not.toBeInTheDocument()
      expect(picker()).toHaveTextContent('2/2')
    })

    it('follows a /clear when the latest was chosen', async () => {
      await openChain([10, 15])
      liveGraphMock.mockResolvedValue(chain([10, 15, 20]))
      act(() => storeChanged())
      expect(await within(consolePanel()).findByText('transcript of 20')).toBeInTheDocument()
      expect(picker()).toHaveTextContent('3/3')
    })

    it('stays on a chosen earlier link when a /clear adds one, and N grows', async () => {
      await openChain([10, 15])
      await choose('1/2')
      await within(consolePanel()).findByText('transcript of 10')
      liveGraphMock.mockResolvedValue(chain([10, 15, 20]))
      act(() => storeChanged())
      await waitFor(() => expect(picker()).toHaveTextContent('1/3'))
      expect(within(consolePanel()).getByText('transcript of 10')).toBeInTheDocument()
    })

    it('goes back to the latest on picking another node, and on close and reopen', async () => {
      await openChain([10, 15])
      await choose('1/2')
      await within(consolePanel()).findByText('transcript of 10')
      fireEvent.click(screen.getByRole('button', { name: /implementer/ }))
      await within(consolePanel()).findByText('transcript of 11')
      fireEvent.click(screen.getByRole('button', { name: /strate-17/ }))
      expect(await within(consolePanel()).findByText('transcript of 15')).toBeInTheDocument()
      expect(picker()).toHaveTextContent('2/2')
      await choose('1/2')
      await within(consolePanel()).findByText('transcript of 10')
      fireEvent.click(screen.getByRole('button', { name: 'Close console' }))
      fireEvent.click(screen.getByRole('button', { name: /strate-17/ }))
      expect(await within(consolePanel()).findByText('transcript of 15')).toBeInTheDocument()
    })

    it('re-picking the latest means latest: a later /clear is followed', async () => {
      await openChain([10, 15])
      await choose('1/2')
      await within(consolePanel()).findByText('transcript of 10')
      await choose('2/2 latest')
      await within(consolePanel()).findByText('transcript of 15')
      liveGraphMock.mockResolvedValue(chain([10, 15, 20]))
      act(() => storeChanged())
      expect(await within(consolePanel()).findByText('transcript of 20')).toBeInTheDocument()
      expect(picker()).toHaveTextContent('3/3')
    })

    it('reads a chosen link the chain no longer lists as the latest', async () => {
      await openChain([10, 15])
      await choose('1/2')
      await within(consolePanel()).findByText('transcript of 10')
      liveGraphMock.mockResolvedValue(chain([15, 20]))
      act(() => storeChanged())
      expect(await within(consolePanel()).findByText('transcript of 20')).toBeInTheDocument()
      expect(picker()).toHaveTextContent('2/2')
    })

    it('resets to the latest when the chain leaves the canvas, and stays reset when redrawn', async () => {
      await openChain([10, 15])
      await choose('1/2')
      await within(consolePanel()).findByText('transcript of 10')
      liveGraphMock.mockResolvedValue({
        ...shellGraph,
        agents: shellGraph.agents.filter((a) => a.id !== 10),
        edges: [],
      })
      act(() => storeChanged())
      expect(await within(consolePanel()).findByText('transcript of 15')).toBeInTheDocument()
      liveGraphMock.mockResolvedValue(chain([10, 15]))
      act(() => storeChanged())
      await waitFor(() => expect(picker()).toHaveTextContent('2/2'))
      expect(within(consolePanel()).getByText('transcript of 15')).toBeInTheDocument()
    })
  })

  it("shows the selected agent's charge key and source as visible text in the heading area", async () => {
    const charged = (a: GraphAgent): GraphAgent =>
      a.id === 11 ? { ...a, chargeKey: 'issue_strate-109', chargeSource: 'branch' } : a
    liveGraphMock.mockResolvedValue({ ...shellGraph, agents: shellGraph.agents.map(charged) })
    render(<App />)
    fireEvent.click(await screen.findByRole('button', { name: /implementer/ }))
    const panel = consolePanel()
    // Visible text (not sr-only, not a title), and the heading itself stays just the name.
    const line = within(panel).getByText(/issue_strate-109/)
    expect(line).toHaveTextContent('charge issue_strate-109 from branch')
    expect(line).not.toHaveClass('sr-only')
    expect(within(panel).getByRole('heading', { name: 'implementer' })).toBeInTheDocument()
    // An agent with no charge says so.
    fireEvent.click(screen.getByRole('button', { name: /teammate/ }))
    expect(within(panel).getByText('no charge')).toBeInTheDocument()
    expect(within(panel).queryByText(/issue_strate-109/)).not.toBeInTheDocument()
  })

  it('keeps the charge line of an agent that leaves the canvas', async () => {
    const charged = (a: GraphAgent): GraphAgent =>
      a.id === 11 ? { ...a, chargeKey: 'pr_strate-12', chargeSource: 'parent' } : a
    liveGraphMock.mockResolvedValue({ ...shellGraph, agents: shellGraph.agents.map(charged) })
    render(<App />)
    fireEvent.click(await screen.findByRole('button', { name: /implementer/ }))
    await within(consolePanel()).findByText(/pr_strate-12/)
    liveGraphMock.mockResolvedValue({
      ...shellGraph,
      agents: shellGraph.agents.filter((a) => a.id !== 11),
    })
    act(() => storeChanged())
    await waitFor(() =>
      expect(screen.queryByRole('button', { name: /implementer/ })).not.toBeInTheDocument(),
    )
    expect(within(consolePanel()).getByText('charge pr_strate-12 from parent')).toBeInTheDocument()
  })

  it('asks for an agent when none is selected', async () => {
    render(<App />)
    fireEvent.click(await screen.findByRole('button', { name: /implementer/ }))
    selectTab(/app@main/)
    await screen.findByRole('button', { name: /app-main/ })
    expect(
      within(consolePanel()).getByText('Select an agent to see its transcript.'),
    ).toBeInTheDocument()
  })

  it('opens on node select and closes on ×', async () => {
    render(<App />)
    fireEvent.click(await screen.findByRole('button', { name: /implementer/ }))
    const console = screen.getByRole('complementary', { name: 'Console' })
    expect(within(console).getByRole('heading', { name: 'implementer' })).toBeInTheDocument()
    expect(await within(console).findByText('No transcript records yet.')).toBeInTheDocument()
    expect(screen.getByRole('button', { name: /implementer/ })).toHaveAttribute(
      'aria-pressed',
      'true',
    )
    fireEvent.click(within(console).getByRole('button', { name: 'Close console' }))
    expect(screen.queryByRole('complementary', { name: 'Console' })).not.toBeInTheDocument()
    const card = screen.getByRole('button', { name: /implementer/ })
    expect(card).toHaveAttribute('aria-pressed', 'false')
    expect(card).toHaveFocus()
  })

  it('returns focus to the canvas on × with no node selected', async () => {
    render(<App />)
    fireEvent.click(await screen.findByRole('button', { name: /implementer/ }))
    selectTab(/app@main/)
    await screen.findByRole('button', { name: /app-main/ })
    fireEvent.click(screen.getByRole('button', { name: 'Close console' }))
    expect(screen.getByRole('main')).toHaveFocus()
  })

  it('drops the node selection when dragged shut', async () => {
    render(<App />)
    fireEvent.click(await screen.findByRole('button', { name: /implementer/ }))
    act(() => dragTo('strate-columns', { canvas: 100, console: 0 }))
    expect(screen.queryByRole('complementary', { name: 'Console' })).not.toBeInTheDocument()
    expect(screen.getByRole('button', { name: /implementer/ })).toHaveAttribute(
      'aria-pressed',
      'false',
    )
    act(() => dragTo('strate-columns', { canvas: 70, console: 30 }))
    const console = screen.getByRole('complementary', { name: 'Console' })
    expect(within(console).getByRole('heading', { name: 'Console' })).toBeInTheDocument()
  })

  it('switches nodes without closing', async () => {
    render(<App />)
    fireEvent.click(await screen.findByRole('button', { name: /implementer/ }))
    fireEvent.click(screen.getByRole('button', { name: /teammate/ }))
    const console = screen.getByRole('complementary', { name: 'Console' })
    expect(within(console).getByRole('heading', { name: 'teammate' })).toBeInTheDocument()
  })

  it('has no top-bar button', async () => {
    render(<App />)
    await screen.findByRole('tab', { name: /strate-17/ })
    expect(screen.queryByRole('button', { name: /console/i })).not.toBeInTheDocument()
  })

  it('drops the node selection when the tab changes', async () => {
    render(<App />)
    fireEvent.click(await screen.findByRole('button', { name: /implementer/ }))
    selectTab(/app@main/)
    await screen.findByRole('button', { name: /app-main/ })
    const console = screen.getByRole('complementary', { name: 'Console' })
    expect(within(console).getByRole('heading', { name: 'Console' })).toBeInTheDocument()
  })
})

describe('panels', () => {
  const saved = () => JSON.parse(localStorage.getItem(PREFS_KEY) ?? 'null')
  const consolePanel = () => screen.queryByRole('complementary', { name: 'Console' })
  const relaunch = async (first: ReturnType<typeof render>) => {
    first.unmount()
    cleanup()
    resetGroups()
    render(<App />)
    await screen.findByRole('tab', { name: /strate-17/ })
  }

  it('start with the console closed on first launch', async () => {
    render(<App />)
    await screen.findByRole('tab', { name: /strate-17/ })
    expect(defaultLayoutOf('strate-columns')).toEqual({ canvas: 100, console: 0 })
    expect(consolePanel()).not.toBeInTheDocument()
  })

  it('lay out the canvas centre and the console right, in one horizontal group', async () => {
    render(<App />)
    await screen.findByRole('tab', { name: /strate-17/ })
    const columns = screen.getByTestId('group-strate-columns')
    expect(columns).toHaveAttribute('data-orientation', 'horizontal')
    const order = within(columns)
      .getAllByTestId(/^panel-/)
      .map((p) => p.dataset.testid)
    expect(order).toEqual(['panel-canvas', 'panel-console'])
    expect(screen.queryByTestId('group-strate-rows')).not.toBeInTheDocument()
  })

  it('have no Harness or Terminal', async () => {
    render(<App />)
    await screen.findByRole('tab', { name: /strate-17/ })
    expect(screen.queryByRole('button', { name: /harness/i })).not.toBeInTheDocument()
    expect(screen.queryByRole('button', { name: /terminal/i })).not.toBeInTheDocument()
    expect(screen.queryByRole('complementary', { name: 'Harness' })).not.toBeInTheDocument()
    expect(screen.queryByRole('region', { name: 'Terminal' })).not.toBeInTheDocument()
  })

  it('save the console size and open state and restore them on the next launch', async () => {
    const first = render(<App />)
    fireEvent.click(await screen.findByRole('button', { name: /implementer/ }))
    act(() => dragTo('strate-columns', { canvas: 72, console: 28 }))
    expect(saved()).toEqual({ console: { open: true, size: 28 } })

    await relaunch(first)
    expect(defaultLayoutOf('strate-columns')).toEqual({ canvas: 72, console: 28 })
    expect(consolePanel()).toBeInTheDocument()
  })

  // Builds before #106 saved the Harness and Terminal too; their keys are dropped on the next save.
  it('restore the console from a layout saved with the old Harness and Terminal', async () => {
    localStorage.setItem(
      PREFS_KEY,
      JSON.stringify({
        harness: { open: true, size: 50 },
        console: { open: true, size: 45 },
        terminal: { open: true, size: 35 },
      }),
    )
    render(<App />)
    await screen.findByRole('tab', { name: /strate-17/ })
    expect(defaultLayoutOf('strate-columns')).toEqual({ canvas: 55, console: 45 })
    expect(consolePanel()).toBeInTheDocument()
    expect(saved()).toEqual({ console: { open: true, size: 45 } })
  })

  it('reopen the console at the size it had before closing', async () => {
    render(<App />)
    fireEvent.click(await screen.findByRole('button', { name: /implementer/ }))
    act(() => dragTo('strate-columns', { canvas: 75, console: 25 }))
    fireEvent.click(screen.getByRole('button', { name: 'Close console' }))
    expect(saved().console).toEqual({ open: false, size: 25 })
    fireEvent.click(screen.getByRole('button', { name: /implementer/ }))
    expect(saved().console).toEqual({ open: true, size: 25 })
  })

  it('keep the last open size when the console is dragged shut', async () => {
    const first = render(<App />)
    fireEvent.click(await screen.findByRole('button', { name: /implementer/ }))
    act(() => dragTo('strate-columns', { canvas: 72, console: 28 }))
    act(() => dragTo('strate-columns', { canvas: 100, console: 0 }))
    expect(saved().console).toEqual({ open: false, size: 28 })

    await relaunch(first)
    expect(defaultLayoutOf('strate-columns')).toEqual({ canvas: 100, console: 0 })
    expect(consolePanel()).not.toBeInTheDocument()
  })
})

describe('keyboard focus', () => {
  const RING = ['focus-visible:ring-2', 'focus-visible:ring-inset', 'focus-visible:ring-ring']

  it('rings the canvas and the tabs inside their own box, which would clip an outer ring', async () => {
    render(<App />)
    expect(await screen.findByRole('tab', { name: /strate-17/ })).toHaveClass(...RING)
    // On top, since the opaque canvas inside them would cover a ring of their own.
    const over = RING.map((c) => c.replace('visible:', 'visible:after:'))
    for (const role of ['main', 'tabpanel'])
      expect(screen.getByRole(role)).toHaveClass('focus-visible:after:z-20', ...over)
  })
})

describe('audit view', () => {
  const openAudit = () => fireEvent.click(screen.getByRole('button', { name: 'Open audit' }))
  const back = () => fireEvent.click(screen.getByRole('button', { name: 'Back to live' }))

  it('starts on the live view with the Audit view hidden, reading no rollup', async () => {
    render(<App />)
    await screen.findByRole('tab', { name: /strate-17/ })
    expect(screen.queryByRole('heading', { name: 'Audit' })).not.toBeInTheDocument()
    expect(auditRollupMock).not.toHaveBeenCalled()
  })

  it('opens full-screen from the header, hiding the live view, and takes focus', async () => {
    render(<App />)
    await screen.findByRole('tab', { name: /strate-17/ })
    openAudit()
    const heading = screen.getByRole('heading', { name: 'Audit' })
    expect(heading).toHaveFocus()
    expect(screen.queryByRole('tablist')).not.toBeInTheDocument()
    expect(screen.queryByRole('button', { name: 'Open audit' })).not.toBeInTheDocument()
  })

  it('goes back with Back to live, returning focus to the Audit button', async () => {
    render(<App />)
    await screen.findByRole('tab', { name: /strate-17/ })
    openAudit()
    back()
    expect(screen.queryByRole('heading', { name: 'Audit' })).not.toBeInTheDocument()
    expect(screen.getByRole('tablist')).toBeInTheDocument()
    expect(screen.getByRole('button', { name: 'Open audit' })).toHaveFocus()
  })

  it('stops reading while hidden, then catches up with one read per source on show', async () => {
    render(<App />)
    await screen.findByRole('tab', { name: /strate-17/ })
    openAudit()
    tabsMock.mockClear()
    liveGraphMock.mockClear()
    act(() => {
      storeChanged()
      storeChanged()
      storeChanged()
    })
    await act(async () => {})
    expect(tabsMock).not.toHaveBeenCalled()
    expect(liveGraphMock).not.toHaveBeenCalled()
    back()
    await act(async () => {})
    expect(tabsMock).toHaveBeenCalledTimes(1)
    expect(liveGraphMock).toHaveBeenCalledTimes(1)
    expect(liveGraphMock).toHaveBeenCalledWith(2)
  })

  it('does not read on show when nothing changed while hidden', async () => {
    render(<App />)
    await screen.findByRole('tab', { name: /strate-17/ })
    openAudit()
    tabsMock.mockClear()
    back()
    await act(async () => {})
    expect(tabsMock).not.toHaveBeenCalled()
  })

  it('keeps the picked tab and panel prefs across a visit', async () => {
    render(<App />)
    await screen.findByRole('tab', { name: /strate-17/ })
    selectTab(/app@main/)
    fireEvent.click(await screen.findByRole('button', { name: /app-main/ }))
    act(() => dragTo('strate-columns', { canvas: 78, console: 22 }))
    const before = localStorage.getItem(PREFS_KEY)
    openAudit()
    back()
    expect(tab(/app@main/)).toHaveAttribute('aria-selected', 'true')
    expect(screen.getByRole('complementary', { name: 'Console' })).toBeInTheDocument()
    expect(localStorage.getItem(PREFS_KEY)).toBe(before)
  })

  describe('canvas framing', () => {
    const observed = new Set<{ callback: ResizeObserverCallback; target: Element }>()
    // What a real observer reports for the canvas box: a size, or 0x0 once Audit hides it.
    const resize = (width: number, height: number) =>
      act(() => {
        for (const { callback, target } of observed) {
          const entry = { target, contentRect: { width, height } } as ResizeObserverEntry
          callback([entry], {} as ResizeObserver)
        }
      })
    const duration = (call: number) =>
      (setViewport.mock.calls[call] as Parameters<typeof setViewport>)[1]?.duration

    beforeEach(() => {
      observed.clear()
      vi.stubGlobal(
        'ResizeObserver',
        class {
          constructor(private callback: ResizeObserverCallback) {}
          observe(target: Element) {
            observed.add({ callback: this.callback, target })
          }
          disconnect() {
            observed.clear()
          }
        },
      )
    })

    it('eases onto the framing on return from Audit, but not while the canvas is hidden', async () => {
      render(<App />)
      await screen.findByTestId('flow')
      // The first size frames the first draw, with no animation.
      await resize(800, 600)
      expect(setViewport).toHaveBeenCalledOnce()
      expect(duration(0) ?? 0).toBe(0)
      openAudit()
      await resize(0, 0)
      expect(setViewport).toHaveBeenCalledOnce()
      back()
      await resize(800, 600)
      expect(setViewport).toHaveBeenCalledTimes(2)
      expect(duration(1)).toBe(600)
      expect(fitView).not.toHaveBeenCalled()
    })

    // The library's drag state reaches the app through the handle's `data-separator`, after the
    // event that changed it: each step lets that land before the next.
    const step = (fire: () => void) =>
      act(async () => {
        fire()
      })

    it('holds still while the handle is dragged and eases once when the pointer is released', async () => {
      render(<App />)
      await screen.findByTestId('flow')
      await resize(800, 600)
      await step(() => fireEvent.pointerDown(screen.getByRole('separator')))
      await resize(760, 600)
      await resize(700, 600)
      expect(setViewport).toHaveBeenCalledOnce()
      await step(() => fireEvent.pointerUp(window))
      expect(setViewport).toHaveBeenCalledTimes(2)
      expect(duration(1)).toBe(600)
      // The drag is over: sizes follow live again.
      await resize(650, 600)
      expect(setViewport).toHaveBeenCalledTimes(3)
    })

    it('holds for a drag the library takes from its hit margin, off the separator itself', async () => {
      render(<App />)
      await screen.findByTestId('flow')
      await resize(800, 600)
      // The pointerdown lands on the canvas panel beside the line; the separator never sees it.
      await step(() => pressHitMargin('canvas'))
      await resize(760, 600)
      await resize(700, 600)
      expect(setViewport).toHaveBeenCalledOnce()
      await step(() => fireEvent.pointerUp(window))
      expect(setViewport).toHaveBeenCalledTimes(2)
      expect(duration(1)).toBe(600)
      await resize(650, 600)
      expect(setViewport).toHaveBeenCalledTimes(3)
    })

    it('does not hold for a focused handle, as for keyboard resizing', async () => {
      render(<App />)
      await screen.findByTestId('flow')
      await resize(800, 600)
      await step(() => fireEvent.focus(screen.getByRole('separator')))
      expect(screen.getByRole('separator')).toHaveAttribute('data-separator', 'focus')
      await resize(760, 600)
      expect(setViewport).toHaveBeenCalledTimes(2)
    })

    it('ends a handle drag on pointercancel too', async () => {
      render(<App />)
      await screen.findByTestId('flow')
      await resize(800, 600)
      await step(() => fireEvent.pointerDown(screen.getByRole('separator')))
      await resize(700, 600)
      expect(setViewport).toHaveBeenCalledOnce()
      await step(() => fireEvent.pointerCancel(window))
      expect(setViewport).toHaveBeenCalledTimes(2)
    })

    it('ends a handle drag on window blur too, with one eased re-fit', async () => {
      render(<App />)
      await screen.findByTestId('flow')
      await resize(800, 600)
      await step(() => fireEvent.pointerDown(screen.getByRole('separator')))
      await resize(760, 600)
      await resize(700, 600)
      expect(setViewport).toHaveBeenCalledOnce()
      await step(() => fireEvent.blur(window))
      expect(setViewport).toHaveBeenCalledTimes(2)
      expect(duration(1)).toBe(600)
      // The hold is over: sizes follow live again.
      await resize(650, 600)
      expect(setViewport).toHaveBeenCalledTimes(3)
    })
  })
})

describe('page', () => {
  it('makes every scroll box a containing block, so sr-only text never grows the page', async () => {
    transcriptMock.mockResolvedValue({
      entries: [
        {
          key: '1:0',
          kind: 'tool_call',
          id: 'toolu_1',
          name: 'Bash',
          args: 'Bash(bun test)',
          status: 'success',
          result: 'ok',
          resultTruncated: false,
          resultAt: null,
          todos: null,
          timestamp: null,
        },
      ],
      updates: [],
      cursor: 1,
    })
    render(<App />)
    fireEvent.click(await screen.findByRole('button', { name: /implementer/ }))
    await screen.findByRole('list', { name: 'Agent transcript' })
    const boxes = scrollBoxes(document.body)
    // The tab strip, both live panels, the canvas, the transcript and the hidden Audit's own.
    expect(boxes.length).toBeGreaterThanOrEqual(6)
    expect(unpositioned(boxes)).toEqual([])
  })
})
