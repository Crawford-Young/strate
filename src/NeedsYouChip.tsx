// The header's "N need you" chip and its popover: every wait on the user, tab or not (#69).
// Longest wait first; a tabbed wait's action goes to its tab, a tab-less one's copies the command
// that resumes it, or for a parked background job, attaches to it (#120): a parked row is
// one button, so a click anywhere on it copies. A blocked cloud session (#178) acts only
// through its cloud tab: nothing local resumes it.
import {
  Badge,
  Button,
  buttonVariants,
  ListRow,
  Popover,
  PopoverContent,
  PopoverTrigger,
  StatusDot,
} from '@crawfordyoung/ui'
import { ChevronDown } from 'lucide-react'
import { useState } from 'react'
import type { NeedsYou, Workstream } from './api'
import { duration } from './format'
import { useClock } from './hooks'

interface NeedsYouChipProps {
  /** At least one: the header leaves the chip out when nothing waits. */
  waits: NeedsYou[]
  /** Every workstream, live or not: names each wait. */
  sessions: Workstream[]
  /** The workstreams with a tab of their own. */
  tabs: Workstream[]
  onGoToTab: (id: number) => void
}

type Action =
  | { kind: 'tab'; tab: number }
  | { kind: 'copy'; command: string; label: string; wholeRow: boolean }
  | null

interface Row {
  key: string
  name: string
  what: string
  sinceMs: number | null
  action: Action
}

/** A wait's row: named for its workstream, acting on its tab or, a unit's, its director's. */
function toRow(wait: NeedsYou, sessions: Workstream[], tabIds: Set<number>): Row {
  const ws = sessions.find((w) => w.id === wait.workstream)
  const tab = ws && [ws.id, ws.director].find((id) => id !== null && tabIds.has(id))
  const action: Action =
    tab != null
      ? { kind: 'tab', tab }
      : wait.sessionId !== null && wait.source !== 'cloud'
        ? wait.bgId !== null
          ? {
              kind: 'copy',
              command: `claude attach ${wait.bgId}`,
              label: 'Copy attach',
              wholeRow: true,
            }
          : {
              kind: 'copy',
              command: `claude --resume ${wait.sessionId}`,
              label: 'Copy resume',
              wholeRow: false,
            }
        : null
  return {
    key: `${wait.source}:${wait.sessionId}:${wait.agentId}`,
    name:
      ws?.name ?? (wait.sessionId ? `session ${wait.sessionId.slice(0, 8)}` : 'unknown session'),
    // A registry wait with nothing named is a background session blocked on you.
    // A parked job is a background session blocked on you, not a live wait.
    what:
      wait.bgId !== null
        ? 'parked'
        : (wait.waitingFor ?? (wait.source === 'registry' ? 'blocked' : 'waiting')),
    sinceMs: wait.sinceMs,
    action,
  }
}

/**
 * Oldest start first; a wait with no start goes last. Sorting is stable, so ties (two with no start
 * give NaN, which sorts as equal) keep the read's order.
 */
const byLongestWait = (a: Row, b: Row) => (a.sinceMs ?? Infinity) - (b.sinceMs ?? Infinity)

const FIGURES = 'font-mono tabular-nums'

export function NeedsYouChip({ waits, sessions, tabs, onGoToTab }: NeedsYouChipProps) {
  const [open, setOpen] = useState(false)
  const tabIds = new Set(tabs.map((w) => w.id))
  const rows = waits.map((w) => toRow(w, sessions, tabIds)).sort(byLongestWait)
  const count = waits.length
  const goToTab = (id: number) => {
    setOpen(false)
    onGoToTab(id)
  }
  return (
    <Popover open={open} onOpenChange={setOpen}>
      <PopoverTrigger asChild>
        <Badge
          asChild
          variant="outline"
          // The library's badge rings on any focus, which sticks after a click: keyboard focus only.
          className="gap-1.5 hover:bg-item-hover focus:ring-0 focus:ring-offset-0 focus-visible:ring-2 focus-visible:ring-ring"
        >
          <button type="button">
            <StatusDot state="needs-you" />
            <span>
              <span className={FIGURES}>{count}</span> {count === 1 ? 'needs you' : 'need you'}
            </span>
            <ChevronDown aria-hidden className="size-3.5" />
          </button>
        </Badge>
      </PopoverTrigger>
      <PopoverContent aria-label="Waiting on you" align="end" className="w-[400px] p-1">
        <div className="flex justify-between px-2 pb-1.5 pt-2 text-xs text-muted-foreground">
          <span className="font-semibold text-foreground">Waiting on you</span>
          <span className={FIGURES}>{count}</span>
        </div>
        <ul>
          {rows.map((row) => (
            <WaitRow key={row.key} row={row} onGoToTab={goToTab} />
          ))}
        </ul>
      </PopoverContent>
    </Popover>
  )
}

type Copied = 'idle' | 'copied' | 'failed'

const COPIED_LABEL = { copied: 'Copied', failed: 'Copy failed' } as const

/**
 * One dense line: dot, name, what it waits for, how long, then its action. The action is a button
 * beside the line, or for a parked job the line is itself the button.
 */
function WaitRow({ row, onGoToTab }: { row: Row; onGoToTab: (id: number) => void }) {
  const now = useClock(row.sinceMs ?? 0)
  const [copied, setCopied] = useState<Copied>('idle')
  const { action } = row
  const copy = (command: string) => {
    // Cleared first, so the same result twice running is announced twice.
    setCopied('idle')
    void navigator.clipboard.writeText(command).then(
      () => setCopied('copied'),
      () => setCopied('failed'),
    )
  }
  const copyLabel = (label: string) => (copied === 'idle' ? label : COPIED_LABEL[copied])
  const actionButton = (label: string, onClick: () => void) => (
    <Button
      variant="link"
      size="xs"
      aria-label={`${label} for ${row.name}`}
      onClick={onClick}
      className="mr-1"
    >
      {label}
    </Button>
  )
  const leading = <StatusDot state="needs-you" />
  const age = row.sinceMs !== null && duration(now - row.sinceMs)
  const text = (
    <>
      <span className="mr-2 inline-block max-w-[9.5em] truncate align-bottom font-mono text-[13px]">
        {row.name}
      </span>
      <span className="text-xs text-muted-foreground">{row.what}</span>
    </>
  )
  return (
    <li className="rounded hover:bg-item-hover [&+&]:border-t [&+&]:border-border">
      {action?.kind === 'copy' && action.wholeRow ? (
        <ListRow
          asChild
          leading={leading}
          meta={
            <>
              {age}
              {/* Looks like the other rows' buttons; the row around it is the real one. */}
              <span
                className={buttonVariants({
                  variant: 'link',
                  size: 'xs',
                  className: '-my-1 -mr-1 ml-1',
                })}
              >
                {copyLabel(action.label)}
              </span>
            </>
          }
        >
          {/* The row's own hover colour shows through. */}
          <button
            type="button"
            onClick={() => copy(action.command)}
            className="hover:bg-transparent"
          >
            {text}
          </button>
        </ListRow>
      ) : (
        <ListRow
          leading={leading}
          meta={age}
          action={
            action?.kind === 'tab'
              ? actionButton('Go to tab', () => onGoToTab(action.tab))
              : action && actionButton(copyLabel(action.label), () => copy(action.command))
          }
        >
          {text}
        </ListRow>
      )}
      {action?.kind === 'copy' && (
        <span role="status" aria-live="polite" className="sr-only">
          {copyLabel('')}
        </span>
      )}
    </li>
  )
}
