// The Audit's Performance tab (#51), and the KPI tiles its Spend tab opens with: Outcome (is the harness
// getting better), Agents & models (routing), Bottleneck (your own time in the loop) and Waste &
// rework (what to change in the harness), in the approved mockup's order and copy.
import {
  Badge,
  DataTable,
  Progress,
  StackedBarChart,
  StatTile,
  TrendChart,
  type DataTableColumnMeta,
} from '@crawfordyoung/ui'
import type { ColumnDef } from '@tanstack/react-table'
import { memo, type ReactNode } from 'react'
import { hoursLabel, shortDay } from './audit'
import type {
  AgentRow,
  Bottleneck,
  Headline,
  Outcome,
  Performance,
  PermissionWaits,
  Waste,
} from './api'
import { NUMERIC } from './AuditTable'
import { duration, money } from './format'
import {
  bottleneckChart,
  byRepo,
  hours,
  rangeMean,
  share,
  successPct,
  timeLabel,
  totals,
  trendRows,
  waited,
  type BottleneckSums,
  type RepoSums,
} from './performance'

interface PerformanceViewProps {
  /** The rollup's: its cloud note only. */
  headline: Headline
  performance: Performance
}

/** Memoized: Audit rerenders on every store change, which leaves both reads alone. */
export const PerformanceView = memo(function PerformanceView({
  headline,
  performance: p,
}: PerformanceViewProps) {
  return (
    <>
      <OutcomeSection headline={headline} outcome={p.outcome} />
      <AgentsSection agents={p.agents} />
      <BottleneckSection bottleneck={p.bottleneck} />
      <WasteSection waste={p.waste} />
    </>
  )
})

/** A view section: its heading, then the question it answers. */
function Section({ title, sub, children }: { title: string; sub: ReactNode; children: ReactNode }) {
  return (
    <section aria-label={title} className="space-y-3">
      <div className="flex flex-wrap items-baseline gap-x-3 gap-y-1">
        <h2 className="text-sm font-semibold">{title}</h2>
        <p className="text-xs text-muted-foreground">{sub}</p>
      </div>
      {children}
    </section>
  )
}

function Panel({ title, children }: { title?: string; children: ReactNode }) {
  return (
    <section
      aria-label={title}
      className="relative min-w-0 overflow-x-auto rounded-lg border border-border bg-surface px-3.5 py-3"
    >
      {title && <h3 className="mb-2 text-xs font-medium text-muted-foreground">{title}</h3>}
      {children}
    </section>
  )
}

const Tiles = ({ children }: { children: ReactNode }) => (
  <div className="grid grid-cols-[repeat(auto-fit,minmax(170px,1fr))] gap-2.5">{children}</div>
)

const named = (s: string) => s || 'unknown'
const CloudNote = () => (
  <p className="text-xs text-muted-foreground">
    Cloud sessions are not counted: their spend is not in the store.
  </p>
)

interface KpiTilesProps {
  /** The rollup's: its median elapsed and cloud note only, the rest coming from the days. */
  headline: Headline
  outcome: Outcome
}

/** The four headline figures over the whole range. Memoized, as `PerformanceView` is. */
export const KpiTiles = memo(function KpiTiles({ headline: h, outcome: { days } }: KpiTilesProps) {
  const perIssue = rangeMean(
    days,
    (d) => d.usdPerClosedIssue,
    (d) => d.issuesClosed,
  )
  const perPr = rangeMean(
    days,
    (d) => d.usdPerMergedPr,
    (d) => d.prsMerged,
  )
  return (
    <>
      <Tiles>
        <StatTile label="$ per closed issue" value={money(perIssue)} />
        <StatTile label="$ per merged PR" value={money(perPr)} />
        <StatTile
          label="Issues closed"
          value={days.reduce((n, d) => n + d.issuesClosed, 0)}
          hint="completed only"
        />
        <StatTile
          label="Median elapsed"
          value={h.medianElapsedMs === null ? '—' : duration(h.medianElapsedMs)}
          hint="range: first window to close"
        />
      </Tiles>
      {h.cloudUncounted && <CloudNote />}
    </>
  )
})

const percent = (n: number | null) => (n === null ? '—' : `${n}%`)
const perIssueHours = (ms: number | null) => (ms === null ? '—' : hours(ms))

function OutcomeSection({ headline: h, outcome: o }: { headline: Headline; outcome: Outcome }) {
  const perIssueMs = rangeMean(
    o.days,
    (d) => d.activeMsPerClosedIssue,
    (d) => d.issuesClosed,
  )
  return (
    <Section
      title="Outcome"
      sub={
        <>
          Is the harness getting better? Each closed issue costs all its{' '}
          <code>&lt;repo&gt;-&lt;issue&gt;</code> work, counted on the day it closed.
        </>
      }
    >
      <Tiles>
        <StatTile
          label="Hours per closed issue"
          value={perIssueHours(perIssueMs)}
          hint="active main-agent time"
        />
        <StatTile
          label="No linked outcome"
          value={money(o.unlinkedUsd)}
          // Charges, not sessions: sessions that share a topic, repo or PR are one, as are all with
          // no charge. A charge with time but no $ in the range counts too.
          delta={{
            label: `${o.unlinkedCharges} ${o.unlinkedCharges === 1 ? 'group' : 'groups'} of work`,
          }}
          hint="no known issue: a group per topic, repo or PR, one for the rest"
        />
        <StatTile
          label="Spent on open issues"
          value={money(o.openUsd)}
          delta={{ label: `${o.openIssues} issues` }}
          hint="not yet an outcome"
        />
      </Tiles>
      {h.cloudUncounted && <CloudNote />}
      <Panel title="Per outcome, by day">
        <TrendChart
          data={trendRows(o.days)}
          xKey="day"
          xLabel="Day"
          series={[
            { key: 'perIssue', label: '$ per closed issue' },
            { key: 'perPr', label: '$ per merged PR' },
          ]}
          format={money}
          background={{ key: 'spend', label: 'total spend that day', format: money }}
          emptyMessage="No issue closed or PR merged in range"
        />
      </Panel>
    </Section>
  )
}

/** A whole percent as a small bar and its number; over 100% the bar is full and the number true. */
function Meter({ label, pct, text = `${pct}%` }: { label: string; pct: number; text?: string }) {
  return (
    <span className="inline-flex items-center gap-1.5">
      <Progress
        aria-label={label}
        aria-valuetext={text}
        value={Math.min(pct, 100)}
        size="sm"
        className="w-14"
      />
      {text}
    </span>
  )
}

/** These tables' padding, over the library's tighter default: 1rem, for a header its sides only. */
const ROOMY = 'px-4 [&:is(td)]:py-4'

/** A count to look into, flagged when it is not 0. */
const Flag = ({ n }: { n: number }) => (n > 0 ? <Badge variant="warning">{n}</Badge> : <>0</>)

/**
 * A sortable column over an agent row, numeric unless `text` is set, its cell the value unless
 * `cell` says otherwise. A
 * main-agent row has no dispatches: with `dispatch` set its cell is a dash and it sorts last,
 * as does a missing value. Main-agent rows are muted.
 */
function agentColumn(
  header: string,
  value: (r: AgentRow) => number | string | null,
  {
    cell = value,
    dispatch = false,
    text = false,
  }: { cell?: (r: AgentRow) => ReactNode; dispatch?: boolean; text?: boolean } = {},
): ColumnDef<AgentRow> {
  const none = (r: AgentRow) => dispatch && r.main
  return {
    id: header,
    header,
    accessorFn: (r) => (none(r) ? undefined : (value(r) ?? undefined)),
    sortUndefined: 'last',
    meta: { className: text ? ROOMY : `${ROOMY} ${NUMERIC}` } satisfies DataTableColumnMeta,
    cell: ({ row: { original: r } }) => (
      <span className={r.main ? 'text-muted-foreground' : undefined}>
        {none(r) ? '—' : cell(r)}
      </span>
    ),
  }
}

/** A row's role; a main agent's names it a main agent, after its parsed role if it has one. */
const agentName = ({ role, main }: AgentRow) =>
  !main ? named(role) : role === 'main' ? 'main agent' : `${named(role)} (main agent)`

const inputTokens = ({ tokens: t }: AgentRow) => t.input + t.cacheRead + t.cacheWrite

const AGENT_COLUMNS: ColumnDef<AgentRow>[] = [
  agentColumn('Agent', agentName, { text: true }),
  agentColumn('Model', (r) => named(r.model), { text: true }),
  agentColumn('Dispatches', (r) => r.dispatches, { dispatch: true }),
  agentColumn('Success', successPct, {
    cell: (r) => {
      const pct = successPct(r)
      return pct === null ? '—' : <Meter label="Success" pct={pct} />
    },
    dispatch: true,
  }),
  agentColumn('Blocked', (r) => r.blocked, { cell: (r) => <Flag n={r.blocked} />, dispatch: true }),
  agentColumn('No report', (r) => r.noReport, {
    cell: (r) => <Flag n={r.noReport} />,
    dispatch: true,
  }),
  agentColumn('Follow-ups', (r) => r.followups, { dispatch: true }),
  agentColumn('$ total', (r) => r.costUsd, { cell: (r) => money(r.costUsd) }),
  agentColumn('$ / dispatch', (r) => r.usdPerDispatch, {
    cell: (r) => money(r.usdPerDispatch),
    dispatch: true,
  }),
  agentColumn('Input Mtok', inputTokens, { cell: (r) => (inputTokens(r) / 1e6).toFixed(1) }),
  agentColumn('Output ktok', (r) => r.tokens.output, {
    cell: (r) => Math.round(r.tokens.output / 1e3),
  }),
  agentColumn('Cache hit', (r) => r.cacheHitPct, {
    cell: ({ cacheHitPct: pct }) =>
      pct === null ? '—' : <Meter label="Cache hit" pct={pct} text={`${pct.toFixed(1)}%`} />,
  }),
]

const agentRowId = (r: AgentRow) => JSON.stringify([r.main, r.role, r.model])

function AgentsSection({ agents }: { agents: AgentRow[] }) {
  return (
    <Section
      title="Agents & models"
      sub="Routing: which model for which lane. Success = completed, with no NEEDS_CONTEXT in the final report. Sorted by $."
    >
      <Panel>
        <DataTable columns={AGENT_COLUMNS} data={agents} getRowId={agentRowId} />
      </Panel>
    </Section>
  )
}

/** A per-repo column, numeric unless `text` is set; Unlinked sorts last either way, as in the tree table. */
function repoColumn(
  header: string,
  value: (r: RepoSums) => number | string,
  cell: (r: RepoSums) => ReactNode,
  text = false,
): ColumnDef<RepoSums> {
  return {
    id: header,
    header,
    accessorFn: (r) => (r.repo === null ? undefined : value(r)),
    sortUndefined: 'last',
    meta: { className: text ? ROOMY : `${ROOMY} ${NUMERIC}` } satisfies DataTableColumnMeta,
    cell: ({ row }) => cell(row.original),
  }
}

const hoursColumn = (header: string, ms: (r: RepoSums) => number) =>
  repoColumn(header, ms, (r) => timeLabel(ms(r)))

const waitShare = (r: RepoSums) => share(waited(r), r.activeMs)

/** The per-repo columns; until a permission prompt is recorded its column is a dash, not 0. */
const repoColumns = (recorded: boolean): ColumnDef<RepoSums>[] => [
  repoColumn(
    'Repo',
    (r) => r.repo as string,
    (r) => r.repo ?? 'Unlinked',
    true,
  ),
  hoursColumn('Questions', (r) => r.askMs),
  hoursColumn('Prompt wait', (r) => r.promptWaitMs),
  hoursColumn('Blocked', (r) => r.blockedMs),
  recorded
    ? hoursColumn('Permission', (r) => r.permissionMs)
    : repoColumn(
        'Permission',
        () => 0,
        () => '—',
      ),
  hoursColumn('Active', (r) => r.activeMs),
  repoColumn(
    'Wait share',
    (r) => waitShare(r) ?? -1,
    (r) => {
      const pct = waitShare(r)
      return pct === null ? '—' : <Meter label="Wait share" pct={pct} />
    },
  ),
]

const REPO_COLUMNS = repoColumns(true)
const REPO_COLUMNS_UNRECORDED = repoColumns(false)

const repoRowId = (r: RepoSums) => JSON.stringify(r.repo)

function BottleneckSection({ bottleneck }: { bottleneck: Bottleneck }) {
  const t = totals(bottleneck.days)
  const recordedSince = bottleneck.permissionWaits.recordedSince
  const chart = bottleneckChart(bottleneck.days, recordedSince)
  return (
    <Section
      title="Bottleneck"
      sub="Your own time in the loop: answering questions and plan approvals, idle until your next prompt, agents blocked on you, and permission prompts."
    >
      <Tiles>
        <StatTile
          label="Answering questions"
          value={timeLabel(t.askMs)}
          delta={{
            label: `${percent(share(t.askMs, t.activeMs))} of ${timeLabel(t.activeMs)} active`,
          }}
          hint="AskUserQuestion, ExitPlanMode"
        />
        <StatTile
          label="Waiting for your prompt"
          value={timeLabel(t.promptWaitMs)}
          delta={{ label: `${percent(share(t.promptWaitMs, t.activeMs))} of active` }}
          hint="last reply → your next message"
        />
        <StatTile
          label="Blocked (proxy)"
          value={timeLabel(t.blockedMs)}
          delta={{ label: `${t.blockedReports} blocked reports` }}
          hint="NEEDS_CONTEXT → next prompt or dispatch, less other waits"
        />
        <PermissionTile sums={t} waits={bottleneck.permissionWaits} />
      </Tiles>
      <div className="grid gap-3 lg:grid-cols-[minmax(0,3fr)_minmax(0,2fr)]">
        <Panel title="Time per day">
          <StackedBarChart
            data={chart.data}
            series={chart.series}
            xKey="day"
            xLabel="Day"
            xFormat={shortDay}
            format={hoursLabel}
            emptyMessage="No time in range"
          />
        </Panel>
        <Panel title="Per repo">
          <DataTable
            columns={recordedSince === null ? REPO_COLUMNS_UNRECORDED : REPO_COLUMNS}
            data={byRepo(bottleneck.days)}
            getRowId={repoRowId}
          />
          <p className="mt-2 text-xs text-muted-foreground">
            Waits at the same time in one session count once: as questions or prompt wait, then
            permission, then blocked. Wait share can pass 100%: blocked and subagent permission time
            fall outside the main agent&apos;s active time.
          </p>
        </Panel>
      </div>
    </Section>
  )
}

/** Permission waits, once the PermissionRequest hook has recorded any: open prompts count, with no time. */
function PermissionTile({ sums, waits }: { sums: BottleneckSums; waits: PermissionWaits }) {
  if (waits.recordedSince === null)
    return (
      <StatTile
        label="Permission prompts"
        unavailable="Not recorded"
        hint="no PermissionRequest hook received yet"
      />
    )
  const n = sums.permissionPrompts
  const prompts = `${n} ${n === 1 ? 'prompt' : 'prompts'}`
  return (
    <StatTile
      label="Permission prompts"
      value={timeLabel(sums.permissionMs)}
      delta={{ label: waits.open > 0 ? `${prompts}, ${waits.open} still open` : prompts }}
      hint={`recorded since ${shortDay(waits.recordedSince)}`}
    />
  )
}

/** A count tile; a real zero is muted. */
function Count({
  label,
  n,
  value = String(n),
  of,
  hint,
}: {
  label: string
  n: number
  value?: string
  of?: string
  hint?: string
}) {
  return (
    <StatTile
      label={label}
      value={value}
      muted={n === 0}
      delta={of === undefined ? undefined : { label: of }}
      hint={hint}
    />
  )
}

function WasteSection({ waste: w }: { waste: Waste }) {
  const top = w.noReportTop
  const peak = w.deepestPeak
  return (
    <Section
      title="Waste & rework"
      sub="What to change in the harness. Zeros are real counts, not missing data."
    >
      <Tiles>
        <Count
          label="Follow-ups to agents"
          n={w.followups}
          of={`of ${w.sendMessages} SendMessage`}
          hint="a dispatch that needed more"
        />
        <Count
          label="Blocked reports"
          n={w.blocked}
          of={`of ${w.dispatches} dispatches`}
          hint="NEEDS_CONTEXT"
        />
        <Count
          label="No report back"
          n={w.noReport}
          of={top ? `${named(top.role)} · ${named(top.model)}` : undefined}
          hint="no task notification"
        />
        <Count label="Compactions" n={w.compactions} of={`${w.clears} /clear rotations`} />
        <Count
          label="Context peaks ≥ 80%"
          n={w.contextPeaksOver80}
          of={peak ? `deepest ${Math.round(peak.pct)}% (${peak.model})` : undefined}
        />
        <Count
          label="API retries · errors"
          n={w.apiRetries + w.apiErrors}
          value={`${w.apiRetries} · ${w.apiErrors}`}
          of={`${w.promptTooLong} prompt-too-long`}
        />
        <Count label="Reopened issues" n={w.reopenedIssues} of={`${w.repos} repos`} />
        <Count label="Reverted PRs" n={w.revertedPrs} of={`${w.repos} repos`} />
      </Tiles>
    </Section>
  )
}
