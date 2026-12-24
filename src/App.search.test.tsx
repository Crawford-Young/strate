// Search and the history console through the whole app (#20): Ctrl K from either view, and what a
// picked result shows in the console.
import { act, fireEvent, render, screen, waitFor, within } from '@testing-library/react'
import { beforeEach, describe, expect, it, vi } from 'vitest'
import { audit } from '../tests/audit-fixtures'
import { dragTo, resetGroups } from '../tests/resizable-mock'
import { searchResult } from '../tests/search-fixtures'
import { resetFlow } from '../tests/xyflow-mock'
import * as api from './api'
import { App } from './App'

vi.mock('./api')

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

const makeTab = (id: number, name: string): api.Tab => ({
  id,
  name,
  fallback: false,
  costUsd: 1,
  unpriced: 0,
  state: 'working',
  needsYou: 0,
  sessionId: `s-${id}`,
  live: true,
  startedAt: null,
  director: null,
  pid: null,
  startedAtMs: null,
  kind: null,
  bgId: null,
  cloud: false,
})

const agent = (id: number, name: string): api.GraphAgent => ({
  id,
  agentId: null,
  kind: 'orchestrator',
  name,
  agentType: null,
  description: null,
  model: null,
  state: 'working',
  costUsd: null,
  contextTokens: null,
  contextPct: null,
  parent: null,
  sessionId: 's-1',
  role: null,
  lane: 'interactive',
  charge: null,
  chargeKey: null,
  chargeSource: 'unlinked',
  links: [id],
  cwd: null,
  gitBranch: null,
  cloud: null,
})

const past = searchResult({ id: 40, name: 'past-builder' })
const chain = searchResult({
  id: 52,
  kind: 'orchestrator',
  agentId: null,
  name: 'past-lead',
  links: [50, 51, 52],
})
const running = searchResult({ id: 10, kind: 'orchestrator', agentId: null, name: 'live-lead' })

let listeners: (() => void)[] = []

beforeEach(() => {
  localStorage.clear()
  resetGroups()
  resetFlow()
  listeners = []
  Element.prototype.hasPointerCapture = () => false
  vi.mocked(api.onStoreChanged).mockImplementation((callback) => {
    listeners.push(callback)
    return Promise.resolve(() => {})
  })
  vi.mocked(api.status).mockResolvedValue('live')
  vi.mocked(api.listing).mockResolvedValue('read')
  vi.mocked(api.tabs).mockResolvedValue([makeTab(1, 'tab-one'), makeTab(2, 'tab-two')])
  vi.mocked(api.needsYou).mockResolvedValue([])
  vi.mocked(api.notices).mockResolvedValue([])
  vi.mocked(api.liveGraph).mockResolvedValue({
    sessionId: 's-1',
    live: true,
    sessionCostUsd: null,
    runMs: null,
    pid: null,
    startedAtMs: null,
    roster: null,
    agents: [agent(10, 'live-lead')],
    edges: [],
  })
  vi.mocked(api.auditRollup).mockResolvedValue(audit([]))
  vi.mocked(api.search).mockResolvedValue([past, chain, running])
  vi.mocked(api.agentTranscript).mockImplementation((id, cursor) =>
    Promise.resolve({
      entries:
        cursor === null
          ? [
              { key: `${id}:0`, kind: 'text', text: `transcript of ${id}`, timestamp: null },
              {
                key: `${id}:1`,
                kind: 'tool_call',
                id: 't1',
                name: 'Bash',
                args: 'Bash(lorem)',
                status: 'pending',
                result: null,
                resultTruncated: false,
                resultAt: null,
                todos: null,
                timestamp: null,
              },
            ]
          : [],
      updates: [],
      cursor: 1,
    }),
  )
})

const node = () => screen.findByRole('button', { name: /live-lead/ })
const panel = () => screen.getByRole('complementary', { name: 'Console' })

async function pick(name: RegExp) {
  fireEvent.keyDown(document.activeElement as Element, { key: 'k', ctrlKey: true })
  fireEvent.change(await screen.findByRole('combobox', { name: 'Search agents' }), {
    target: { value: 'lead' },
  })
  fireEvent.click(await screen.findByRole('option', { name }))
  await waitFor(() => expect(screen.queryByRole('dialog')).not.toBeInTheDocument())
}

describe('history console', () => {
  it('opens a past agent, marked as history, with its days and path, and takes focus', async () => {
    render(<App />)
    await node()
    await pick(/past-builder/)
    const heading = within(panel()).getByRole('heading', { name: 'past-builder' })
    expect(within(panel()).getByText('History')).toBeVisible()
    expect(within(panel()).getByText('2026-10-12 · /work/lorem')).toBeVisible()
    expect(await within(panel()).findByText('transcript of 40')).toBeInTheDocument()
    // It no longer runs, so its unanswered call only waits.
    expect(within(panel()).getByText('Pending:')).toBeInTheDocument()
    expect(within(panel()).queryByRole('combobox')).not.toBeInTheDocument()
    await waitFor(() => expect(heading).toHaveFocus())
  })

  it('leaves the line under the name out with neither days nor path', async () => {
    vi.mocked(api.search).mockResolvedValue([
      { ...past, firstMs: null, lastMs: null, cwd: null, name: null, agentType: 'builder' },
    ])
    render(<App />)
    await node()
    await pick(/builder/)
    expect(within(panel()).getByRole('heading', { name: 'builder' })).toBeInTheDocument()
    expect(panel().querySelector('p.font-mono')).toBeNull()
  })

  it("reaches every link of a chain, on the search's own first", async () => {
    render(<App />)
    await node()
    await pick(/past-lead/)
    await within(panel()).findByText('transcript of 52')
    const links = within(panel()).getByRole('combobox', { name: 'Chain link' })
    expect(links).toHaveTextContent('3/3')
    links.focus()
    fireEvent.keyDown(links, { key: 'Enter' })
    const first = await screen.findByRole('option', { name: '1/3' })
    // An open select holds the pointer for itself, so the palette waits until it closes.
    expect(fireEvent.keyDown(first, { key: 'k', ctrlKey: true })).toBe(false)
    expect(screen.queryByRole('dialog')).not.toBeInTheDocument()
    fireEvent.click(first)
    expect(await within(panel()).findByText('transcript of 50')).toBeInTheDocument()
    expect(within(panel()).getByText('History')).toBeInTheDocument()
    expect(links).toHaveTextContent('1/3')
  })

  it('marks a live agent as history too, its calls running, its node not selected', async () => {
    render(<App />)
    await node()
    await pick(/live-lead/)
    expect(within(panel()).getByText('History')).toBeInTheDocument()
    expect(await within(panel()).findByText('Running:')).toBeInTheDocument()
    expect(await node()).toHaveAttribute('aria-pressed', 'false')
  })

  describe("an agent of another live session than the tab's", () => {
    const elsewhere = searchResult({ id: 21, name: 'far-builder', sessionId: 's-2' })
    const graphOf = (id: number, agents: api.GraphAgent[]): api.LiveGraph => ({
      sessionId: `s-${id}`,
      live: true,
      sessionCostUsd: null,
      runMs: null,
      pid: null,
      startedAtMs: null,
      roster: null,
      agents,
      edges: [],
    })
    beforeEach(() => {
      vi.mocked(api.search).mockResolvedValue([elsewhere])
    })

    it('has its calls running while it works, and waiting once it is done', async () => {
      const working = { ...agent(21, 'far-builder'), kind: 'subagent' as const, sessionId: 's-2' }
      let agents = [working]
      vi.mocked(api.liveGraph).mockImplementation((id) =>
        Promise.resolve(graphOf(id, id === 2 ? agents : [agent(10, 'live-lead')])),
      )
      render(<App />)
      await node()
      await pick(/far-builder/)
      expect(await within(panel()).findByText('Running:')).toBeInTheDocument()
      agents = []
      act(() => listeners.forEach((l) => l()))
      expect(await within(panel()).findByText('Pending:')).toBeInTheDocument()
    })

    it("has them waiting when its session's graph can't be read", async () => {
      vi.mocked(api.liveGraph).mockImplementation((id) =>
        id === 2 ? Promise.reject('lorem') : Promise.resolve(graphOf(id, [agent(10, 'live-lead')])),
      )
      render(<App />)
      await node()
      await pick(/far-builder/)
      expect(await within(panel()).findByText('Pending:')).toBeInTheDocument()
      expect(api.liveGraph).toHaveBeenCalledWith(2)
    })
  })

  it('reads no other graph for a past agent', async () => {
    vi.mocked(api.liveGraph).mockClear()
    vi.mocked(api.search).mockResolvedValue([{ ...past, sessionId: 's-gone' }])
    render(<App />)
    await node()
    await pick(/past-builder/)
    await within(panel()).findByText('Pending:')
    expect(vi.mocked(api.liveGraph).mock.calls).toEqual([[1]])
  })

  it('closes back to the canvas, an ordinary console next time', async () => {
    render(<App />)
    await node()
    await pick(/past-builder/)
    fireEvent.click(within(panel()).getByRole('button', { name: 'Close console' }))
    expect(screen.queryByRole('complementary', { name: 'Console' })).not.toBeInTheDocument()
    expect(screen.getByRole('main')).toHaveFocus()
    fireEvent.click(await node())
    expect(within(panel()).getByRole('heading', { name: 'live-lead' })).toBeInTheDocument()
    expect(within(panel()).queryByText('History')).not.toBeInTheDocument()
  })

  it('gives way to a picked node, a picked tab and a drag shut', async () => {
    render(<App />)
    fireEvent.click(await node())
    await pick(/past-builder/)
    // The node it covers is not the one shown, so picking it again shows it.
    expect(await node()).toHaveAttribute('aria-pressed', 'false')
    fireEvent.click(await node())
    expect(within(panel()).queryByText('History')).not.toBeInTheDocument()
    await pick(/past-builder/)
    fireEvent.mouseDown(screen.getByRole('tab', { name: /tab-two/ }), { button: 0 })
    expect(within(panel()).queryByText('History')).not.toBeInTheDocument()
    await pick(/past-builder/)
    act(() => dragTo('strate-columns', { canvas: 100, console: 0 }))
    fireEvent.click(await node())
    expect(within(panel()).queryByText('History')).not.toBeInTheDocument()
  })

  it('stays when the tab under it stops', async () => {
    render(<App />)
    await node()
    fireEvent.mouseDown(screen.getByRole('tab', { name: /tab-two/ }), { button: 0 })
    await pick(/past-builder/)
    vi.mocked(api.tabs).mockResolvedValue([])
    act(() => listeners.forEach((l) => l()))
    await screen.findByText('No live sessions.')
    expect(within(panel()).getByRole('heading', { name: 'past-builder' })).toBeInTheDocument()
  })
})

it('returns focus to the button of an open menu, which the palette closes', async () => {
  vi.mocked(api.needsYou).mockResolvedValue([
    {
      source: 'registry',
      sessionId: 's-2',
      agentId: null,
      waitingFor: null,
      sinceMs: 0,
      tab: 2,
      bgId: null,
    },
  ])
  render(<App />)
  const chip = await screen.findByRole('button', { name: /needs you/ })
  fireEvent.click(chip)
  const row = await screen.findByRole('button', { name: /Go to tab/ })
  row.focus()
  fireEvent.keyDown(row, { key: 'k', ctrlKey: true })
  const input = await screen.findByRole('combobox', { name: 'Search agents' })
  await waitFor(() => expect(row).not.toBeInTheDocument())
  fireEvent.keyDown(input, { key: 'Escape' })
  await waitFor(() => expect(chip).toHaveFocus())
})

describe('Esc and the console', () => {
  const esc = (init = {}) =>
    fireEvent.keyDown(document.activeElement as Element, { key: 'Escape', ...init })
  const consoleOpen = () => screen.queryByRole('complementary', { name: 'Console' }) !== null
  const openConsole = async () => {
    render(<App />)
    fireEvent.click(await node())
    expect(consoleOpen()).toBe(true)
  }

  /** The transcript's scroll box, a stop of the keyboard's. */
  const transcript = () => within(panel()).findByRole('region', { name: 'live-lead' })

  it('closes it from the transcript, focus on the node it showed, as × does', async () => {
    await openConsole()
    ;(await transcript()).focus()
    esc()
    expect(consoleOpen()).toBe(false)
    expect(await node()).toHaveFocus()
  })

  it('closes it with focus nowhere, focus on the node it showed', async () => {
    await openConsole()
    ;(document.activeElement as HTMLElement).blur()
    expect(document.body).toHaveFocus()
    esc()
    expect(consoleOpen()).toBe(false)
    expect(await node()).toHaveFocus()
  })

  it('closes it from elsewhere and leaves focus there', async () => {
    await openConsole()
    const audit = screen.getByRole('button', { name: 'Open audit' })
    audit.focus()
    // A trip through the node and back would pop up the button's tooltip.
    const moved = vi.fn()
    document.addEventListener('focusin', moved)
    esc()
    document.removeEventListener('focusin', moved)
    expect(consoleOpen()).toBe(false)
    expect(audit).toHaveFocus()
    expect(moved).not.toHaveBeenCalled()
  })

  it('closes it from × in one Esc, its own tooltip open', async () => {
    await openConsole()
    act(() => within(panel()).getByRole('button', { name: 'Close console' }).focus())
    expect(await screen.findByRole('tooltip')).toHaveTextContent('Close console')
    esc()
    expect(consoleOpen()).toBe(false)
    expect(await node()).toHaveFocus()
  })

  it('lets a tooltip hovered while focus is elsewhere take the first Esc', async () => {
    await openConsole()
    // Shows it as hovering does, focus staying on the node.
    fireEvent.focus(within(panel()).getByRole('button', { name: 'Close console' }))
    await screen.findByRole('tooltip')
    ;(await transcript()).focus()
    esc()
    expect(consoleOpen()).toBe(true)
    expect(screen.queryByRole('tooltip')).not.toBeInTheDocument()
    esc()
    expect(consoleOpen()).toBe(false)
  })

  it('waits for the handle to be let go', async () => {
    await openConsole()
    ;(await transcript()).focus()
    // The drag reaches the app through the handle's `data-separator`, after the event.
    await act(async () => void fireEvent.pointerDown(screen.getByRole('separator')))
    esc()
    expect(consoleOpen()).toBe(true)
    await act(async () => void fireEvent.pointerUp(window))
    esc()
    expect(consoleOpen()).toBe(false)
  })

  it('stays put on any other key, and on a held Esc, which closed something else', async () => {
    await openConsole()
    esc({ key: 'Enter' })
    esc({ repeat: true })
    expect(consoleOpen()).toBe(true)
  })

  it('leaves focus alone when no console is open', async () => {
    render(<App />)
    await node()
    const audit = screen.getByRole('button', { name: 'Open audit' })
    audit.focus()
    esc()
    expect(audit).toHaveFocus()
  })

  it('lets the search palette take the first Esc', async () => {
    await openConsole()
    fireEvent.keyDown(document.body, { key: 'k', ctrlKey: true })
    const input = await screen.findByRole('combobox', { name: 'Search agents' })
    fireEvent.keyDown(input, { key: 'Escape' })
    await waitFor(() => expect(screen.queryByRole('dialog')).not.toBeInTheDocument())
    expect(consoleOpen()).toBe(true)
    esc()
    expect(consoleOpen()).toBe(false)
  })

  it('lets an open popover take the first Esc', async () => {
    vi.mocked(api.needsYou).mockResolvedValue([
      {
        source: 'registry',
        sessionId: 's-2',
        agentId: null,
        waitingFor: null,
        sinceMs: 0,
        tab: 2,
        bgId: null,
      },
    ])
    await openConsole()
    fireEvent.click(await screen.findByRole('button', { name: /needs you/ }))
    const row = await screen.findByRole('button', { name: /Go to tab/ })
    fireEvent.keyDown(row, { key: 'Escape' })
    await waitFor(() => expect(row).not.toBeInTheDocument())
    expect(consoleOpen()).toBe(true)
  })

  it('stays open behind Audit', async () => {
    await openConsole()
    fireEvent.click(screen.getByRole('button', { name: 'Open audit' }))
    esc()
    fireEvent.click(await screen.findByRole('button', { name: 'Back to live' }))
    expect(consoleOpen()).toBe(true)
  })
})

describe('from Audit', () => {
  const openAudit = async () => {
    render(<App />)
    await node()
    fireEvent.click(screen.getByRole('button', { name: 'Open audit' }))
    return screen.getByRole('heading', { name: 'Audit' })
  }

  it('jumps to Live with the result in the console', async () => {
    await openAudit()
    await pick(/past-builder/)
    expect(screen.queryByRole('heading', { name: 'Audit' })).not.toBeInTheDocument()
    const heading = within(panel()).getByRole('heading', { name: 'past-builder' })
    await waitFor(() => expect(heading).toHaveFocus())
  })

  it('stays on Audit on Esc, focus back where it was', async () => {
    const audit = await openAudit()
    fireEvent.keyDown(audit, { key: 'k', ctrlKey: true })
    fireEvent.keyDown(await screen.findByRole('combobox', { name: 'Search agents' }), {
      key: 'Escape',
    })
    await waitFor(() => expect(audit).toHaveFocus())
  })
})
