import { act, fireEvent, render, screen, within } from '@testing-library/react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { audit, headline, node, slice } from '../tests/audit-fixtures'
import { agentRow, performance } from '../tests/performance-fixtures'
import { scrollBoxes, unpositioned } from '../tests/scroll-boxes'
import {
  auditPerformance,
  auditRefresh,
  auditRollup,
  auditTimeline,
  onStoreChanged,
  status,
  writeExport,
  type Audit,
  type TimelineDay,
} from './api'
import { compact, dailyChart, shortDay } from './audit'
import { AuditView } from './AuditView'
import { totals } from './performance'

vi.mock('./api', () => ({
  auditPerformance: vi.fn(),
  auditRefresh: vi.fn(),
  auditRollup: vi.fn(),
  auditTimeline: vi.fn(),
  onStoreChanged: vi.fn(),
  status: vi.fn(),
  writeExport: vi.fn(),
}))
// Spied, to see what a rerender recomputes.
vi.mock('./audit', async (importOriginal) => {
  const real = await importOriginal<typeof import('./audit')>()
  return { ...real, dailyChart: vi.fn(real.dailyChart), compact: vi.fn(real.compact) }
})
vi.mock('./performance', async (importOriginal) => {
  const real = await importOriginal<typeof import('./performance')>()
  return { ...real, totals: vi.fn(real.totals) }
})
// happy-dom has no layout, so the panels are the stand-in group; the panel also shows its
// default size, which the stand-in ignores.
vi.mock('@crawfordyoung/ui', async (importOriginal) => {
  const stand = await import('../tests/resizable-mock')
  return {
    ...(await importOriginal<typeof import('@crawfordyoung/ui')>()),
    ...stand,
    ResizablePanel: ({ id, defaultSize, className, children }: Record<string, never>) => (
      <section
        data-testid={`panel-${id}`}
        data-default-size={defaultSize}
        className={stand.panelClass(className)}
      >
        {children}
      </section>
    ),
  }
})

const rollupMock = vi.mocked(auditRollup)
const performanceMock = vi.mocked(auditPerformance)
const refreshMock = vi.mocked(auditRefresh)
const timelineMock = vi.mocked(auditTimeline)
const writeMock = vi.mocked(writeExport)
const statusMock = vi.mocked(status)
// Every store-changed listener; the event reaches them all. Audit listens only while indexing.
let listeners: (() => void)[] = []
const storeChanged = () => act(() => listeners.forEach((listener) => listener()))
/** Lets settled reads land. */
const flush = () => act(() => new Promise<void>((r) => setTimeout(r, 0)))

const HOUR = 3_600_000
const DAY = 24 * HOUR

// Hierarchy: acme/web (an epic with a GitHub issue, plus an issue known only from a window
// name), acme/api, then Unlinked, which costs the most so a sort would move it if it could.
// The top rows carry their $ and agent-hours per day, for the chart and the By day column.
const tree: Audit = audit(
  [
    node(
      'repo',
      'acme/web',
      {
        costUsd: 6.5,
        unpriced: 2,
        agentMs: 4 * HOUR,
        activeMs: 2 * HOUR,
        peerMessages: 1,
        byDay: [slice('2026-10-12', 2.5, 3 * HOUR), slice('2026-10-13', 4, HOUR)],
        byRole: [slice('implementer', 4, 4 * HOUR), slice('main', 2.5)],
        byModel: [slice('model-a', 6.5, 4 * HOUR)],
      },
      [
        node(
          'epic',
          '10',
          { costUsd: 4, progress: { completed: 1, total: 2 }, elapsedMs: 2 * DAY, open: true },
          [node('issue', '11', { costUsd: 4 }, [], { label: '#11 Fix', github: true })],
          { label: '#10 Epic', github: true },
        ),
        node('issue', '13', { costUsd: 2.5 }, [], { label: '#13 Guess' }),
      ],
    ),
    node('repo', 'acme/api', {
      costUsd: 1,
      agentMs: HOUR / 2,
      byDay: [slice('2026-10-12', 1, HOUR / 2)],
      tokens: { input: 1000, output: 200, cacheRead: 3000, cacheWrite: 300 },
      sessions: 3,
      agents: 5,
      peerMessages: 4,
      waitMs: 30 * 60_000,
      elapsedMs: 90 * 60_000,
    }),
    node('unlinked', '', { costUsd: 9, byDay: [slice('2026-10-11', 9)] }, [], {
      label: 'Unlinked',
    }),
  ],
  {
    repos: ['acme/api', 'acme/web'],
    unlinked: true,
    headline: headline({
      issuesClosed: 3,
      medianElapsedMs: DAY + 4 * HOUR,
      usdPerClosedIssue: 4.2,
      usdPerMergedPr: 3.1,
    }),
  },
)

// The root holds every split key its rows do: the breakdown colours are picked over it.
tree.root.metrics.byRole = [slice('implementer', 4, 4 * HOUR), slice('main', 2.5)]
tree.root.metrics.byModel = [slice('model-a', 6.5, 4 * HOUR)]

const timelineDays: TimelineDay[] = [
  {
    day: '2026-10-12',
    spans: [
      { startMs: 9 * HOUR, endMs: 11 * HOUR, kind: 'active' },
      { startMs: 10 * HOUR, endMs: 12 * HOUR, kind: 'agent' },
    ],
    marks: [{ atMs: 11 * HOUR, label: '#11 closed' }],
  },
]

const perf = performance({ agents: [agentRow({ dispatches: 4, completed: 4, costUsd: 2 })] })

const reads = () => rollupMock.mock.calls.length
const lastFilter = () => rollupMock.mock.lastCall?.[0]

beforeEach(() => {
  vi.useFakeTimers({ toFake: ['Date'] })
  vi.setSystemTime(new Date(2026, 9, 13, 15, 0))
  rollupMock.mockReset().mockResolvedValue(tree)
  performanceMock.mockReset().mockResolvedValue(perf)
  refreshMock.mockReset().mockResolvedValue()
  timelineMock.mockReset().mockResolvedValue(timelineDays)
  writeMock.mockReset().mockResolvedValue(true)
  statusMock.mockReset().mockResolvedValue('live')
  listeners = []
  vi.mocked(onStoreChanged)
    .mockReset()
    .mockImplementation((listener) => {
      listeners.push(listener)
      return Promise.resolve(() => {
        listeners = listeners.filter((l) => l !== listener)
      })
    })
})

afterEach(() => {
  vi.useRealTimers()
})

async function show(props: Partial<Parameters<typeof AuditView>[0]> = {}) {
  const view = render(<AuditView hidden={false} onBack={() => {}} {...props} />)
  await screen.findByRole('region', { name: 'Breakdown' })
  return view
}

const region = (name: string) => screen.getByRole('region', { name })
/** Clicks the sort button in the table's column header `name`. */
const sortBy = (name: string) =>
  fireEvent.click(
    within(within(region('Breakdown')).getByRole('columnheader', { name })).getByRole('button'),
  )
const tableRow = (name: RegExp) => within(region('Breakdown')).getByRole('row', { name })
/** The name button of the tree row `name`, which a repo chip may share. */
const rowButton = (name: string) => within(region('Breakdown')).getByRole('button', { name })
const pick = (name: string) => fireEvent.click(screen.getByRole('radio', { name }))

const reposButton = () => screen.getByRole('button', { name: /^Repos \(\d+\)$/ })
/** The repo chips, in their popover, which this opens when it is closed. */
const chips = () => {
  if (reposButton().getAttribute('aria-expanded') === 'false') fireEvent.click(reposButton())
  return within(screen.getByRole('group', { name: 'Repos' }))
}
/** The repo chip `name`. */
const chip = (name: string) => chips().getByRole('button', { name })

const tab = (name: string) => screen.getByRole('tab', { name })
/** Switches to the tab `name`; Radix selects on mouse down. */
const openTab = (name: string) => fireEvent.mouseDown(tab(name), { button: 0 })

/** The chart's data table: one row per day, the day then each series. */
const chartRows = () =>
  within(region('Per day'))
    .getAllByRole('row')
    .map((r) =>
      within(r)
        .queryAllByRole('cell')
        .map((c) => c.textContent),
    )
    .filter((cells) => cells.length > 0)

const tableRows = () =>
  within(region('Breakdown'))
    .getAllByRole('row')
    .slice(1)
    // The name each row's select button carries, markers aside.
    .map((r) => r.querySelector('[aria-pressed]')?.textContent)

describe('loading', () => {
  it('reads the rollup once on show, and never again on a store change', async () => {
    await show()
    await flush()
    expect(reads()).toBe(1)
    for (let i = 0; i < 3; i++) storeChanged()
    await flush()
    expect(listeners).toHaveLength(0)
    expect(statusMock).toHaveBeenCalledTimes(1)
    expect(reads()).toBe(1)
  })

  it('rereads the rollup, and the selected row, each time it is shown again', async () => {
    const { rerender } = await show()
    fireEvent.click(rowButton('acme/api'))
    await flush()
    expect([reads(), timelineMock.mock.calls.length]).toEqual([1, 1])
    rerender(<AuditView hidden onBack={() => {}} />)
    await flush()
    expect([reads(), timelineMock.mock.calls.length]).toEqual([1, 1])
    rerender(<AuditView hidden={false} onBack={() => {}} />)
    await flush()
    expect([reads(), timelineMock.mock.calls.length]).toEqual([2, 2])
  })

  it('reads nothing while hidden', async () => {
    render(<AuditView hidden onBack={() => {}} />)
    await act(() => Promise.resolve())
    expect(rollupMock).not.toHaveBeenCalled()
  })

  it('says it is loading until the first rollup lands', async () => {
    render(<AuditView hidden={false} onBack={() => {}} />)
    expect(screen.getByRole('status')).toHaveTextContent('Loading audit…')
    await screen.findByRole('region', { name: 'Breakdown' })
    expect(screen.queryByRole('status')).not.toBeInTheDocument()
  })

  it('reports a failed rollup', async () => {
    rollupMock.mockRejectedValue('bad day: 2026-13-01')
    render(<AuditView hidden={false} onBack={() => {}} />)
    expect(await screen.findByRole('alert')).toHaveTextContent('bad day: 2026-13-01')
  })
})

describe('indexing', () => {
  const empty = audit([])
  const CHANGING = 'Indexing… These totals are still changing.'
  const open = async () => {
    const view = render(<AuditView hidden={false} onBack={() => {}} />)
    await flush()
    return view
  }
  /** The engine finishes indexing and says the store changed. */
  const finish = async () => {
    statusMock.mockResolvedValue('live')
    storeChanged()
    await flush()
  }

  beforeEach(() => {
    statusMock.mockResolvedValue('indexing')
  })

  it('says it is indexing, not loading, before the first rollup lands', async () => {
    rollupMock.mockReturnValue(new Promise(() => {}))
    await open()
    expect(screen.getByRole('status')).toHaveTextContent('Indexing…')
    expect(screen.queryByText('Loading audit…')).toBeNull()
  })

  it('says it is indexing in place of an empty rollup, never that there is no data', async () => {
    rollupMock.mockResolvedValue(empty)
    await open()
    expect(screen.getByRole('status')).toHaveTextContent('Indexing…')
    expect(screen.queryByRole('table')).toBeNull()
    expect(screen.queryByRole('tab')).toBeNull()
    expect(screen.queryByText(/No data|No results/)).toBeNull()
  })

  it('marks the totals it shows as still changing', async () => {
    await open()
    expect(screen.getByRole('status')).toHaveTextContent(CHANGING)
    expect(tableRows()).toEqual(['acme/web', 'acme/api', 'Unlinked'])
  })

  it('rereads once when indexing ends, then drops the mark and stops listening', async () => {
    rollupMock.mockResolvedValue(empty)
    await open()
    storeChanged()
    await flush()
    expect(reads()).toBe(1)
    rollupMock.mockResolvedValue(tree)
    await finish()
    expect(reads()).toBe(2)
    expect(tableRows()).toEqual(['acme/web', 'acme/api', 'Unlinked'])
    expect(screen.queryByRole('status')).toBeNull()
    expect(listeners).toHaveLength(0)
    storeChanged()
    await flush()
    expect(reads()).toBe(2)
  })

  it('keeps saying so until the reread after indexing lands', async () => {
    rollupMock.mockResolvedValue(empty)
    await open()
    let land = () => {}
    rollupMock.mockImplementation(() => new Promise((r) => (land = () => r(tree))))
    await finish()
    expect(screen.getByRole('status')).toHaveTextContent('Indexing…')
    expect(screen.queryByRole('table')).toBeNull()
    await act(async () => land())
    expect(screen.queryByRole('status')).toBeNull()
    // A later read is not indexing's.
    rollupMock.mockReturnValue(new Promise(() => {}))
    pick('14d')
    expect(screen.queryByRole('status')).toBeNull()
  })

  it('stays live when an earlier answer of indexing lands late', async () => {
    await open()
    let late = () => {}
    statusMock.mockImplementationOnce(() => new Promise((r) => (late = () => r('indexing'))))
    storeChanged()
    statusMock.mockResolvedValue('live')
    // Both land before React renders, so the listener is still there for the late one.
    await act(async () => {
      listeners.forEach((listener) => listener())
      await Promise.resolve()
      late()
    })
    await flush()
    expect(screen.queryByRole('status')).toBeNull()
  })

  it('neither asks nor listens while hidden, and asks again when shown', async () => {
    const { rerender } = await open()
    rerender(<AuditView hidden onBack={() => {}} />)
    await flush()
    expect(listeners).toHaveLength(0)
    expect(statusMock).toHaveBeenCalledTimes(1)
    statusMock.mockResolvedValue('live')
    rerender(<AuditView hidden={false} onBack={() => {}} />)
    await flush()
    expect(statusMock).toHaveBeenCalledTimes(2)
    expect(screen.queryByRole('status')).toBeNull()
  })

  it('reads only once the engine has answered, so no rollup is older than its answer', async () => {
    let answer = () => {}
    statusMock.mockImplementation(() => new Promise((r) => (answer = () => r('live'))))
    await open()
    expect([reads(), performanceMock.mock.calls.length]).toEqual([0, 0])
    await act(async () => answer())
    await flush()
    expect([reads(), performanceMock.mock.calls.length]).toEqual([1, 1])
  })

  it('asks only once it is listening, so the change that ends indexing is not missed', async () => {
    let listen = () => {}
    vi.mocked(onStoreChanged).mockImplementation(
      () => new Promise((r) => (listen = () => r(() => {}))),
    )
    await open()
    expect(statusMock).not.toHaveBeenCalled()
    await act(async () => listen())
    expect(statusMock).toHaveBeenCalledTimes(1)
  })

  /** Indexing has ended over an empty rollup, and the reread it started is not in yet. */
  const rereading = async () => {
    rollupMock.mockResolvedValue(empty)
    const view = await open()
    const reread = { land: () => {}, fail: () => {} }
    rollupMock.mockImplementation(
      () =>
        new Promise((resolve, reject) => {
          reread.land = () => resolve(tree)
          reread.fail = () => reject('database is locked')
        }),
    )
    await finish()
    return { ...view, reread }
  }
  const stillIndexing = () => {
    expect(screen.getByRole('status')).toHaveTextContent('Indexing…')
    expect(screen.queryByRole('table')).toBeNull()
  }

  it('keeps saying so through a GitHub refresh during that reread', async () => {
    const { reread } = await rereading()
    fireEvent.click(screen.getByRole('button', { name: 'Refresh GitHub' }))
    await flush()
    stillIndexing()
    // The read in flight lands behind the version, and the one queued after it is current.
    await act(async () => reread.land())
    await act(async () => reread.land())
    expect(screen.queryByRole('status')).toBeNull()
    expect(tableRows()).toEqual(['acme/web', 'acme/api', 'Unlinked'])
  })

  it('keeps saying so when left and reopened during that reread', async () => {
    const { rerender } = await rereading()
    rerender(<AuditView hidden onBack={() => {}} />)
    rerender(<AuditView hidden={false} onBack={() => {}} />)
    await flush()
    stillIndexing()
  })

  it('shows a failed reread of an empty rollup as its error alone', async () => {
    const { reread } = await rereading()
    await act(async () => reread.fail())
    expect(screen.getByRole('alert')).toHaveTextContent('database is locked')
    expect(screen.queryByRole('status')).toBeNull()
    expect(screen.queryByRole('table')).toBeNull()
    expect(screen.queryByRole('tab')).toBeNull()
  })

  it('reports a failed status read, claiming neither indexing nor no data', async () => {
    rollupMock.mockResolvedValue(empty)
    await open()
    statusMock.mockRejectedValue('ipc closed')
    storeChanged()
    await flush()
    expect(screen.getByRole('alert')).toHaveTextContent('Status read failed: ipc closed')
    expect(screen.queryByRole('status')).toBeNull()
    expect(screen.queryByRole('tab')).toBeNull()
    expect(reads()).toBe(1)
    // The next store change asks again.
    rollupMock.mockResolvedValue(tree)
    await finish()
    expect(screen.queryByRole('alert')).toBeNull()
    expect(reads()).toBe(2)
    expect(tableRows()).toEqual(['acme/web', 'acme/api', 'Unlinked'])
  })

  it('still reads when the first status read fails', async () => {
    statusMock.mockRejectedValue('ipc closed')
    await open()
    expect(screen.getByRole('alert')).toHaveTextContent('Status read failed: ipc closed')
    expect(tableRows()).toEqual(['acme/web', 'acme/api', 'Unlinked'])
  })

  it('shows a failed read as its error alone', async () => {
    rollupMock.mockRejectedValue('strate did not start')
    await open()
    expect(screen.getByRole('alert')).toHaveTextContent('strate did not start')
    expect(screen.queryByRole('status')).toBeNull()
  })
})

describe('controls', () => {
  it('start on the last 7 local days and every repo', async () => {
    await show()
    expect(lastFilter()).toEqual({
      from: '2026-10-07',
      to: '2026-10-13',
      repos: [],
    })
    expect(screen.getByRole('radio', { name: '7d' })).toHaveAttribute('aria-checked', 'true')
    expect(chip('All repos')).toHaveAttribute('aria-pressed', 'true')
  })

  it('switch the range to 14 or 30 days', async () => {
    await show()
    pick('14d')
    expect(lastFilter()).toMatchObject({ from: '2026-09-30', to: '2026-10-13' })
    pick('30d')
    expect(lastFilter()).toMatchObject({ from: '2026-09-14', to: '2026-10-13' })
  })

  it('take a custom range from the date picker, starting from the current one', async () => {
    await show()
    pick('Custom')
    expect(lastFilter()).toMatchObject({ from: '2026-10-07', to: '2026-10-13' })
    fireEvent.click(screen.getByRole('button', { name: /October 7, 2026 – October 13, 2026/ }))
    fireEvent.click(await screen.findByRole('button', { name: /October 1st, 2026/ }))
    expect(lastFilter()).toMatchObject({ from: '2026-10-01' })
    fireEvent.click(screen.getByRole('button', { name: /October 3rd, 2026/ }))
    expect(lastFilter()).toMatchObject({ from: '2026-10-01', to: '2026-10-03' })
  })

  it('keep the custom range when the picker is cleared', async () => {
    await show()
    pick('Custom')
    fireEvent.click(screen.getByRole('button', { name: /October 7, 2026 – October 13, 2026/ }))
    const oct7 = () => screen.getByRole('button', { name: /October 7th, 2026/ })
    await screen.findByRole('grid', { name: /October 2026/ })
    fireEvent.click(oct7())
    expect(lastFilter()).toMatchObject({ from: '2026-10-07', to: '2026-10-07' })
    // A one-day range picked again clears the picker; the filter keeps its last range.
    fireEvent.click(oct7())
    expect(lastFilter()).toMatchObject({ from: '2026-10-07', to: '2026-10-07' })
    expect(
      screen.getByRole('button', { name: /October 7, 2026 – October 7, 2026/ }),
    ).toBeInTheDocument()
  })

  it("list the read's repos as chips, then Unlinked, with All repos first", async () => {
    await show()
    expect(
      chips()
        .getAllByRole('button')
        .map((b) => b.textContent),
    ).toEqual(['All repos', 'acme/api', 'acme/web', 'Unlinked'])
  })

  it('keep the repo chips in a popover, closed until its button is clicked', async () => {
    await show()
    expect(screen.queryByRole('group', { name: 'Repos' })).toBeNull()
    fireEvent.click(reposButton())
    const popover = screen.getByRole('dialog', { name: 'Filter by repo' })
    expect(popover).toContainElement(screen.getByRole('group', { name: 'Repos' }))
    fireEvent.keyDown(popover, { key: 'Escape' })
    expect(screen.queryByRole('group', { name: 'Repos' })).toBeNull()
  })

  it('count the repos shown on the popover button: all of them, or the ones picked', async () => {
    await show()
    // acme/api, acme/web and Unlinked.
    expect(reposButton()).toHaveTextContent('Repos (3)')
    expect(reposButton()).not.toHaveClass('border-accent')
    fireEvent.click(chip('acme/web'))
    // The popover stays open, to pick more than one.
    expect(screen.getByRole('group', { name: 'Repos' })).toBeInTheDocument()
    expect(reposButton()).toHaveTextContent('Repos (1)')
    expect(reposButton()).toHaveClass('border-accent')
    fireEvent.click(chip('Unlinked'))
    expect(reposButton()).toHaveTextContent('Repos (2)')
    fireEvent.click(chip('All repos'))
    expect(reposButton()).toHaveTextContent('Repos (3)')
    expect(reposButton()).not.toHaveClass('border-accent')
  })

  it('leave the count off the popover button until the first rollup lists the repos', () => {
    rollupMock.mockReturnValue(new Promise(() => {}))
    render(<AuditView hidden={false} onBack={() => {}} />)
    expect(screen.getByRole('button', { name: /^Repos/ })).toHaveTextContent(/^Repos$/)
  })

  it('cut a long slug off inside its chip, with the whole of it as the title', async () => {
    await show()
    expect(chip('acme/web')).toHaveClass('max-w-full', 'truncate')
    expect(chip('acme/web')).toHaveAttribute('title', 'acme/web')
  })

  it('filter to any repos picked, Unlinked as the empty slug, All repos for every one', async () => {
    await show()
    fireEvent.click(chip('acme/web'))
    expect(lastFilter()).toMatchObject({ repos: ['acme/web'] })
    expect(chip('All repos')).toHaveAttribute('aria-pressed', 'false')
    expect(chip('acme/web')).toHaveAttribute('aria-pressed', 'true')
    fireEvent.click(chip('Unlinked'))
    expect(lastFilter()).toMatchObject({ repos: ['acme/web', ''] })
    fireEvent.click(chip('acme/web'))
    expect(lastFilter()).toMatchObject({ repos: [''] })
    const before = reads()
    fireEvent.click(chip('All repos'))
    // Every repo was read at open, so it comes from the cache.
    expect(reads()).toBe(before)
    expect(chip('All repos')).toHaveAttribute('aria-pressed', 'true')
    expect(chip('Unlinked')).toHaveAttribute('aria-pressed', 'false')
  })

  it('fall back to every repo when the last picked one is unpicked, or All repos is clicked again', async () => {
    await show()
    fireEvent.click(chip('acme/api'))
    fireEvent.click(chip('acme/api'))
    expect(chip('All repos')).toHaveAttribute('aria-pressed', 'true')
    expect(chip('acme/api')).toHaveAttribute('aria-pressed', 'false')
    fireEvent.click(chip('All repos'))
    expect(chip('All repos')).toHaveAttribute('aria-pressed', 'true')
  })

  it('offer the range and the measure each as a named single-choice group', async () => {
    await show()
    const names = (group: string) =>
      within(screen.getByRole('radiogroup', { name: group }))
        .getAllByRole('radio')
        .map((r) => r.textContent)
    expect(names('Range')).toEqual(['7d', '14d', '30d', 'Custom'])
    expect(names('Measure')).toEqual(['$', 'Hours'])
  })

  it('keep the range and measure when their pressed item is clicked again', async () => {
    await show()
    pick('7d')
    expect(screen.getByRole('radio', { name: '7d' })).toHaveAttribute('aria-checked', 'true')
    pick('$')
    expect(screen.getByRole('radio', { name: '$' })).toHaveAttribute('aria-checked', 'true')
  })

  it('keep the last rollup on screen, marked busy, while a new filter is read', async () => {
    await show()
    const lands: (() => void)[] = []
    rollupMock.mockImplementation(() => new Promise((r) => lands.push(() => r(tree))))
    pick('14d')
    expect(screen.getByRole('main')).toHaveAttribute('aria-busy', 'true')
    expect(tableRows()).toEqual(['acme/web', 'acme/api', 'Unlinked'])
    await act(async () => lands.forEach((land) => land()))
    expect(screen.getByRole('main')).toHaveAttribute('aria-busy', 'false')
  })

  it('drop the busy mark and the last filter’s tree when the new filter fails to read', async () => {
    await show()
    rollupMock.mockRejectedValue('bad day')
    pick('14d')
    await flush()
    expect(screen.getByRole('alert')).toHaveTextContent('bad day')
    expect(screen.getByRole('main')).toHaveAttribute('aria-busy', 'false')
    // The last filter's figures would read as this one's.
    expect(screen.queryByRole('table')).toBeNull()
    expect(screen.getByRole('button', { name: 'Export CSV' })).toBeDisabled()
  })

  it('have no Group by picker: every dimension is a column of the one tree', async () => {
    await show()
    expect(screen.queryByRole('combobox')).toBeNull()
    expect(screen.queryByText(/Group by/)).toBeNull()
  })
})

describe('performance', () => {
  /** A tile's value, then its delta and hint, as text. */
  const tile = (label: string) =>
    [...(screen.getByText(label, { selector: 'dt' }).closest('dl') as HTMLElement).children]
      .slice(1)
      .map((d) => d.textContent)
  const perfCalls = () => performanceMock.mock.calls.map(([f]) => f)

  it('has a tab of its own: outcome, agents, bottleneck, then waste', async () => {
    await show()
    await flush()
    openTab('Performance')
    const sections = within(screen.getByRole('tabpanel', { name: 'Performance' }))
      .getAllByRole('heading', { level: 2 })
      .map((h) => h.textContent)
    expect(sections).toEqual(['Outcome', 'Agents & models', 'Bottleneck', 'Waste & rework'])
  })

  it('takes only the median elapsed from the rollup, the other range figures from the days', async () => {
    await show()
    await flush()
    expect(tile('Median elapsed')).toEqual(['1d 4h', 'range: first window to close'])
    expect(tile('$ per closed issue')).toEqual(['$—'])
    expect(tile('Issues closed')).toEqual(['0', 'completed only'])
  })

  it('has no Headline section: the KPI tiles carry its figures', async () => {
    await show()
    expect(screen.queryByRole('region', { name: 'Headline' })).toBeNull()
  })

  it('reads once on show under the range and repo, and never on a store change', async () => {
    await show()
    await flush()
    expect(perfCalls()).toEqual([
      expect.objectContaining({ from: '2026-10-07', to: '2026-10-13', repos: [] }),
    ])
    storeChanged()
    await flush()
    expect(performanceMock).toHaveBeenCalledOnce()
  })

  it('reads nothing while hidden, and rereads each time it is shown again', async () => {
    const { rerender } = render(<AuditView hidden onBack={() => {}} />)
    await flush()
    expect(performanceMock).not.toHaveBeenCalled()
    rerender(<AuditView hidden={false} onBack={() => {}} />)
    await flush()
    rerender(<AuditView hidden onBack={() => {}} />)
    rerender(<AuditView hidden={false} onBack={() => {}} />)
    await flush()
    expect(performanceMock).toHaveBeenCalledTimes(2)
  })

  it('follows the repo chips and range, but not the measure', async () => {
    await show()
    await flush()
    pick('Hours')
    await flush()
    expect(performanceMock).toHaveBeenCalledOnce()
    fireEvent.click(chip('acme/web'))
    await flush()
    pick('14d')
    await flush()
    expect(perfCalls().slice(1)).toEqual([
      expect.objectContaining({ from: '2026-10-07', repos: ['acme/web'] }),
      expect.objectContaining({ from: '2026-09-30', repos: ['acme/web'] }),
    ])
  })

  it('rereads after a GitHub refresh', async () => {
    await show()
    await flush()
    fireEvent.click(screen.getByRole('button', { name: 'Refresh GitHub' }))
    await flush()
    expect(performanceMock).toHaveBeenCalledTimes(2)
  })

  it('marks only the last filter’s performance figures busy while its own read is out', async () => {
    await show()
    await flush()
    const lands: (() => void)[] = []
    performanceMock.mockImplementation(() => new Promise((r) => lands.push(() => r(perf))))
    pick('14d')
    await flush()
    // The rollup has landed, so the table is this filter's; the performance figures are not yet.
    const busy = (el: HTMLElement) => el.closest('[aria-busy="true"]')
    const kpi = () => screen.getByText('Issues closed', { selector: 'dt' })
    expect(screen.getByRole('main')).toHaveAttribute('aria-busy', 'false')
    expect(busy(kpi())).not.toBeNull()
    expect(busy(region('Breakdown'))).toBeNull()
    openTab('Performance')
    expect(busy(region('Outcome'))).not.toBeNull()
    openTab('Spend')
    await act(async () => lands.forEach((land) => land()))
    expect(busy(kpi())).toBeNull()
    openTab('Performance')
    expect(busy(region('Outcome'))).toBeNull()
  })

  it('leaves the busy mark to the whole view while the rollup is still being read', async () => {
    await show()
    await flush()
    rollupMock.mockImplementation(() => new Promise(() => {}))
    performanceMock.mockImplementation(() => new Promise(() => {}))
    pick('14d')
    // One mark only: a second one inside it would dim the figures twice.
    expect(document.querySelectorAll('[aria-busy="true"]')).toHaveLength(1)
    expect(screen.getByRole('main')).toHaveAttribute('aria-busy', 'true')
  })

  it('reports a failed read and still shows the spend tree', async () => {
    performanceMock.mockRejectedValue('bad day: 2026-13-01')
    await show()
    await flush()
    expect(screen.getByRole('alert')).toHaveTextContent('bad day: 2026-13-01')
    expect(region('Breakdown')).toBeInTheDocument()
    openTab('Performance')
    // The report is above the tabs, so it stays; there is nothing to show under it.
    expect(screen.getByRole('alert')).toHaveTextContent('bad day: 2026-13-01')
    expect(screen.queryByRole('region', { name: 'Outcome' })).toBeNull()
  })

  it('notes that cloud spend is not counted, only when it applies', async () => {
    await show()
    await flush()
    expect(screen.queryByText(/Cloud sessions/)).not.toBeInTheDocument()
    rollupMock.mockResolvedValue({ ...tree, headline: headline({ cloudUncounted: true }) })
    pick('14d')
    await flush()
    // Both tabs show $ it is missing from.
    for (const name of ['Spend', 'Performance']) {
      openTab(name)
      const panel = within(screen.getByRole('tabpanel', { name }))
      expect(panel.getByText(/Cloud sessions are not counted/)).toBeInTheDocument()
    }
  })

  it('warns about repos with no GitHub data', async () => {
    rollupMock.mockResolvedValue({
      ...tree,
      githubErrors: [{ repo: 'acme/web', error: 'gh: not logged in' }],
    })
    render(<AuditView hidden={false} onBack={() => {}} />)
    expect(await screen.findByRole('alert')).toHaveTextContent('acme/web: gh: not logged in')
  })

  it('says each GitHub error once, in a list the keyboard can reach and scroll', async () => {
    const long = `bad gh response:\n${'lorem '.repeat(200)}end`
    rollupMock.mockResolvedValue({
      ...tree,
      githubErrors: [
        { repo: 'api', error: long },
        ...['a', 'b', 'c', 'd', 'e'].map((repo) => ({ repo, error: 'gh: not logged in' })),
      ],
    })
    render(<AuditView hidden={false} onBack={() => {}} />)
    const alert = await screen.findByRole('alert')
    const list = within(alert).getByRole('list', { name: 'GitHub errors' })
    const items = within(list).getAllByRole('listitem')
    expect(items.map((i) => i.textContent)).toEqual([
      '5 repos (a, b, c and 2 more): gh: not logged in',
      `api: ${long}`,
    ])
    // Capped, so it cannot fill the window; scrolled, so nothing of it is lost.
    expect(list).toHaveClass('max-h-24', 'overflow-y-auto')
    expect(list).toHaveAttribute('tabindex', '0')
    // The description is a <p>, which cannot hold a list.
    expect(list.closest('p')).toBeNull()
  })
})

describe('tabs', () => {
  it('are Spend, shown first, then Performance, one panel at a time', async () => {
    await show()
    await flush()
    const tabs = within(screen.getByRole('main')).getAllByRole('tab')
    expect(tabs.map((t) => t.textContent)).toEqual(['Spend', 'Performance'])
    expect(tab('Spend')).toHaveAttribute('aria-selected', 'true')
    // The tab names the panel; a heading would say it twice and push the table down.
    expect(screen.queryByRole('heading', { name: 'Spend' })).toBeNull()
    expect(screen.getByRole('tabpanel')).toBe(screen.getByRole('tabpanel', { name: 'Spend' }))
    openTab('Performance')
    expect(tab('Performance')).toHaveAttribute('aria-selected', 'true')
    expect(screen.getByRole('tabpanel')).toBe(screen.getByRole('tabpanel', { name: 'Performance' }))
    expect(screen.queryByRole('region', { name: 'Breakdown' })).toBeNull()
  })

  it('put the four KPI tiles, the daily chart, then the table on Spend', async () => {
    await show()
    await flush()
    const spend = screen.getByRole('tabpanel', { name: 'Spend' })
    const labels = [...spend.querySelectorAll('dt')]
    expect(labels.map((l) => l.textContent)).toEqual([
      '$ per closed issue',
      '$ per merged PR',
      'Issues closed',
      'Median elapsed',
    ])
    const order = [labels[3] as HTMLElement, region('Per day'), region('Breakdown')]
    order.slice(1).forEach((el, i) => {
      const before = order[i] as HTMLElement
      expect(before.compareDocumentPosition(el)).toBe(Node.DOCUMENT_POSITION_FOLLOWING)
    })
  })

  it('keep the table as it was, rows expanded, across a visit to Performance', async () => {
    await show()
    fireEvent.click(screen.getByRole('button', { name: 'Expand repo acme/web' }))
    openTab('Performance')
    openTab('Spend')
    expect(tableRows()).toEqual(['acme/web', '#10 Epic', '#13 Guess', 'acme/api', 'Unlinked'])
  })

  it('keep the tab picked while Audit is hidden', async () => {
    const { rerender } = await show()
    openTab('Performance')
    rerender(<AuditView hidden onBack={() => {}} />)
    rerender(<AuditView hidden={false} onBack={() => {}} />)
    expect(tab('Performance')).toHaveAttribute('aria-selected', 'true')
  })

  it('show the row detail on Spend only, where its row is, and bring it back', async () => {
    await show()
    fireEvent.click(rowButton('acme/api'))
    openTab('Performance')
    expect(screen.queryByRole('complementary', { name: 'Row detail' })).toBeNull()
    openTab('Spend')
    const detail = screen.getByRole('complementary', { name: 'Row detail' })
    fireEvent.click(within(detail).getByRole('button', { name: 'Close row detail' }))
    expect(rowButton('acme/api')).toHaveFocus()
  })
})

describe('GitHub refresh', () => {
  const refreshButton = () => screen.getByRole('button', { name: /^Refresh(ing…| GitHub)$/ })

  it('never asks on its own: not on show, window focus or showing again', async () => {
    const { rerender } = await show()
    act(() => void window.dispatchEvent(new Event('focus')))
    rerender(<AuditView hidden onBack={() => {}} />)
    rerender(<AuditView hidden={false} onBack={() => {}} />)
    await flush()
    expect(refreshMock).not.toHaveBeenCalled()
  })

  it('is busy until the refresh is stored, then rereads the rollup and the row once', async () => {
    await show()
    fireEvent.click(rowButton('acme/api'))
    await flush()
    let stored!: () => void
    refreshMock.mockReturnValue(new Promise((r) => (stored = r)))
    fireEvent.click(refreshButton())
    expect(refreshMock).toHaveBeenCalledOnce()
    expect(refreshButton()).toHaveTextContent('Refreshing…')
    expect(refreshButton()).toBeDisabled()
    await flush()
    expect([reads(), timelineMock.mock.calls.length]).toEqual([1, 1])
    await act(async () => stored())
    await flush()
    expect(refreshButton()).toHaveTextContent('Refresh GitHub')
    expect(refreshButton()).toBeEnabled()
    expect([reads(), timelineMock.mock.calls.length]).toEqual([2, 2])
  })

  it('reports a failure, rereads nothing, and clears the report on the next try', async () => {
    await show()
    await flush()
    let fail!: (e: string) => void
    refreshMock.mockReturnValueOnce(new Promise((_, reject) => (fail = reject)))
    fireEvent.click(refreshButton())
    await act(async () => fail('no engine'))
    await flush()
    expect(screen.getByRole('alert')).toHaveTextContent('GitHub refresh failed: no engine')
    expect(refreshButton()).toBeEnabled()
    expect(reads()).toBe(1)
    fireEvent.click(refreshButton())
    await flush()
    expect(screen.queryByRole('alert')).toBeNull()
  })

  it('recomputes no chart, table or performance view while it is busy', async () => {
    await show()
    await flush()
    refreshMock.mockReturnValue(new Promise(() => {}))
    const charts = vi.mocked(dailyChart).mock.calls.length
    const cells = vi.mocked(compact).mock.calls.length
    const sums = vi.mocked(totals).mock.calls.length
    expect(sums).toBeGreaterThan(0)
    fireEvent.click(refreshButton())
    expect(refreshButton()).toBeDisabled()
    expect(vi.mocked(dailyChart).mock.calls.length).toBe(charts)
    expect(vi.mocked(compact).mock.calls.length).toBe(cells)
    expect(vi.mocked(totals).mock.calls.length).toBe(sums)
  })
})

describe('daily chart', () => {
  it("stacks $ by the tree's top rows, a row per day of the range, from the tree's own read", async () => {
    await show()
    await flush()
    expect(within(region('Per day')).getByRole('columnheader', { name: 'Day' })).toBeInTheDocument()
    expect(reads()).toBe(1)
    const rows = chartRows()
    expect(rows).toHaveLength(7)
    expect(rows.at(-3)?.slice(1)).toEqual(['—', '—', '$9.00'])
    expect(rows.at(-2)?.slice(1)).toEqual(['$2.50', '$1.00', '—'])
    expect(rows.at(-1)?.slice(1)).toEqual(['$4.00', '—', '—'])
  })

  it('follows the $ / hours toggle, hours being agent-hours', async () => {
    await show()
    expect(within(region('Per day')).getByRole('heading')).toHaveTextContent(
      '$ per day, stacked by repo',
    )
    pick('Hours')
    expect(within(region('Per day')).getByRole('heading')).toHaveTextContent(
      'Agent-hours per day, stacked by repo',
    )
    expect(chartRows().at(-2)?.slice(1)).toEqual(['3h', '30m', '—'])
  })

  it('charts the rows of the filtered tree, so a repo picked charts what its tree shows', async () => {
    // A unit of acme/web whose director sits under acme/ops: the tree shows its $ there.
    const ops = node('repo', 'acme/ops', { costUsd: 3, byDay: [slice('2026-10-13', 3)] })
    rollupMock.mockImplementation((f) =>
      Promise.resolve(f.repos.length ? audit([ops], { repos: tree.repos }) : tree),
    )
    await show()
    fireEvent.click(chip('acme/web'))
    await flush()
    expect(chartRows().at(-1)?.slice(1)).toEqual(['$3.00'])
    expect(within(region('Per day')).getByRole('list', { name: 'Legend' })).toHaveTextContent(
      /^acme\/ops$/,
    )
  })
})

describe('tree table', () => {
  it('has a column for every spec metric, agent-hours marked as wall time', async () => {
    await show()
    const headers = within(region('Breakdown'))
      .getAllByRole('columnheader')
      .map((h) => h.textContent)
    expect(headers).toEqual([
      'Name',
      'Elapsed',
      'Active',
      'Agent-hours (wall)',
      'Waiting on you',
      '$',
      'By day',
      'By role',
      'By model',
      'Tokens',
      'Sessions',
      'Agents',
      'Peer messages',
      'Progress',
    ])
  })

  it('shows each metric on its row', async () => {
    await show()
    const api = within(tableRow(/acme\/api/))
      .getAllByRole('cell')
      .map((c) => c.textContent)
    // The name carries its level badge; the breakdown cells draw bars, with no text.
    expect(api).toEqual([
      'Level 1, acme/apirepo',
      '1h 30m',
      '0m',
      '30m',
      '30m',
      '$1.00',
      '',
      '',
      '',
      '4.5k',
      '3',
      '5',
      '4',
      '—',
    ])
  })

  it('puts Unlinked last, whichever way a column sorts', async () => {
    await show()
    expect(tableRows()).toEqual(['acme/web', 'acme/api', 'Unlinked'])
    sortBy('$')
    expect(tableRows().at(-1)).toBe('Unlinked')
    sortBy('$')
    expect(tableRows().at(-1)).toBe('Unlinked')
    sortBy('Name')
    expect(tableRows()).toEqual(['acme/api', 'acme/web', 'Unlinked'])
  })

  it('sorts by elapsed, agent-hours, peer messages and progress, a missing value lowest', async () => {
    await show()
    sortBy('Elapsed')
    expect(tableRows()).toEqual(['acme/api', 'acme/web', 'Unlinked'])
    sortBy('Agent-hours (wall)')
    expect(tableRows()).toEqual(['acme/web', 'acme/api', 'Unlinked'])
    sortBy('Peer messages')
    expect(tableRows()).toEqual(['acme/api', 'acme/web', 'Unlinked'])
    fireEvent.click(screen.getByRole('button', { name: 'Expand repo acme/web' }))
    sortBy('Progress')
    expect(tableRows().slice(1, 3)).toEqual(['#10 Epic', '#13 Guess'])
    sortBy('Progress')
    expect(tableRows().slice(1, 3)).toEqual(['#13 Guess', '#10 Epic'])
  })

  it('expands a row into its children', async () => {
    await show()
    fireEvent.click(screen.getByRole('button', { name: 'Expand repo acme/web' }))
    fireEvent.click(screen.getByRole('button', { name: 'Expand epic #10 Epic' }))
    expect(tableRows()).toEqual([
      'acme/web',
      '#10 Epic',
      '#11 Fix',
      '#13 Guess',
      'acme/api',
      'Unlinked',
    ])
  })

  it('marks issues with no GitHub data, open elapsed and unpriced $, and agent-hours as measured', async () => {
    await show()
    fireEvent.click(screen.getByRole('button', { name: 'Expand repo acme/web' }))
    const guess = within(tableRow(/#13 Guess/))
    expect(guess.getByText('no GitHub')).toBeInTheDocument()
    expect(within(tableRow(/#10 Epic/)).queryByText('no GitHub')).toBeNull()
    const web = within(tableRow(/^Level 1, acme\/web/))
      .getAllByRole('cell')
      .map((c) => c.textContent)
    // Background agent-hours are measured like foreground ones: no estimate marker (#60).
    expect(web[3]).toBe('4h 0m')
    expect(screen.queryByText(/≈/)).toBeNull()
    expect(web[5]).toBe('$6.50 +2 unpriced')
    const epic = within(tableRow(/#10 Epic/))
      .getAllByRole('cell')
      .map((c) => c.textContent)
    expect(epic[1]).toBe('2d 0h · open')
    expect(epic.at(-1)).toBe('1/2')
  })

  it('selects a row by its path', async () => {
    await show()
    fireEvent.click(screen.getByRole('button', { name: 'Expand repo acme/web' }))
    fireEvent.click(screen.getByRole('button', { name: 'Expand epic #10 Epic' }))
    const fix = () => screen.getByRole('button', { name: '#11 Fix' })
    expect(fix()).toHaveAttribute('aria-pressed', 'false')
    fireEvent.click(fix())
    expect(fix()).toHaveAttribute('aria-pressed', 'true')
    expect(rowButton('acme/web')).toHaveAttribute('aria-pressed', 'false')
  })

  it('draws By day over the range and the splits on the measure the chart uses', async () => {
    await show()
    const web = within(tableRow(/^Level 1, acme\/web/))
    const days = ['2026-10-07', '2026-10-08', '2026-10-09', '2026-10-10', '2026-10-11']
    const quiet = days.map((d) => `${shortDay(d)} $0.00`).join(', ')
    expect(web.getByRole('img', { name: /^By day/ })).toHaveAccessibleName(
      `By day: ${quiet}, ${shortDay('2026-10-12')} $2.50, ${shortDay('2026-10-13')} $4.00`,
    )
    expect(web.getByText('implementer 62%')).toBeInTheDocument()
    pick('Hours')
    expect(web.getByRole('img', { name: /^By role/ })).toHaveAccessibleName(
      'By role: implementer 4h (100%)',
    )
    expect(web.getByRole('img', { name: /^By model/ })).toHaveAccessibleName(
      'By model: model-a 4h (100%)',
    )
  })

  it('lets no row be picked while a new filter is read over the old tree', async () => {
    await show()
    rollupMock.mockImplementation(() => new Promise(() => {}))
    pick('14d')
    expect(rowButton('acme/web')).toHaveAttribute('aria-disabled', 'true')
  })

  it('drops the selection once its row is gone from the new rollup', async () => {
    rollupMock.mockImplementation((f) =>
      Promise.resolve(
        f.repos.length ? audit(tree.root.children.filter((n) => n.key === f.repos[0])) : tree,
      ),
    )
    await show()
    fireEvent.click(rowButton('acme/web'))
    expect(screen.getByRole('complementary', { name: 'Row detail' })).toBeInTheDocument()
    fireEvent.click(chip('acme/api'))
    await within(region('Breakdown')).findByRole('button', { name: 'acme/api' })
    await vi.waitFor(() => expect(tableRows()).toEqual(['acme/api']))
    expect(screen.queryByRole('complementary', { name: 'Row detail' })).toBeNull()
  })
})

describe('row detail', () => {
  const detail = () => screen.getByRole('complementary', { name: 'Row detail' })
  const selectFix = () => {
    fireEvent.click(screen.getByRole('button', { name: 'Expand repo acme/web' }))
    fireEvent.click(screen.getByRole('button', { name: 'Expand epic #10 Epic' }))
    fireEvent.click(screen.getByRole('button', { name: '#11 Fix' }))
  }

  it('is closed, and reads nothing, until a row is selected', async () => {
    await show()
    expect(screen.queryByRole('complementary', { name: 'Row detail' })).toBeNull()
    expect(timelineMock).not.toHaveBeenCalled()
  })

  it('docks at 38% under the table and shows the timeline of the selected row', async () => {
    await show()
    selectFix()
    expect(await within(detail()).findByText('#11 closed')).toBeInTheDocument()
    expect(timelineMock).toHaveBeenLastCalledWith(
      { from: '2026-10-07', to: '2026-10-13', repos: [] },
      [
        ['repo', 'acme/web'],
        ['epic', '10'],
        ['issue', '11'],
      ],
    )
    expect(within(detail()).getByRole('heading', { name: '#11 Fix' })).toBeInTheDocument()
    expect(within(detail()).getAllByText('Oct 12').length).toBeGreaterThan(0)
    expect(screen.getByTestId('panel-audit-detail')).toHaveAttribute('data-default-size', '38%')
    expect(screen.getByTestId('panel-audit-detail')).toContainElement(detail())
  })

  it('scrolls its timeline in a keyboard-reachable region named by its heading', async () => {
    await show()
    selectFix()
    await within(detail()).findByText('#11 closed')
    const scroller = within(detail()).getByRole('region', { name: '#11 Fix' })
    expect(scroller).toHaveAttribute('tabindex', '0')
    expect(scroller).toContainElement(within(detail()).getByText('#11 closed'))
  })

  it('says its agent time is non-idle, unlike the wall time of the table column', async () => {
    await show()
    selectFix()
    expect((await within(detail()).findAllByText('Agent (non-idle)')).length).toBeGreaterThan(0)
  })

  it('names each span kind in its legend: active, wait, then agent', async () => {
    await show()
    selectFix()
    await within(detail()).findAllByText('Agent (non-idle)')
    for (const label of ['Active', 'Waiting on you']) {
      expect(within(detail()).getAllByText(label).length).toBeGreaterThan(0)
    }
  })

  it('follows the selection to another row', async () => {
    await show()
    selectFix()
    fireEvent.click(screen.getByRole('button', { name: '#13 Guess' }))
    expect(within(detail()).getByRole('heading', { name: '#13 Guess' })).toBeInTheDocument()
    await act(() => Promise.resolve())
    expect(timelineMock.mock.lastCall?.[1]).toEqual([
      ['repo', 'acme/web'],
      ['issue', '13'],
    ])
  })

  const esc = () => fireEvent.keyDown(document.activeElement as Element, { key: 'Escape' })
  const noDetail = () =>
    expect(screen.queryByRole('complementary', { name: 'Row detail' })).toBeNull()

  /** The timeline's scroll box, a stop of the keyboard's. */
  const timeline = () => within(detail()).getByRole('region', { name: '#11 Fix' })
  const fix = () => screen.getByRole('button', { name: '#11 Fix' })

  it('closes on Esc from the timeline, focus on its row', async () => {
    await show()
    selectFix()
    timeline().focus()
    esc()
    noDetail()
    expect(fix()).toHaveFocus()
  })

  it('closes on Esc from elsewhere and leaves focus there', async () => {
    await show()
    selectFix()
    reposButton().focus()
    // A trip through the row and back would scroll the page to the row.
    const moved = vi.fn()
    document.addEventListener('focusin', moved)
    esc()
    document.removeEventListener('focusin', moved)
    noDetail()
    expect(reposButton()).toHaveFocus()
    expect(moved).not.toHaveBeenCalled()
  })

  it('closes on Esc from the resize handle, which goes too, focus on its row', async () => {
    await show()
    selectFix()
    screen.getByRole('separator').focus()
    esc()
    noDetail()
    expect(fix()).toHaveFocus()
  })

  it('keeps focus on a row name when picking it closes and opens the detail', async () => {
    await show()
    selectFix()
    fix().focus()
    fireEvent.click(fix())
    noDetail()
    expect(fix()).toHaveFocus()
    fireEvent.click(fix())
    expect(detail()).toBeInTheDocument()
    expect(fix()).toHaveFocus()
  })

  it('keeps its detail through an Esc pressed while Audit is hidden', async () => {
    const { rerender } = await show()
    selectFix()
    rerender(<AuditView hidden onBack={() => {}} />)
    fireEvent.keyDown(document.body, { key: 'Escape' })
    rerender(<AuditView hidden={false} onBack={() => {}} />)
    expect(detail()).toBeInTheDocument()
    await flush()
  })

  it('leaves the first Esc to an open popover', async () => {
    await show()
    selectFix()
    fireEvent.click(reposButton())
    fireEvent.keyDown(screen.getByRole('dialog', { name: 'Filter by repo' }), { key: 'Escape' })
    expect(reposButton()).toHaveAttribute('aria-expanded', 'false')
    expect(detail()).toBeInTheDocument()
  })

  it('closes on Esc onto its row while a new filter is read, and stays there once it lands', async () => {
    await show()
    selectFix()
    let land = () => {}
    rollupMock.mockImplementation(
      () => new Promise((resolve) => (land = () => resolve(structuredClone(tree)))),
    )
    pick('14d')
    timeline().focus()
    esc()
    noDetail()
    expect(fix()).toHaveFocus()
    expect(fix()).toHaveAttribute('aria-disabled', 'true')
    await act(async () => land())
    expect(fix()).toHaveAttribute('aria-disabled', 'false')
    expect(fix()).toHaveFocus()
  })

  it('closes with its close button, or by selecting the row again', async () => {
    await show()
    selectFix()
    fireEvent.click(within(detail()).getByRole('button', { name: 'Close row detail' }))
    expect(screen.queryByRole('complementary', { name: 'Row detail' })).toBeNull()
    expect(screen.getByRole('button', { name: '#11 Fix' })).toHaveAttribute('aria-pressed', 'false')
    fireEvent.click(screen.getByRole('button', { name: '#11 Fix' }))
    expect(detail()).toBeInTheDocument()
    fireEvent.click(screen.getByRole('button', { name: '#11 Fix' }))
    expect(screen.queryByRole('complementary', { name: 'Row detail' })).toBeNull()
  })

  it('hands focus back to the selected row on close, or to the table when it is hidden', async () => {
    await show()
    selectFix()
    fireEvent.click(within(detail()).getByRole('button', { name: 'Close row detail' }))
    expect(screen.getByRole('button', { name: '#11 Fix' })).toHaveFocus()
    fireEvent.click(screen.getByRole('button', { name: '#11 Fix' }))
    fireEvent.click(screen.getByRole('button', { name: 'Collapse repo acme/web' }))
    fireEvent.click(within(detail()).getByRole('button', { name: 'Close row detail' }))
    expect(region('Breakdown')).toHaveFocus()
  })

  it('says so when the row has no activity in range', async () => {
    timelineMock.mockResolvedValue([])
    await show()
    selectFix()
    expect(await within(detail()).findByText('No activity in this range.')).toBeInTheDocument()
  })

  it('shows a failed read', async () => {
    timelineMock.mockRejectedValue('bad day: 2026-13-01')
    await show()
    selectFix()
    expect(await within(detail()).findByRole('alert')).toHaveTextContent('bad day: 2026-13-01')
  })
})

describe('export', () => {
  const exportButton = () => screen.getByRole('button', { name: 'Export CSV' })

  it('is off until a rollup is shown, and while a new filter is read', async () => {
    render(<AuditView hidden={false} onBack={() => {}} />)
    expect(exportButton()).toBeDisabled()
    await screen.findByRole('region', { name: 'Breakdown' })
    expect(exportButton()).toBeEnabled()
    rollupMock.mockImplementation(() => new Promise(() => {}))
    pick('14d')
    expect(exportButton()).toBeDisabled()
  })

  it('hands the whole tree under the filter to the app, which asks where to save it', async () => {
    await show()
    fireEvent.click(exportButton())
    await vi.waitFor(() => expect(writeMock).toHaveBeenCalledOnce())
    const [text, name] = writeMock.mock.calls[0] as [string, string]
    expect(name).toBe('strate-audit-2026-10-07_2026-10-13.csv')
    // Collapsed rows are in it too.
    const rows = text.split('\r\n')
    expect(rows[0]).toMatch(/^\uFEFFKind,Level 1,Level 2,Level 3,Path,GitHub,/)
    expect(rows.filter((r) => r.startsWith('issue,acme/web,#10 Epic,#11 Fix,'))).toHaveLength(1)
    expect(rows.filter((r) => r.startsWith('unlinked,Unlinked,'))).toHaveLength(1)
  })

  it('shows nothing when the save dialog is cancelled', async () => {
    writeMock.mockResolvedValue(false)
    await show()
    fireEvent.click(exportButton())
    await vi.waitFor(() => expect(writeMock).toHaveBeenCalledOnce())
    await act(() => Promise.resolve())
    expect(screen.queryByRole('alert')).toBeNull()
  })

  it('reports a failed write, and clears the report on the next export', async () => {
    writeMock.mockRejectedValueOnce('Access is denied. (os error 5)')
    await show()
    fireEvent.click(exportButton())
    expect(await screen.findByRole('alert')).toHaveTextContent(
      'Export failed: Access is denied. (os error 5)',
    )
    fireEvent.click(exportButton())
    await vi.waitFor(() => expect(screen.queryByRole('alert')).toBeNull())
  })
})

describe('scrolling', () => {
  it('scrolls once: the page clips, and the main area leaves scrolling to its panel', async () => {
    const { container } = await show()
    expect((container.firstElementChild as HTMLElement).className).toMatch(/\boverflow-hidden\b/)
    const main = screen.getByRole('main')
    expect(main.className).not.toMatch(/overflow|h-full/)
    expect(screen.getByTestId('panel-audit-main')).toContainElement(main)
  })
})

describe('control bar', () => {
  it('is the only bar: the Audit heading at its start, Back to live at its end, going back', async () => {
    const onBack = vi.fn()
    await show({ onBack })
    const heading = screen.getByRole('heading', { level: 1, name: 'Audit' })
    const bar = heading.parentElement as HTMLElement
    // The page's one banner: the live header is not drawn.
    expect(screen.getAllByRole('banner')).toEqual([bar])
    expect(bar.firstElementChild).toBe(heading)
    expect(within(bar).getByRole('radio', { name: '7d' })).toBeInTheDocument()
    expect(bar).toContainElement(reposButton())
    // One row at any width: what doesn't fit scrolls, so Back to live is never clipped away.
    expect(bar.className).not.toMatch(/flex-wrap/)
    expect(bar).toHaveClass('relative', 'overflow-x-auto', '*:shrink-0')
    expect(within(bar).getByRole('radio', { name: 'Hours' })).toBeInTheDocument()
    const buttons = within(bar)
      .getAllByRole('button')
      .map((b) => b.textContent)
    expect(buttons.slice(-3)).toEqual(['Refresh GitHub', 'Export CSV', 'Back to live'])
    fireEvent.click(screen.getByRole('button', { name: 'Back to live' }))
    expect(onBack).toHaveBeenCalledOnce()
  })
})

describe('keyboard focus', () => {
  const RING = ['focus-visible:ring-2', 'focus-visible:ring-inset', 'focus-visible:ring-ring']

  it('rings each place focus is sent to, and the scrolling timeline', async () => {
    await show()
    expect(screen.getByRole('heading', { level: 1, name: 'Audit' })).toHaveClass(...RING)
    // On top, since the table's sticky column would cover a ring of its own.
    const over = RING.map((c) => c.replace('visible:', 'visible:after:'))
    expect(region('Breakdown')).toHaveClass('relative', ...over)
    fireEvent.click(rowButton('acme/web'))
    const detail = screen.getByRole('complementary', { name: 'Row detail' })
    expect(await within(detail).findByRole('region', { name: 'acme/web' })).toHaveClass(...RING)
  })

  it('rings the Spend and Performance tabs inside their own box, like the other tabs', async () => {
    await show()
    for (const name of ['Spend', 'Performance'])
      expect(tab(name)).toHaveClass(...RING, 'focus-visible:ring-offset-0')
  })
})

describe('row detail close button', () => {
  it('names its icon in a tooltip', async () => {
    await show()
    fireEvent.click(rowButton('acme/web'))
    fireEvent.focus(screen.getByRole('button', { name: 'Close row detail' }))
    expect(await screen.findByRole('tooltip')).toHaveTextContent('Close row detail')
  })
})

describe('page structure', () => {
  it('puts its heading and controls in the banner and its content in main, outside both the detail', async () => {
    await show()
    const banner = screen.getByRole('banner')
    expect(banner).toContainElement(screen.getByRole('heading', { name: 'Audit' }))
    expect(banner).toContainElement(screen.getByLabelText('Range'))
    expect(screen.getByRole('main')).toContainElement(region('Breakdown'))
    fireEvent.click(rowButton('acme/web'))
    const detail = screen.getByRole('complementary', { name: 'Row detail' })
    expect(banner).not.toContainElement(detail)
    expect(screen.getByRole('main')).not.toContainElement(detail)
  })

  it('makes every scroll box a containing block, so sr-only text clips inside it', async () => {
    await show()
    fireEvent.click(rowButton('acme/web'))
    await within(screen.getByRole('complementary', { name: 'Row detail' })).findAllByText('Oct 12')
    const boxes = scrollBoxes(document.body)
    // The main panel, the detail panel, the detail's own scroller and the view itself at least.
    expect(boxes.length).toBeGreaterThanOrEqual(4)
    expect(unpositioned(boxes)).toEqual([])
  })
})

describe('requests left out of the totals', () => {
  const show = async (undated: number) => {
    rollupMock.mockResolvedValue({ ...tree, undated })
    render(<AuditView hidden={false} onBack={() => {}} />)
    await flush()
  }

  it.each([
    [1, '1 request has no usable time, so no date range’s totals include it.'],
    [3, '3 requests have no usable time, so no date range’s totals include them.'],
  ])('says how many (%i)', async (undated, line) => {
    await show(undated)
    expect(screen.getByRole('status')).toHaveTextContent(line)
  })

  it('says nothing when there are none', async () => {
    await show(0)
    expect(screen.queryByText(/no usable time/)).toBeNull()
  })
})
