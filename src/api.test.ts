import { invoke } from '@tauri-apps/api/core'
import { listen } from '@tauri-apps/api/event'
import { openUrl } from '@tauri-apps/plugin-opener'
import { beforeEach, describe, expect, it, vi } from 'vitest'
import {
  STORE_CHANGED,
  agentTranscript,
  auditPerformance,
  auditRefresh,
  auditRollup,
  auditTimeline,
  listing,
  liveGraph,
  needsYou,
  notices,
  onStoreChanged,
  openCloudSession,
  search,
  status,
  tabCosts,
  tabs,
  writeExport,
  type Audit,
  type AuditFilter,
  type AuditPath,
  type LiveGraph,
  type Performance,
  type TimelineDay,
  type TranscriptEntry,
  type TranscriptPage,
} from './api'

vi.mock('@tauri-apps/api/core', () => ({ invoke: vi.fn() }))
vi.mock('@tauri-apps/api/event', () => ({ listen: vi.fn() }))
vi.mock('@tauri-apps/plugin-opener', () => ({ openUrl: vi.fn() }))

const invokeMock = vi.mocked(invoke)
const listenMock = vi.mocked(listen)

beforeEach(() => {
  invokeMock.mockReset()
  listenMock.mockReset()
})

describe('commands', () => {
  it.each([
    ['status', status, 'live'],
    ['listing', listing, 'read'],
    ['tabs', tabs, []],
    ['tab_costs', tabCosts, []],
    ['needs_you', needsYou, []],
    ['notices', notices, []],
  ] as const)('%s invokes its command with no arguments', async (command, call, answer) => {
    invokeMock.mockResolvedValueOnce(answer)
    await expect(call()).resolves.toEqual(answer)
    expect(invokeMock).toHaveBeenCalledWith(command)
  })

  it('search passes the query and the most it wants', async () => {
    invokeMock.mockResolvedValueOnce([])
    await expect(search('lorem 2026-10-12', 50)).resolves.toEqual([])
    expect(invokeMock).toHaveBeenCalledWith('search', { query: 'lorem 2026-10-12', limit: 50 })
  })

  it('live_graph passes the tab id', async () => {
    const graph: LiveGraph = {
      sessionId: 's-alpha',
      live: true,
      sessionCostUsd: 0.01,
      runMs: 40_000,
      pid: 4242,
      startedAtMs: 1_700_000_000_000,
      agents: [
        {
          id: 1,
          agentId: null,
          kind: 'orchestrator',
          name: 'alpha-1',
          agentType: null,
          description: null,
          model: 'claude-haiku-4-5',
          state: 'working',
          costUsd: 0.01,
          contextTokens: 50000,
          contextPct: 25,
          parent: null,
          sessionId: 's-alpha',
          role: 'director',
          lane: 'interactive',
          charge: { kind: 'issue', repo: 'strate', number: 109, topic: null },
          chargeKey: 'issue_strate-109',
          chargeSource: 'name',
          links: [1],
          cwd: '/work/demo-app/.worktrees/demo-12-search',
          gitBranch: 'feat/12-search',
          cloud: null,
        },
      ],
      edges: [{ kind: 'launch', parent: 1, child: 2 }],
      roster: null,
    }
    invokeMock.mockResolvedValueOnce(graph)
    await expect(liveGraph(7)).resolves.toEqual(graph)
    expect(invokeMock).toHaveBeenCalledWith('live_graph', { tab: 7 })
  })

  it('agent_transcript passes the agent row id and cursor and returns the page after it', async () => {
    const entries: TranscriptEntry[] = [
      { key: '4:0', kind: 'user', text: 'lorem', sender: null, timestamp: '2026-10-30T10:00:00Z' },
      { key: '5:0', kind: 'thinking', text: 'ipsum', timestamp: null },
      {
        key: '5:1',
        kind: 'tool_call',
        id: 'toolu_1',
        name: 'TodoWrite',
        args: 'TodoWrite(2 todos)',
        status: 'success',
        result: 'ok',
        resultTruncated: false,
        resultAt: '2026-10-30T10:00:02Z',
        todos: [{ content: 'dolor', status: 'in_progress' }],
        timestamp: '2026-10-30T10:00:01Z',
      },
      { key: '6:0', kind: 'text', text: 'sit amet', timestamp: '2026-10-30T10:00:03Z' },
    ]
    const page: TranscriptPage = {
      entries,
      updates: [
        {
          id: 'toolu_0',
          status: 'error',
          result: 'exit 1',
          resultTruncated: false,
          resultAt: '2026-10-30T10:00:00Z',
        },
      ],
      cursor: 6,
    }
    invokeMock.mockResolvedValueOnce(page)
    await expect(agentTranscript(12, 3)).resolves.toEqual(page)
    expect(invokeMock).toHaveBeenCalledWith('agent_transcript', { agent: 12, cursor: 3 })
    invokeMock.mockResolvedValueOnce({ entries: [], updates: [], cursor: null })
    await agentTranscript(12, null)
    expect(invokeMock).toHaveBeenLastCalledWith('agent_transcript', { agent: 12, cursor: null })
  })

  it('audit_rollup passes the filter and returns the tree', async () => {
    const filter: AuditFilter = {
      from: '2026-10-01',
      to: '2026-10-31',
      repos: ['demo'],
    }
    const audit: Audit = {
      root: {
        kind: 'root',
        key: '',
        label: 'All',
        github: false,
        metrics: {
          costUsd: 0.065,
          unpriced: 0,
          tokens: { input: 1, output: 2, cacheRead: 3, cacheWrite: 4 },
          agentMs: 180000,
          activeMs: 470000,
          waitMs: 295000,
          sessions: 1,
          agents: 1,
          peerMessages: 2,
          elapsedMs: null,
          open: false,
          progress: { completed: 1, total: 2 },
          byDay: [{ key: '2026-10-04', costUsd: 0.065, agentMs: 180000 }],
          byRole: [
            { key: 'main', costUsd: 0.065, agentMs: 0 },
            { key: 'recon', costUsd: 0, agentMs: 180000 },
          ],
          byModel: [{ key: 'claude-opus-5-5', costUsd: 0.065, agentMs: 180000 }],
        },
        children: [],
      },
      headline: {
        issuesClosed: 1,
        medianElapsedMs: null,
        usdPerClosedIssue: 0.065,
        usdPerMergedPr: null,
        cloudUncounted: true,
      },
      githubErrors: [{ repo: 'other', error: 'gh: not logged in' }],
      repos: ['demo', 'other'],
      unlinked: true,
      undated: 0,
    }
    invokeMock.mockResolvedValueOnce(audit)
    await expect(auditRollup(filter)).resolves.toEqual(audit)
    expect(invokeMock).toHaveBeenCalledWith('audit_rollup', { filter })
  })

  it('audit_timeline passes the filter and node path and returns the days', async () => {
    const filter: AuditFilter = {
      from: '2026-10-01',
      to: '2026-10-31',
      repos: [],
    }
    const path: AuditPath = [
      ['repo', 'demo'],
      ['issue', '9'],
    ]
    const days: TimelineDay[] = [
      {
        day: '2026-10-05',
        spans: [
          { startMs: 300000, endMs: 310000, kind: 'active' },
          { startMs: 300000, endMs: 305000, kind: 'agent' },
          { startMs: 310000, endMs: 320000, kind: 'wait' },
        ],
        marks: [{ atMs: 25200000, label: 'PR #12 merged' }],
      },
    ]
    invokeMock.mockResolvedValueOnce(days)
    await expect(auditTimeline(filter, path)).resolves.toEqual(days)
    expect(invokeMock).toHaveBeenCalledWith('audit_timeline', { filter, path })
  })

  it('audit_performance passes the filter and returns the four sections', async () => {
    const filter: AuditFilter = {
      from: '2026-10-06',
      to: '2026-10-13',
      repos: ['perf'],
    }
    const tokens = { input: 2000, output: 200, cacheRead: 20000, cacheWrite: 0 }
    const performance: Performance = {
      outcome: {
        days: [
          {
            day: '2026-10-06',
            issuesClosed: 1,
            usdPerClosedIssue: 0.05,
            activeMsPerClosedIssue: 900000,
            prsMerged: 1,
            usdPerMergedPr: 0.05,
            spendUsd: 0.04,
          },
          {
            day: '2026-10-13',
            issuesClosed: 0,
            usdPerClosedIssue: null,
            activeMsPerClosedIssue: null,
            prsMerged: 0,
            usdPerMergedPr: null,
            spendUsd: 0.02,
          },
        ],
        unlinkedUsd: 0,
        unlinkedCharges: 0,
        openUsd: 0.02,
        openIssues: 1,
      },
      agents: [
        {
          role: 'main',
          model: 'claude-opus-5-5',
          main: true,
          dispatches: 0,
          completed: 0,
          blocked: 0,
          failed: 0,
          noReport: 0,
          running: 0,
          followups: 0,
          costUsd: 0.016,
          usdPerDispatch: null,
          tokens,
          cacheHitPct: 90.9,
        },
        {
          role: 'implementer',
          model: 'claude-sonnet-5-5',
          main: false,
          dispatches: 8,
          completed: 2,
          blocked: 1,
          failed: 2,
          noReport: 2,
          running: 1,
          followups: 3,
          costUsd: 0.028,
          usdPerDispatch: 0.0035,
          tokens,
          cacheHitPct: 90.9,
        },
      ],
      bottleneck: {
        days: [
          {
            day: '2026-10-06',
            repo: 'perf',
            askMs: 60000,
            promptWaitMs: 60000,
            blockedMs: 535000,
            activeMs: 120000,
            blockedReports: 1,
            permissionMs: 15000,
            permissionPrompts: 2,
          },
          {
            day: '2026-10-13',
            repo: null,
            askMs: 0,
            promptWaitMs: 0,
            blockedMs: 0,
            activeMs: 60000,
            blockedReports: 0,
            permissionMs: 0,
            permissionPrompts: 1,
          },
        ],
        permissionWaits: { recordedSince: '2026-10-05', open: 1 },
      },
      waste: {
        followups: 3,
        sendMessages: 4,
        blocked: 1,
        dispatches: 8,
        noReport: 2,
        noReportTop: { role: 'implementer', model: 'claude-sonnet-5-5', count: 2 },
        compactions: 1,
        clears: 1,
        contextPeaksOver80: 1,
        deepestPeak: { pct: 85, model: 'claude-sonnet-5-5' },
        apiRetries: 1,
        apiErrors: 2,
        promptTooLong: 1,
        reopenedIssues: 1,
        revertedPrs: 1,
        repos: 1,
      },
    }
    invokeMock.mockResolvedValueOnce(performance)
    await expect(auditPerformance(filter)).resolves.toEqual(performance)
    expect(invokeMock).toHaveBeenCalledWith('audit_performance', { filter })
  })

  it('audit_refresh asks for a GitHub refresh and resolves with nothing', async () => {
    invokeMock.mockResolvedValueOnce(undefined)
    await expect(auditRefresh()).resolves.toBeUndefined()
    expect(invokeMock).toHaveBeenCalledWith('audit_refresh')
  })

  it('write_export hands over the text and a suggested name, never a path', async () => {
    invokeMock.mockResolvedValueOnce(true).mockResolvedValueOnce(false)
    await expect(writeExport('a,b\r\n', 'audit.csv')).resolves.toBe(true)
    expect(invokeMock).toHaveBeenCalledWith('write_export', {
      text: 'a,b\r\n',
      suggestedName: 'audit.csv',
    })
    await expect(writeExport('a,b\r\n', 'audit.csv')).resolves.toBe(false)
  })

  it('opens a cloud session through the opener plugin, not a command', async () => {
    vi.mocked(openUrl).mockResolvedValueOnce()
    await expect(openCloudSession('https://claude.ai/code/session_lorem1')).resolves.toBe(undefined)
    expect(openUrl).toHaveBeenCalledWith('https://claude.ai/code/session_lorem1')
    expect(invokeMock).not.toHaveBeenCalled()
  })

  it('a command error rejects with the message', async () => {
    invokeMock.mockRejectedValueOnce('no such table: agents')
    await expect(tabs()).rejects.toBe('no such table: agents')
  })
})

describe('onStoreChanged', () => {
  it('calls back on each store-changed event and returns the unlisten', async () => {
    const unlisten = vi.fn()
    let handler: (() => void) | undefined
    listenMock.mockImplementationOnce((event, h) => {
      expect(event).toBe(STORE_CHANGED)
      handler = () => h({ event: STORE_CHANGED, id: 1, payload: null })
      return Promise.resolve(unlisten)
    })
    const callback = vi.fn()
    const stop = await onStoreChanged(callback)
    expect(STORE_CHANGED).toBe('store-changed')
    handler?.()
    handler?.()
    expect(callback).toHaveBeenCalledTimes(2)
    stop()
    expect(unlisten).toHaveBeenCalledOnce()
  })
})
