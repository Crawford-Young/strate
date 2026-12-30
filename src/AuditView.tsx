// The full-screen Audit view (#27): one bar (the "Audit" heading, the controls, Refresh GitHub,
// Export CSV and "Back to live"), then two tabs. Spend holds the KPI tiles, a daily chart stacked by
// the tree's top rows, the tree table with its breakdown columns (#54) and, docked below, the
// selected row's timeline; Performance holds the performance sections (#51). One read serves the
// chart and the tree. It stays mounted while hidden, like LiveShell, reads nothing then, and
// takes focus each time it is shown. It reads when shown, when a control changes, after
// Refresh GitHub and when indexing ends, never on any other store change or on a timer. While the
// engine is indexing it says so: in place of an empty rollup, else over totals still changing.
import {
  Alert,
  AlertDescription,
  Button,
  ResizableHandle,
  ResizablePanel,
  ResizablePanelGroup,
  StackedBarChart,
  Tabs,
  TabsContent,
  TabsList,
  TabsTrigger,
} from '@crawfordyoung/ui'
import { ChevronLeft } from 'lucide-react'
import { useCallback, useEffect, useMemo, useRef, useState } from 'react'
import { flushSync } from 'react-dom'
import {
  auditRefresh,
  writeExport,
  type Audit,
  type AuditFilter,
  type AuditPath,
  type GithubError,
} from './api'
import {
  dailyChart,
  dayRange,
  groupGithubErrors,
  hasPath,
  hoursLabel,
  lastDays,
  repoChips,
  shortDay,
} from './audit'
import { AuditControls, PRESET_DAYS, type Controls } from './AuditControls'
import { AuditDetail } from './AuditDetail'
import { AuditTable } from './AuditTable'
import { toCsv } from './csv'
import { COVERED_RING } from './focus'
import { money } from './format'
import { useEngineStatus } from './hooks'
import { KpiTiles, PerformanceView } from './PerformanceView'
import { LoadingState } from './States'
import { useAudit } from './useAudit'
import { usePerformance } from './usePerformance'

interface AuditViewProps {
  hidden: boolean
  onBack: () => void
}

type Tab = 'spend' | 'performance'

// The library's offset ring, drawn inside the tab's box, as on the live view's tabs.
const TAB_RING = 'focus-visible:ring-inset focus-visible:ring-offset-0'

const START: Controls = {
  range: '7d',
  custom: { from: '', to: '' },
  repos: [],
  measure: 'usd',
}

const leftOut = (n: number) =>
  n === 1
    ? '1 request has no usable time, so no date range’s totals include it.'
    : `${n} requests have no usable time, so no date range’s totals include them.`

const samePath = (a: AuditPath, b: AuditPath) => JSON.stringify(a) === JSON.stringify(b)

export function AuditView({ hidden, onBack }: AuditViewProps) {
  const headingRef = useRef<HTMLHeadingElement>(null)
  useEffect(() => {
    if (!hidden) (headingRef.current as HTMLHeadingElement).focus()
  }, [hidden])
  // Moving it rereads what is shown: each time Audit is shown, after a GitHub refresh and when
  // indexing ends.
  const [version, setVersion] = useState(0)
  const [wasHidden, setWasHidden] = useState(hidden)
  if (hidden !== wasHidden) {
    setWasHidden(hidden)
    if (!hidden) setVersion((v) => v + 1)
  }
  const engine = useEngineStatus(!hidden)
  const indexing = engine === 'indexing'
  const statusError = typeof engine === 'object' ? (engine?.error ?? null) : null
  // The reread that indexing's end started is not in yet.
  const [rereading, setRereading] = useState(false)
  const [wasEngine, setWasEngine] = useState(engine)
  if (engine !== wasEngine) {
    setWasEngine(engine)
    // Live after any other answer: what was read under that one may predate the end.
    if (engine === 'live' && wasEngine !== null) {
      setVersion((v) => v + 1)
      setRereading(true)
    }
  }
  const [github, setGithub] = useState({ busy: false, error: null as string | null })
  // auditRefresh resolves once the fetch is stored, so the reread after it sees the new rows.
  const refreshGithub = async () => {
    setGithub({ busy: true, error: null })
    try {
      await auditRefresh()
      setGithub({ busy: false, error: null })
      setVersion((v) => v + 1)
    } catch (e) {
      setGithub({ busy: false, error: String(e) })
    }
  }

  const [controls, setControls] = useState(START)
  const [tab, setTab] = useState<Tab>('spend')
  // The selected row, for the row detail.
  const [selected, setSelected] = useState<{ path: AuditPath; label: string } | null>(null)
  // Stable, so the memoized table skips rerenders that change none of its props.
  const select = useCallback(
    (path: AuditPath, label: string) =>
      setSelected((s) => (s && samePath(s.path, path) ? null : { path, label })),
    [],
  )
  const [exportError, setExportError] = useState<string | null>(null)
  const change = (patch: Partial<Controls>) => setControls((c) => ({ ...c, ...patch }))

  // Recomputed each render, so the range rolls over at local midnight.
  const days =
    controls.range === 'custom'
      ? controls.custom
      : lastDays(PRESET_DAYS[controls.range], new Date())
  const filter: AuditFilter = { ...days, repos: controls.repos }
  // Read only once the engine has answered: a rollup older than a `live` answer is never reread.
  const reading = !hidden && engine !== null
  const main = useAudit(filter, reading, version)
  if (rereading && !main.pending) setRereading(false)
  // Indexing, or the reread its end started is still due: the totals are not final.
  const unsettled = indexing || (rereading && main.pending)
  const empty = main.audit?.root.children.length === 0
  // An empty rollup that may not be all there is: it is never shown as no data.
  const doubted = main.error !== null || statusError !== null
  // What is on screen may not be this filter's: still being read, or its read failed.
  const outdated = main.pending || main.error !== null
  const perf = usePerformance(filter, reading, version)
  // The performance figures alone are behind; while the rollup is too, main's mark covers them.
  const perfBehind = perf.pending && !main.pending
  const chart = useMemo(
    () => main.audit && dailyChart(main.audit, controls.measure, days.from, days.to),
    [main.audit, controls.measure, days.from, days.to],
  )
  // Stable per range, so the memoized table only redraws when something it shows changes.
  const range = useMemo(() => dayRange(days.from, days.to), [days.from, days.to])
  // Listed from the read itself, which names every repo in range whatever the filter.
  const repos = repoChips(main.audit, controls.repos)
  // A row a new repo or range no longer holds is no longer selected.
  const shown = selected && main.audit && hasPath(main.audit.root, selected.path) ? selected : null

  const breakdownRef = useRef<HTMLElement>(null)
  // Focus goes back to the row the detail showed, or to the table when that row is collapsed.
  // Looked up after the close renders, since the table redraws its rows on a selection change.
  const closeDetail = (moveFocus: boolean) => {
    flushSync(() => setSelected(null))
    // The resize handle goes with the detail, though it is not in it.
    if (!moveFocus && document.activeElement !== document.body) return
    const path = JSON.stringify((shown as NonNullable<typeof shown>).path)
    const breakdown = breakdownRef.current as HTMLElement
    const rows = breakdown.querySelectorAll<HTMLElement>('button[data-path]')
    const row = [...rows].find((b) => b.dataset.path === path)
    ;(row ?? breakdown).focus()
  }

  // The full tree under the current filter; the app asks where to save it.
  const exportCsv = async () => {
    setExportError(null)
    try {
      await writeExport(toCsv(main.audit as Audit), `strate-audit-${days.from}_${days.to}.csv`)
    } catch (e) {
      setExportError(String(e))
    }
  }

  return (
    // The page never scrolls: the main panel does, alone.
    <div
      hidden={hidden}
      className="relative flex min-h-0 flex-1 flex-col overflow-hidden bg-background text-foreground"
    >
      <AuditControls
        title={
          <h1
            ref={headingRef}
            tabIndex={-1}
            className="rounded px-1 text-sm font-bold tracking-tight outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-ring"
          >
            Audit
          </h1>
        }
        value={controls}
        days={days}
        onChange={change}
        repos={repos}
        actions={
          <>
            <Button
              variant="outline"
              size="sm"
              disabled={github.busy}
              onClick={() => void refreshGithub()}
            >
              {github.busy ? 'Refreshing…' : 'Refresh GitHub'}
            </Button>
            <Button
              variant="outline"
              size="sm"
              disabled={main.audit === null || outdated}
              onClick={() => void exportCsv()}
            >
              Export CSV
            </Button>
            {/* It sits where the live header's "Open audit" does, so the two swap in place. */}
            <Button variant="outline" size="sm" onClick={onBack} className="gap-1.5">
              <ChevronLeft aria-hidden className="size-3.5" />
              Back to live
            </Button>
          </>
        }
      />
      <ResizablePanelGroup id="strate-audit" orientation="vertical" className="min-h-0 flex-1">
        <ResizablePanel id="audit-main" minSize="20%" className="relative">
          {/* The panel's own box scrolls (react-resizable-panels sets overflow: auto on it), so
              main is not a scroll box too: nested, the two drew two scrollbars (#54). */}
          <main aria-busy={main.pending} className="space-y-4 p-4 aria-busy:opacity-70">
            {exportError !== null && (
              <Alert variant="destructive">
                <AlertDescription>Export failed: {exportError}</AlertDescription>
              </Alert>
            )}
            {github.error !== null && (
              <Alert variant="destructive">
                <AlertDescription>GitHub refresh failed: {github.error}</AlertDescription>
              </Alert>
            )}
            {main.error !== null && (
              <Alert variant="destructive">
                <AlertDescription>{main.error}</AlertDescription>
              </Alert>
            )}
            {statusError !== null && (
              <Alert variant="destructive">
                <AlertDescription>Status read failed: {statusError}</AlertDescription>
              </Alert>
            )}
            {perf.error !== null && (
              <Alert variant="destructive">
                <AlertDescription>Performance read failed: {perf.error}</AlertDescription>
              </Alert>
            )}
            {main.audit === null ? (
              main.error === null && (
                <LoadingState message={unsettled ? 'Indexing…' : 'Loading audit…'} />
              )
            ) : (
              <>
                {unsettled && !empty && (
                  <Alert role="status" variant="warning">
                    <AlertDescription>Indexing… These totals are still changing.</AlertDescription>
                  </Alert>
                )}
                {main.audit.undated > 0 && (
                  <Alert role="status" variant="warning">
                    <AlertDescription>{leftOut(main.audit.undated)}</AlertDescription>
                  </Alert>
                )}
                {main.audit.githubErrors.length > 0 && (
                  <GithubBanner errors={main.audit.githubErrors} />
                )}
                {empty && (unsettled || doubted) ? (
                  unsettled && <LoadingState message="Indexing…" />
                ) : (
                  <Tabs value={tab} onValueChange={(t) => setTab(t as Tab)}>
                    <TabsList>
                      <TabsTrigger value="spend" className={TAB_RING}>
                        Spend
                      </TabsTrigger>
                      <TabsTrigger value="performance" className={TAB_RING}>
                        Performance
                      </TabsTrigger>
                    </TabsList>
                    {/* Both stay mounted, so a table keeps its expanded rows and its sort. */}
                    <TabsContent
                      value="spend"
                      forceMount
                      hidden={tab !== 'spend'}
                      className="space-y-3"
                    >
                      {perf.performance && (
                        <div aria-busy={perfBehind} className="space-y-3 aria-busy:opacity-70">
                          <KpiTiles
                            headline={main.audit.headline}
                            outcome={perf.performance.outcome}
                          />
                        </div>
                      )}
                      {chart && (
                        <section aria-label="Per day" className="space-y-2">
                          <h2 className="text-xs font-medium text-muted-foreground">
                            {controls.measure === 'usd' ? '$' : 'Agent-hours'} per day, stacked by
                            repo
                          </h2>
                          <StackedBarChart
                            data={chart.data}
                            series={chart.series}
                            xKey="day"
                            xLabel="Day"
                            xFormat={shortDay}
                            format={controls.measure === 'usd' ? money : hoursLabel}
                          />
                        </section>
                      )}
                      <section
                        ref={breakdownRef}
                        aria-label="Breakdown"
                        tabIndex={-1}
                        className={`relative outline-none ${COVERED_RING}`}
                      >
                        <AuditTable
                          root={main.audit.root}
                          days={range}
                          measure={controls.measure}
                          selected={shown?.path ?? null}
                          onSelect={select}
                          disabled={outdated}
                        />
                      </section>
                    </TabsContent>
                    <TabsContent
                      value="performance"
                      forceMount
                      hidden={tab !== 'performance'}
                      aria-busy={perfBehind}
                      className="space-y-4 aria-busy:opacity-70"
                    >
                      {perf.performance && (
                        <PerformanceView
                          headline={main.audit.headline}
                          performance={perf.performance}
                        />
                      )}
                    </TabsContent>
                  </Tabs>
                )}
              </>
            )}
          </main>
        </ResizablePanel>
        {/* On Spend only, where its row is: closing it hands focus back there. */}
        {tab === 'spend' && shown && (
          <>
            <ResizableHandle />
            <ResizablePanel id="audit-detail" defaultSize="38%" minSize="15%" className="relative">
              <AuditDetail
                filter={filter}
                path={shown.path}
                label={shown.label}
                active={!hidden}
                version={version}
                onClose={closeDetail}
              />
            </ResizablePanel>
          </>
        )}
      </ResizablePanelGroup>
    </div>
  )
}

/**
 * The repos whose GitHub data is missing or stale, each message once; the control bar's Refresh
 * GitHub asks again. The list is capped and scrolls, so long or many messages keep the banner small.
 */
function GithubBanner({ errors }: { errors: GithubError[] }) {
  return (
    <Alert variant="warning">
      <AlertDescription>GitHub data is missing or stale.</AlertDescription>
      {/* Beside the description, not in it: that one is a <p>. */}
      <ul
        aria-label="GitHub errors"
        tabIndex={0}
        className="-mx-1 max-h-24 overflow-y-auto rounded px-1 text-sm whitespace-pre-wrap text-foreground outline-none [overflow-wrap:anywhere] focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-ring"
      >
        {groupGithubErrors(errors).map((group) => (
          <li key={group.who}>
            {group.who}: {group.error}
          </li>
        ))}
      </ul>
    </Alert>
  )
}
