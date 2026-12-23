// Display formatting for the shell, following the mockup's copy.
import type { AgentNodeState } from '@crawfordyoung/ui'
import { localDay } from './audit'
import type { AgentState, CloudRoster, CloudStatus, Lane, LiveGraph, Workstream } from './api'

/** Dollars to the cent; a dash when nothing is priced. */
export function money(usd: number | null): string {
  return usd === null ? '$—' : `$${usd.toFixed(2)}`
}

/** Whole minutes elapsed as `Xm`, `Xh Ym` or `Xd Yh`. */
export function duration(ms: number): string {
  const min = Math.max(0, Math.floor(ms / 60_000))
  const d = Math.floor(min / 1440)
  const h = Math.floor((min % 1440) / 60)
  const m = min % 60
  if (d) return `${d}d ${h}h`
  return h ? `${h}h ${m}m` : `${m}m`
}

const LANE_LABEL: ReadonlyMap<string, string> = new Map([
  ['subagent', 'subagent'],
  ['background-session', 'background'],
  ['interactive', 'interactive'],
  ['cloud', 'cloud'],
])

/** A lane in short; one this build doesn't know shows as it came. */
export function laneLabel(lane: Lane): string {
  return LANE_LABEL.get(lane) ?? lane
}

const pad = (n: number) => String(n).padStart(2, '0')

/** An ISO time on the local wall clock, `HH:MM:SS`; one that doesn't parse shows as it came. */
export function clockTime(iso: string): string {
  const t = new Date(iso)
  if (Number.isNaN(t.getTime())) return iso
  return `${pad(t.getHours())}:${pad(t.getMinutes())}:${pad(t.getSeconds())}`
}

/** The local days a span of ms times covers, `2026-10-12` or `2026-10-12 to 2026-10-14`. */
export function daySpan(firstMs: number | null, lastMs: number | null): string | null {
  if (firstMs === null || lastMs === null) return null
  const [first, last] = [localDay(new Date(firstMs)), localDay(new Date(lastMs))]
  return first === last ? first : `${first} to ${last}`
}

/** Each state in words. */
export const STATE_LABEL = {
  working: 'working',
  needs_you: 'needs you',
  idle: 'idle',
  done: 'done',
} as const satisfies Record<AgentState, string>

/** Each cloud status in words. */
export const CLOUD_STATUS_LABEL = {
  working: 'working',
  blocked: 'blocked',
  review_ready: 'review ready',
  completed: 'completed',
  failed: 'failed',
} as const satisfies Record<CloudStatus, string>

/** A cloud status in words; null (a launch the roster doesn't list) is unknown, never idle. */
export function cloudStatusLabel(status: CloudStatus | null): string {
  return status === null ? 'unknown' : CLOUD_STATUS_LABEL[status]
}

/** How long ago the roster was written, in whole minutes; a clock behind the writer's reads as just now. */
export function rosterAge(writtenAtMs: number, nowMs: number): string {
  const ms = nowMs - writtenAtMs
  return ms < 60_000 ? 'written just now' : `written ${duration(ms)} ago`
}

/** Whether the roster is stale at `nowMs`; never before a good read. */
export function isStale(roster: CloudRoster | null, nowMs: number): boolean {
  return roster?.staleAtMs != null && nowMs >= roster.staleAtMs
}

/**
 * The line over a cloud tab's canvas: the roster's age (stale marked) and needs-you. A cloud
 * session's run time and $ stay on the server, so neither shows.
 */
export function cloudLine(ws: Workstream, roster: CloudRoster | null, nowMs: number): string {
  const written = roster?.writtenAtMs ?? null
  const parts = [
    ws.live ? 'cloud' : 'cloud, finished',
    written === null ? 'roster not read yet' : `roster ${rosterAge(written, nowMs)}`,
  ]
  if (isStale(roster, nowMs)) parts.push('stale')
  if (roster?.error != null) parts.push('last read failed')
  if (ws.needsYou > 0) parts.push(`${ws.needsYou} needs you`)
  return parts.join(' · ')
}

/** The library spells `needs_you` as `needs-you`. */
export function nodeState(state: AgentState): AgentNodeState {
  return state === 'needs_you' ? 'needs-you' : state
}

/**
 * The line over the canvas: running time, session $, total $, needs-you. The session $ is only the
 * part of the drawn session in this workstream, so it never exceeds the total. The running time is
 * the session's run time as read, plus `sinceReadMs` of local time since.
 */
export function sessionLine(ws: Workstream, graph: LiveGraph | null, sinceReadMs: number): string {
  const runMs = graph?.runMs ?? null
  const running = runMs === null ? 'running' : `running ${duration(runMs + sinceReadMs)}`
  const parts = [
    ws.live ? running : 'finished',
    `${money(graph?.sessionCostUsd ?? null)} this session`,
    `${money(ws.costUsd)} total`,
  ]
  if (ws.needsYou > 0) parts.push(`${ws.needsYou} needs you`)
  return parts.join(' · ')
}
