import { describe, expect, it } from 'vitest'
import type { CloudRoster, GraphAgent, LiveGraph, Workstream } from './api'
import {
  CLOUD_STATUS_LABEL,
  clockTime,
  cloudLine,
  cloudStatusLabel,
  daySpan,
  duration,
  isStale,
  laneLabel,
  money,
  nodeState,
  rosterAge,
  sessionLine,
} from './format'

const MIN = 60_000

function agent(costUsd: number | null): GraphAgent {
  return {
    id: 1,
    agentId: null,
    kind: 'orchestrator',
    name: null,
    agentType: null,
    description: null,
    model: null,
    state: 'working',
    costUsd,
    contextTokens: null,
    contextPct: null,
    parent: null,
    sessionId: 's',
    role: null,
    lane: 'interactive',
    charge: null,
    chargeKey: null,
    chargeSource: 'unlinked',
    links: [],
    cwd: null,
    gitBranch: null,
    cloud: null,
  }
}

/** A session that has run 1h 2m and spent $0.42 in this workstream. */
function graph(over: Partial<LiveGraph> = {}): LiveGraph {
  return {
    sessionId: 's',
    live: true,
    sessionCostUsd: 0.42,
    pid: 4242,
    startedAtMs: 1_700_000_000_000,
    runMs: 62 * MIN,
    agents: [agent(0.3)],
    edges: [],
    roster: null,
    ...over,
  }
}

const ws: Workstream = {
  id: 1,
  name: 'strate-17',
  fallback: false,
  costUsd: 3.1,
  unpriced: 0,
  state: 'working',
  needsYou: 0,
  sessionId: 's',
  live: true,
  startedAt: '2026-10-12T10:00:00Z',
  director: null,
  pid: 4242,
  startedAtMs: 1_700_000_000_000,
  kind: null,
  bgId: null,
  cloud: false,
}

describe('money', () => {
  it('shows dollars to the cent', () => {
    expect(money(0.4)).toBe('$0.40')
    expect(money(12.345)).toBe('$12.35')
    expect(money(0)).toBe('$0.00')
  })

  it('shows a dash when nothing is priced', () => {
    expect(money(null)).toBe('$—')
  })
})

describe('duration', () => {
  it('shows minutes under an hour', () => {
    expect(duration(0)).toBe('0m')
    expect(duration(59 * MIN)).toBe('59m')
  })

  it('shows hours and minutes under a day', () => {
    expect(duration(62 * MIN)).toBe('1h 2m')
  })

  it('shows days and hours from a day', () => {
    expect(duration((26 * 60 + 5) * MIN)).toBe('1d 2h')
  })

  it('counts whole minutes elapsed, like a clock, and never goes negative', () => {
    expect(duration(119_999)).toBe('1m')
    expect(duration(120_000)).toBe('2m')
    expect(duration(-5 * MIN)).toBe('0m')
  })
})

describe('nodeState', () => {
  it('maps the api states onto the library states', () => {
    expect(nodeState('needs_you')).toBe('needs-you')
    expect(nodeState('working')).toBe('working')
    expect(nodeState('idle')).toBe('idle')
    expect(nodeState('done')).toBe('done')
  })
})

describe('laneLabel', () => {
  it('names the known lanes in short', () => {
    expect(laneLabel('subagent')).toBe('subagent')
    expect(laneLabel('background-session')).toBe('background')
    expect(laneLabel('interactive')).toBe('interactive')
    expect(laneLabel('cloud')).toBe('cloud')
  })

  it('shows a lane it does not know as it came', () => {
    expect(laneLabel('constructor')).toBe('constructor')
    expect(laneLabel('')).toBe('')
  })
})

describe('clockTime', () => {
  it('shows an ISO time as the local wall clock, to the second', () => {
    expect(clockTime(new Date(2026, 9, 30, 14, 2, 11).toISOString())).toBe('14:02:11')
    expect(clockTime(new Date(2026, 9, 30, 9, 5, 7, 900).toISOString())).toBe('09:05:07')
  })

  it('shows a time it cannot read as it came, never NaN', () => {
    expect(clockTime('not a time')).toBe('not a time')
    expect(clockTime('')).toBe('')
  })
})

describe('sessionLine', () => {
  it('shows run time, session $, total $ and needs-you for a live tab', () => {
    expect(sessionLine({ ...ws, needsYou: 2 }, graph(), 0)).toBe(
      'running 1h 2m · $0.42 this session · $3.10 total · 2 needs you',
    )
  })

  it('adds the time since the graph was read to the session run time', () => {
    expect(sessionLine(ws, graph(), 3 * MIN)).toBe(
      'running 1h 5m · $0.42 this session · $3.10 total',
    )
  })

  it("takes the session $ and run time from the graph, never its agents or the tab's start", () => {
    const early = { ...ws, startedAt: '2026-10-01T00:00:00Z' }
    expect(sessionLine(early, graph({ agents: [agent(9), agent(4)] }), 0)).toBe(
      'running 1h 2m · $0.42 this session · $3.10 total',
    )
  })

  it('says finished once the session is not live', () => {
    expect(sessionLine({ ...ws, live: false }, graph({ sessionCostUsd: null }), 0)).toBe(
      'finished · $— this session · $3.10 total',
    )
  })

  it('says running without a time until the graph has a run time', () => {
    expect(sessionLine(ws, null, 0)).toBe('running · $— this session · $3.10 total')
    expect(sessionLine(ws, graph({ runMs: null }), 5 * MIN)).toBe(
      'running · $0.42 this session · $3.10 total',
    )
  })
})

describe('cloud status and roster freshness', () => {
  const WRITTEN = Date.parse('2026-12-03T10:00:00Z')
  const roster = (over: Partial<CloudRoster> = {}): CloudRoster => ({
    source: 'lorem/ledger#7',
    writtenAt: '2026-12-03T10:00:00Z',
    writtenAtMs: WRITTEN,
    staleAtMs: WRITTEN + 30 * MIN,
    checkedAtMs: WRITTEN + MIN,
    error: null,
    ...over,
  })
  const cloudWs: Workstream = { ...ws, cloud: true, costUsd: null, pid: null, startedAtMs: null }

  it('names each status in words', () => {
    expect(CLOUD_STATUS_LABEL).toEqual({
      working: 'working',
      blocked: 'blocked',
      review_ready: 'review ready',
      completed: 'completed',
      failed: 'failed',
    })
  })

  it('labels a status in words, and no status as unknown', () => {
    expect(cloudStatusLabel('review_ready')).toBe('review ready')
    expect(cloudStatusLabel(null)).toBe('unknown')
  })

  it('says how long ago the roster was written, in whole minutes', () => {
    expect(rosterAge(WRITTEN, WRITTEN + 59_999)).toBe('written just now')
    expect(rosterAge(WRITTEN, WRITTEN + 5 * MIN)).toBe('written 5m ago')
    expect(rosterAge(WRITTEN, WRITTEN + 65 * MIN)).toBe('written 1h 5m ago')
    // A clock behind the writer's reads as just now, never a negative age.
    expect(rosterAge(WRITTEN, WRITTEN - 5 * MIN)).toBe('written just now')
  })

  it('is stale from its stale time on, and never before a good read', () => {
    expect(isStale(roster(), WRITTEN + 30 * MIN - 1)).toBe(false)
    expect(isStale(roster(), WRITTEN + 30 * MIN)).toBe(true)
    expect(isStale(roster({ writtenAtMs: null, staleAtMs: null }), WRITTEN * 2)).toBe(false)
    expect(isStale(null, WRITTEN)).toBe(false)
  })

  it('puts the roster age over a cloud tab, never a $ or run time', () => {
    expect(cloudLine(cloudWs, roster(), WRITTEN + 3 * MIN)).toBe('cloud · roster written 3m ago')
    expect(cloudLine({ ...cloudWs, needsYou: 1 }, roster(), WRITTEN + 31 * MIN)).toBe(
      'cloud · roster written 31m ago · stale · 1 needs you',
    )
    expect(cloudLine({ ...cloudWs, live: false }, roster({ error: 'gh: down' }), WRITTEN)).toBe(
      'cloud, finished · roster written just now · last read failed',
    )
    expect(cloudLine(cloudWs, null, WRITTEN)).toBe('cloud · roster not read yet')
  })
})

describe('daySpan', () => {
  const at = (day: number, hour: number) => new Date(2026, 9, day, hour).getTime()

  it('is one local day, or the first to the last', () => {
    expect(daySpan(at(12, 0), at(12, 23))).toBe('2026-10-12')
    expect(daySpan(at(12, 23), at(13, 0))).toBe('2026-10-12 to 2026-10-13')
  })

  it('is null with no timed record', () => {
    expect(daySpan(null, null)).toBeNull()
  })
})
