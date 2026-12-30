// The Audit row detail (#27 U2): the per-day timeline of the selected row, docked at the bottom.
// It reads only while mounted, and not while Audit is hidden.
import { Alert, AlertDescription, DayTimeline } from '@crawfordyoung/ui'
import { X } from 'lucide-react'
import { useId, useRef } from 'react'
import type { AuditFilter, AuditPath } from './api'
import { shortDay } from './audit'
import { useEscape } from './hooks'
import { IconButton } from './IconButton'
import { LoadingState } from './States'
import { useTimeline } from './useTimeline'

// Legend order, which also sets each kind's colour. The agent spans are non-idle subagent time,
// not the table column's wall time, and run in the sub lane under the main agent's.
const KINDS = [
  { key: 'active', label: 'Active' },
  { key: 'wait', label: 'Waiting on you' },
  { key: 'agent', label: 'Agent (non-idle)', lane: 'sub' },
] as const

interface AuditDetailProps {
  filter: AuditFilter
  path: AuditPath
  label: string
  /** False while Audit is hidden. */
  active: boolean
  /** Moves when Audit rereads (on show, after a refresh). */
  version: number
  /** Told whether focus should move to the row the detail showed. */
  onClose: (moveFocus: boolean) => void
}

export function AuditDetail({ filter, path, label, active, version, onClose }: AuditDetailProps) {
  const { days, error } = useTimeline(filter, path, active, version)
  const headingId = useId()
  const ref = useRef<HTMLElement>(null)
  useEscape(active, ref, onClose)
  return (
    <aside
      ref={ref}
      aria-label="Row detail"
      className="flex h-full flex-col border-t border-border bg-surface"
    >
      <header className="flex flex-none items-center gap-3 border-b border-border px-4 py-2">
        <h2 id={headingId} className="truncate text-sm font-semibold">
          {label}
        </h2>
        <p className="flex-1 truncate text-xs text-muted-foreground">
          Active, waiting and subagent time (non-idle) per day.
        </p>
        <IconButton label="Close row detail" icon={X} onClick={() => onClose(true)} />
      </header>
      {/* A stop of its own, so the keyboard can scroll the timeline; the heading names it. */}
      <div
        role="region"
        aria-labelledby={headingId}
        tabIndex={0}
        className="relative min-h-0 flex-1 overflow-auto p-4 outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-ring"
      >
        {error !== null && (
          <Alert variant="destructive">
            <AlertDescription>{error}</AlertDescription>
          </Alert>
        )}
        {days === null ? (
          error === null && <LoadingState message="Loading timeline…" />
        ) : (
          <DayTimeline
            days={days}
            dayFormat={shortDay}
            kinds={KINDS}
            emptyMessage="No activity in this range."
          />
        )}
      </div>
    </aside>
  )
}
