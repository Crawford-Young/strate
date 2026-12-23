// Pure helpers for the Audit view: local-day ranges, number labels, the repo chips, the daily
// chart's rows and the breakdown columns' colours and segments.
import type {
  ChartToken,
  InlineStackedBarSegment,
  StackedBarDatum,
  StackedBarSeries,
} from '@crawfordyoung/ui'
import type { Audit, AuditNode, AuditPath, GithubError, Slice } from './api'

const HOUR = 3_600_000
/** How many repos a group of GitHub errors names before it only counts the rest. */
const NAMED_REPOS = 3

/** What the chart and breakdown columns measure: $, or agent-hours (subagent wall time, as the table's column). */
export type Measure = 'usd' | 'hours'

const pad = (n: number) => String(n).padStart(2, '0')

/** A date's local day, `YYYY-MM-DD`. */
export function localDay(date: Date): string {
  return `${date.getFullYear()}-${pad(date.getMonth() + 1)}-${pad(date.getDate())}`
}

/** Local midnight of a `YYYY-MM-DD` day. */
export function parseDay(day: string): Date {
  const [y, m, d] = day.split('-').map(Number) as [number, number, number]
  return new Date(y, m - 1, d)
}

// Stepping by calendar day, not 24 h, so a DST change never skips or repeats a day.
const addDays = (date: Date, days: number) =>
  new Date(date.getFullYear(), date.getMonth(), date.getDate() + days)

/** The last `n` local days, today included. */
export function lastDays(n: number, now: Date): { from: string; to: string } {
  return { from: localDay(addDays(now, 1 - n)), to: localDay(now) }
}

const shortDayFormat = new Intl.DateTimeFormat(undefined, { month: 'short', day: 'numeric' })

/** A `YYYY-MM-DD` day as a short local date: `Oct 5`. */
export const shortDay = (day: string) => shortDayFormat.format(parseDay(day))

/** Every local day `from..=to`. */
export function dayRange(from: string, to: string): string[] {
  const days: string[] = []
  for (let d = parseDay(from); localDay(d) <= to; d = addDays(d, 1)) days.push(localDay(d))
  return days
}

/** A count shortened to `k` or `M`, one decimal. */
export function compact(n: number): string {
  if (n >= 1e6) return `${(n / 1e6).toFixed(1)}M`
  if (n >= 1e3) return `${(n / 1e3).toFixed(1)}k`
  return String(n)
}

const HOUR_S = 3600
const HOUR_MIN = 60
const MINUTE_S = 60

/** To three digits, or whole from 100 up. */
const threeDigits = (n: number) => (n < 100 ? Number(n.toPrecision(3)) : Math.round(n))

/**
 * Hours in the unit that fits: `34.2s`, `22.8m`, `10.5h`. It labels chart axes, so neighbouring
 * ticks have to stay apart (hours to one decimal read `0h` on all of a small one) and each has to
 * fit on one line there: one unit, not `22m 48s`.
 */
export function hoursLabel(h: number): string {
  if (h === 0) return '0m'
  const seconds = threeDigits(h * HOUR_S)
  if (seconds < MINUTE_S) return `${seconds}s`
  // At least 1: 59.97s rounds up out of the seconds, but is 0.9995m.
  const minutes = Math.max(1, threeDigits(h * HOUR_MIN))
  if (minutes < HOUR_MIN) return `${minutes}m`
  return `${Math.max(1, threeDigits(h))}h`
}

/** Whether `root` holds a node at `path` (its `[kind, key]` steps down from `root`). */
export function hasPath(root: AuditNode, path: AuditPath): boolean {
  let at: AuditNode | undefined = root
  for (const [kind, key] of path) at = at?.children.find((n) => n.kind === kind && n.key === key)
  return at !== undefined
}

/** A node's or slice's measure: $, or agent-hours in hours. */
export const measured = (m: { costUsd: number; agentMs: number }, measure: Measure) =>
  measure === 'usd' ? m.costUsd : m.agentMs / HOUR

/** The repo filter's slug for the windows in no repo. */
export const UNLINKED = ''

/**
 * The repo chips: the repos the read lists (every one in range, whatever the filter), sorted,
 * then Unlinked when the range has any. A picked one the range no longer holds stays, so it
 * can be unpicked.
 */
export function repoChips(read: Audit | null, picked: string[]): string[] {
  const repos = new Set([...(read?.repos ?? []), ...picked.filter((r) => r !== UNLINKED)])
  const unlinked = read?.unlinked || picked.includes(UNLINKED)
  return [...[...repos].sort(), ...(unlinked ? [UNLINKED] : [])]
}

/** How many colours a chart has: past them two series would share one. */
const CHART_COLOURS = 6

/**
 * The daily chart: one row per day `from..=to` (days with no work are empty) and one series
 * per top row of the tree (its repos, then Unlinked), so it charts what the tree shows under
 * any filter. With more rows than colours, the largest on the measure keep a series and the
 * rest add up in a last "N more", so no colour repeats and the day's tooltip stays short.
 * Series keys are `s0`, `s1`…, since a chart reads a dotted key as a path and slugs can hold
 * dots.
 */
export function dailyChart(
  read: Audit,
  measure: Measure,
  from: string,
  to: string,
): { data: StackedBarDatum[]; series: StackedBarSeries[] } {
  const rows = read.root.children
  const named =
    rows.length <= CHART_COLOURS
      ? rows
      : [...rows]
          .sort((a, b) => measured(b.metrics, measure) - measured(a.metrics, measure))
          .slice(0, CHART_COLOURS - 1)
  const largest = new Set(named)
  const parts = rows.filter((n) => largest.has(n)).map((n) => ({ label: n.label, nodes: [n] }))
  const rest = rows.filter((n) => !largest.has(n))
  if (rest.length > 0) parts.push({ label: `${rest.length} more`, nodes: rest })

  const byDay = parts.map(({ nodes }) => {
    const days = new Map<string, number>()
    for (const n of nodes) {
      for (const s of n.metrics.byDay) {
        days.set(s.key, (days.get(s.key) ?? 0) + measured(s, measure))
      }
    }
    return days
  })
  const data = dayRange(from, to).map((day) => {
    const row: Record<string, string | number> = { day }
    byDay.forEach((days, i) => {
      const value = days.get(day)
      if (value !== undefined) row[`s${i}`] = value
    })
    return row
  })
  return { data, series: parts.map(({ label }, i) => ({ key: `s${i}`, label })) }
}

/**
 * A split's colours, picked once over the whole tree so a key keeps its colour on every row:
 * `named` in legend order, and `other`, the colour of every key folded into one Other
 * segment (null when none folds).
 */
export interface Palette {
  named: Map<string, ChartToken>
  other: ChartToken | null
}

/** Other's colour in both splits; no named series takes it, so none reads as Other. */
const OTHER: ChartToken = 5

/**
 * `pinned` keys keep their token; the rest, by $ over `slices` (a tie by key), take `tokens`
 * in turn, and any past them fold into Other.
 */
function palette(
  slices: Slice[],
  tokens: readonly ChartToken[],
  pinned: Readonly<Record<string, ChartToken>> = {},
): Palette {
  const named = new Map<string, ChartToken>()
  for (const s of slices) if (s.key in pinned) named.set(s.key, pinned[s.key] as ChartToken)
  const rest = slices
    .filter((s) => !(s.key in pinned))
    .sort((a, b) => b.costUsd - a.costUsd || a.key.localeCompare(b.key))
  rest.slice(0, tokens.length).forEach((s, i) => named.set(s.key, tokens[i] as ChartToken))
  return { named, other: rest.length > tokens.length ? OTHER : null }
}

/** The roles' colours: `main` (a main agent with no parsed role) always --chart-6, the others 1..4. */
export const rolePalette = (slices: Slice[]) => palette(slices, [1, 2, 3, 4], { main: 6 })

/** The models' colours, starting off the roles' first ones. */
export const modelPalette = (slices: Slice[]) => palette(slices, [4, 3, 2, 1, 6])

/** A role key's name: `main` reads as the main agent, `''` as Unknown. */
export const roleLabel = (key: string) => (key === 'main' ? 'main agent' : key || 'Unknown')

export const modelLabel = (key: string) => key || 'No requests'

/**
 * A row's slices as bar segments on `measure`, in legend order, then one Other for the keys
 * `palette` folds. A segment key is `slice:<key>`, or `other`, so none can clash.
 */
export function segments(
  slices: Slice[],
  palette: Palette,
  measure: Measure,
  label: (key: string) => string,
): InlineStackedBarSegment[] {
  const value = new Map(slices.map((s) => [s.key, measured(s, measure)]))
  const named = [...palette.named].flatMap(([key, color]) => {
    const v = value.get(key)
    return v === undefined ? [] : [{ key: `slice:${key}`, label: label(key), value: v, color }]
  })
  if (palette.other === null) return named
  const other = slices.filter((s) => !palette.named.has(s.key))
  const total = other.reduce((sum, s) => sum + measured(s, measure), 0)
  return [...named, { key: 'other', label: 'Other', value: total, color: palette.other }]
}

/** One GitHub error message, and the repo or repos it happened to. */
export interface ErrorGroup {
  readonly who: string
  readonly error: string
}

/** `error` with the name of its repo replaced by `<repo>`. The owner stays: a wrong one is the clue. */
function withoutRepo(error: string, repo: string): string {
  const name = repo.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')
  // The whole name only, after an owner: `gh` or `api` alone is also a word of gh's own text.
  return error.replace(
    new RegExp(`(?<![\\w.-])([\\w-]+/)${name}(?![\\w-]|\\.\\w)`, 'g'),
    '$1<repo>',
  )
}

function repoNames(repos: readonly string[]): string {
  const [first] = repos as [string]
  if (repos.length === 1) return first
  const more = repos.length - NAMED_REPOS
  const named = repos.slice(0, NAMED_REPOS).join(', ')
  return `${repos.length} repos (${named}${more > 0 ? ` and ${more} more` : ''})`
}

/**
 * GitHub errors grouped by message, so a failing `gh` reads once and not once per repo. Messages
 * that differ only by the repo they name are one. The largest group is first; ties keep the order
 * they came in.
 */
export function groupGithubErrors(errors: readonly GithubError[]): ErrorGroup[] {
  const groups = new Map<string, [GithubError, ...GithubError[]]>()
  for (const failure of errors) {
    const key = withoutRepo(failure.error, failure.repo)
    const group = groups.get(key)
    if (group) group.push(failure)
    else groups.set(key, [failure])
  }
  return [...groups]
    .sort(([, a], [, b]) => b.length - a.length)
    .map(([key, group]) => ({
      who: repoNames(group.map((f) => f.repo)),
      // One repo keeps its message as it came.
      error: group.length === 1 ? group[0].error : key,
    }))
}
