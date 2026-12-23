// The Audit tree table: one row per node, its level named by a badge, every spec metric,
// sortable, expandable, and its $ or agent-hours split by day, role and model (#54).
// Unlinked stays last under any sort, and a row's name selects it (by path) for the row
// detail (#27 U2).
import {
  Badge,
  DataTable,
  InlineStackedBar,
  Sparkbars,
  ChartLegend,
  type DataTableColumnMeta,
  type InlineStackedBarSegment,
} from '@crawfordyoung/ui'
import type { ColumnDef, Row } from '@tanstack/react-table'
import { createContext, memo, useContext, useMemo, type ReactNode } from 'react'
import {
  compact,
  hoursLabel,
  measured,
  modelLabel,
  modelPalette,
  roleLabel,
  rolePalette,
  segments,
  shortDay,
  type Measure,
  type Palette,
} from './audit'
import type { AuditNode, AuditPath, Metrics, NodeKind, Slice } from './api'
import { duration, money } from './format'

/**
 * A numeric column, header and cells. Its sort button moves right, keeps the text font, and
 * right-aligns a label that wraps (a button centres it).
 */
export const NUMERIC =
  'text-right font-mono tabular-nums [&:is(td)]:whitespace-nowrap [&>button]:ml-auto [&>button]:text-right [&>button]:font-sans' as const

/**
 * This table's cells: less side padding than the library's, one line each, headers too, and rows
 * as tall as their content, not the library's 48px or more.
 */
const COMPACT = 'px-2.5 py-2 whitespace-nowrap [&:is(td)]:h-auto'

/**
 * The selected row's tint. `DataTable` can't mark its rows, so the Name cell carries the state;
 * the tint is on the cells, since the pinned one is opaque and would cover the row's.
 */
const SELECTED_ROW = '[&_tr:has([data-state=selected])>td]:bg-surface-raised'

/** Node kinds read from GitHub: only these can lack GitHub data worth flagging. */
const FROM_GITHUB = new Set(['epic', 'issue', 'pr'])

/** Each row's level, on its badge; the hierarchy has no Root or Group row. */
const LEVEL: Partial<Record<NodeKind, string>> = {
  repo: 'repo',
  topic: 'topic',
  unlinked: 'no issue',
  epic: 'epic',
  issue: 'issue',
  pr: 'PR',
  agent: 'agent',
}

/** A split's colours over the whole tree, and how its keys read. */
interface Split {
  name: string
  palette: Palette
  label: (key: string) => string
}

const pathOf = (row: Row<AuditNode>): AuditPath =>
  [...row.getParentRows(), row].map((r) => [r.original.kind, r.original.key])

const samePath = (a: AuditPath | null, b: AuditPath) => JSON.stringify(a) === JSON.stringify(b)

/**
 * A row id is its node path as JSON, so expanded rows stay put when a refresh inserts or
 * reorders siblings, and no key can read as two steps (a slug may hold `/` or `:`).
 */
const rowId = (n: AuditNode, _index: number, parent?: Row<AuditNode>): string =>
  JSON.stringify([...(parent ? (JSON.parse(parent.id) as AuditPath) : []), [n.kind, n.key]])

const tokenTotal = ({ tokens: t }: Metrics) => t.input + t.output + t.cacheRead + t.cacheWrite

/**
 * A sortable numeric column over a node's metrics. Unlinked's sort value is undefined and undefined
 * sorts last in either direction, which keeps Unlinked last; its cell still shows its value.
 */
function column(
  header: string,
  value: (m: Metrics, node: AuditNode) => number | string,
  cell: (m: Metrics, node: AuditNode) => ReactNode,
): ColumnDef<AuditNode> {
  return {
    id: header,
    header,
    accessorFn: (n) => (n.kind === 'unlinked' ? undefined : value(n.metrics, n)),
    sortUndefined: 'last',
    meta: { className: `${COMPACT} ${NUMERIC}` } satisfies DataTableColumnMeta,
    cell: ({ row }) => cell(row.original.metrics, row.original),
  }
}

/** A metric whose sort value is its shown number. */
const plain = (header: string, value: (m: Metrics) => number, show = (n: number) => String(n)) =>
  column(header, value, (m) => show(value(m)))

interface AuditTableProps {
  /** The rollup root: its children are the rows, and its splits pick the colours. */
  root: AuditNode
  /** The range's local days, one By day bar each. */
  days: string[]
  /** What the breakdown columns measure. */
  measure: Measure
  selected: AuditPath | null
  onSelect: (path: AuditPath, label: string) => void
  /** Rows can't be picked: the tree on screen is an older filter's, being replaced. */
  disabled?: boolean
}

/** Which row is picked, and picking one: what a Name cell reads apart from its column. */
type Picking = Required<Pick<AuditTableProps, 'selected' | 'onSelect' | 'disabled'>>
const PickingContext = createContext<Picking | null>(null)

/** A row's name, the button that picks it, and its level. */
function NameCell({ row }: { row: Row<AuditNode> }) {
  const { selected, onSelect, disabled } = useContext(PickingContext) as Picking
  const node = row.original
  const path = pathOf(row)
  const isSelected = samePath(selected, path)
  return (
    <span
      data-state={isSelected ? 'selected' : undefined}
      className="inline-flex items-center gap-1.5"
    >
      <button
        type="button"
        aria-pressed={isSelected}
        data-path={JSON.stringify(path)}
        // Not `disabled`: closing the row's detail meanwhile still hands it focus.
        aria-disabled={disabled}
        onClick={() => {
          if (!disabled) onSelect(path, node.label)
        }}
        // As wide as the name, so caret, name and badge share a line; past the cap it wraps,
        // mid-token if need be (window names have no spaces).
        className="w-max max-w-64 shrink-0 whitespace-normal wrap-anywhere rounded text-left not-aria-disabled:hover:underline focus:outline-none focus-visible:ring-2 focus-visible:ring-ring aria-disabled:cursor-not-allowed aria-pressed:font-semibold aria-pressed:text-accent"
      >
        {node.label}
      </button>
      <Badge variant="outline" data-testid="level" className="text-muted-foreground">
        {LEVEL[node.kind]}
      </Badge>
      {!node.github && FROM_GITHUB.has(node.kind) && (
        <Badge variant="outline" title="Known only from a window name: no GitHub data">
          no GitHub
        </Badge>
      )}
    </span>
  )
}

/**
 * One object for good: the table mounts a cell afresh when its `cell` function changes, which
 * drops focus from the name in it. So what changes reaches the cell through `PickingContext`.
 */
const NAME_COLUMN: ColumnDef<AuditNode> = {
  id: 'Name',
  header: 'Name',
  // Stays in view while the metric columns scroll sideways (#195). The library indents nested
  // rows, by an inline style, from 0.75rem: 0.25rem short of `pl-4`, which the margin adds.
  meta: {
    pinned: 'left',
    className: `${COMPACT} pl-4 [&[style]]:before:mr-1`,
  } satisfies DataTableColumnMeta,
  accessorFn: (n) => (n.kind === 'unlinked' ? undefined : n.label),
  sortUndefined: 'last',
  cell: ({ row }) => <NameCell row={row} />,
}

/** Memoized: Audit rerenders on every store change, which leaves these props alone. */
export const AuditTable = memo(function AuditTable({
  root,
  days,
  measure,
  selected,
  onSelect,
  disabled = false,
}: AuditTableProps) {
  const splits = useMemo(
    () => ({
      role: { name: 'Role', palette: rolePalette(root.metrics.byRole), label: roleLabel },
      model: { name: 'Model', palette: modelPalette(root.metrics.byModel), label: modelLabel },
    }),
    [root],
  )
  const columns = useMemo(() => columnsFor({ days, measure, splits }), [days, measure, splits])
  const picking = useMemo(() => ({ selected, onSelect, disabled }), [selected, onSelect, disabled])
  return (
    <div className="space-y-4">
      <div className="flex flex-wrap gap-x-8 gap-y-1.5">
        <Legend split={splits.role} />
        <Legend split={splits.model} />
      </div>
      <PickingContext value={picking}>
        <DataTable
          className={SELECTED_ROW}
          columns={columns}
          data={root.children}
          getSubRows={(n) => (n.children.length ? n.children : undefined)}
          getRowId={rowId}
          getRowLabel={(n) => `${n.kind} ${n.label}`}
        />
      </PickingContext>
    </div>
  )
})

/** A split's colour key: each named series, then Other when keys fold into it. */
function Legend({ split: { name, palette, label } }: { split: Split }) {
  // Keyed as the bar segments are, so Other never clashes with a key.
  const items = [...palette.named].map(([key, color]) => ({
    key: `slice:${key}`,
    label: label(key),
    color,
  }))
  if (palette.other !== null) items.push({ key: 'other', label: 'Other', color: palette.other })
  return (
    <div className="flex flex-wrap items-center gap-x-4 gap-y-1 text-xs">
      <span className="text-muted-foreground">{name}</span>
      <ChartLegend aria-label={`${name} colours`} items={items} />
    </div>
  )
}

/** A row's split as a thin stacked bar, its biggest share named under it. */
function SplitBar({
  name,
  bars,
  format,
}: {
  name: string
  bars: InlineStackedBarSegment[]
  format: (value: number) => string
}) {
  const total = bars.reduce((sum, b) => sum + b.value, 0)
  const top = bars.reduce<InlineStackedBarSegment | null>(
    (best, b) => (best === null || b.value > best.value ? b : best),
    null,
  )
  return (
    <InlineStackedBar
      name={name}
      segments={bars}
      format={format}
      label={
        top && total > 0 ? `${top.label} ${Math.round((top.value / total) * 100)}%` : undefined
      }
    />
  )
}

interface ColumnsFor {
  days: string[]
  measure: Measure
  splits: { role: Split; model: Split }
}

/** A breakdown column: not sortable, a bar per row. */
const breakdown = (header: string, cell: (n: AuditNode) => ReactNode): ColumnDef<AuditNode> => ({
  id: header,
  header,
  enableSorting: false,
  meta: { className: COMPACT } satisfies DataTableColumnMeta,
  cell: ({ row }) => cell(row.original),
})

function columnsFor({ days, measure, splits }: ColumnsFor): ColumnDef<AuditNode>[] {
  const format = measure === 'usd' ? money : hoursLabel
  const split = ({ name, palette, label }: Split, slices: Slice[]) => (
    <SplitBar
      name={`By ${name.toLowerCase()}`}
      bars={segments(slices, palette, measure, label)}
      format={format}
    />
  )
  return [
    NAME_COLUMN,
    column(
      'Elapsed',
      (m) => m.elapsedMs ?? -1,
      (m) => (m.elapsedMs === null ? '—' : `${duration(m.elapsedMs)}${m.open ? ' · open' : ''}`),
    ),
    plain('Active', (m) => m.activeMs, duration),
    // Subagent wall time, which the row detail's non-idle timeline does not match.
    plain('Agent-hours (wall)', (m) => m.agentMs, duration),
    plain('Waiting on you', (m) => m.waitMs, duration),
    column(
      '$',
      (m) => m.costUsd,
      (m) => `${money(m.costUsd)}${m.unpriced > 0 ? ` +${m.unpriced} unpriced` : ''}`,
    ),
    breakdown('By day', (n) => {
      const byDay = new Map(n.metrics.byDay.map((s) => [s.key, measured(s, measure)]))
      return (
        <Sparkbars
          name="By day"
          values={days.map((d) => byDay.get(d) ?? 0)}
          labels={days.map(shortDay)}
          format={format}
        />
      )
    }),
    breakdown('By role', (n) => split(splits.role, n.metrics.byRole)),
    breakdown('By model', (n) => split(splits.model, n.metrics.byModel)),
    plain('Tokens', tokenTotal, compact),
    plain('Sessions', (m) => m.sessions),
    plain('Agents', (m) => m.agents),
    plain('Peer messages', (m) => m.peerMessages),
    column(
      'Progress',
      (m) => (m.progress ? m.progress.completed / m.progress.total : -1),
      (m) => (m.progress ? `${m.progress.completed}/${m.progress.total}` : '—'),
    ),
  ]
}
