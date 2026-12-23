// The top bar: the app name, one tab per live orchestrator, then the needs-you chip (while anything
// waits) and the "Open audit" button on the right.
// Must render inside a `Tabs` (the strip is a TabsList).
import { Button, TabsList } from '@crawfordyoung/ui'
import { ChartColumnStacked } from 'lucide-react'
import { useEffect, useRef, type CSSProperties, type RefObject } from 'react'
import type { NeedsYou, Workstream } from './api'
import { NeedsYouChip } from './NeedsYouChip'
import { OrchestratorTab } from './OrchestratorTab'

// Scroll shadows: an edge of the strip is shaded while tabs are hidden past it. The first two
// layers scroll with the tabs (`local`) and cover the shadows once that end is reached.
const COVER = 'rgb(var(--surface)) 40%, rgb(var(--surface) / 0)'
const SHADE = 'rgb(var(--foreground) / 0.16), rgb(var(--foreground) / 0)'
const SCROLL_HINT: CSSProperties = {
  backgroundImage: [
    `linear-gradient(to right, ${COVER})`,
    `linear-gradient(to left, ${COVER})`,
    `linear-gradient(to right, ${SHADE})`,
    `linear-gradient(to left, ${SHADE})`,
  ].join(', '),
  backgroundPosition: 'left, right, left, right',
  backgroundSize: '40px 100%, 40px 100%, 16px 100%, 16px 100%',
  backgroundRepeat: 'no-repeat',
  backgroundAttachment: 'local, local, scroll, scroll',
}

interface HeaderProps {
  /** Every workstream, live or not. */
  sessions: Workstream[]
  /** The ones with a tab. */
  liveSessions: Workstream[]
  waits: NeedsYou[]
  onGoToTab: (id: number) => void
  /** The selected tab's value, as the `Tabs` sees it. */
  activeKey: string | null
  /** Focus returns here when the Audit view closes. */
  auditButtonRef: RefObject<HTMLButtonElement | null>
  onOpenAudit: () => void
}

export function Header({
  sessions,
  liveSessions,
  waits,
  onGoToTab,
  activeKey,
  auditButtonRef,
  onOpenAudit,
}: HeaderProps) {
  const stripRef = useRef<HTMLDivElement>(null)
  // Keep the selected tab visible in the (scrollbar-less) strip.
  useEffect(() => {
    stripRef.current
      ?.querySelector('[role="tab"][aria-selected="true"]')
      ?.scrollIntoView({ block: 'nearest', inline: 'nearest' })
  }, [activeKey, liveSessions.length])

  return (
    <header className="flex h-12 flex-none items-stretch gap-1 border-b border-border bg-surface px-3">
      <h1 className="flex items-center pl-1 pr-3 text-sm font-bold tracking-tight">strate</h1>
      {liveSessions.length > 0 && (
        <TabsList
          ref={stripRef}
          aria-label="Orchestrators"
          style={SCROLL_HINT}
          // Wheel and trackpad still scroll it; only the scrollbar is hidden.
          onWheel={(e) => {
            if (Math.abs(e.deltaY) > Math.abs(e.deltaX)) e.currentTarget.scrollLeft += e.deltaY
          }}
          className="relative h-full w-auto min-w-0 overflow-x-auto border-b-0 [scrollbar-width:none] [&::-webkit-scrollbar]:hidden"
        >
          {liveSessions.map((ws) => (
            <OrchestratorTab key={ws.id} ws={ws} />
          ))}
        </TabsList>
      )}
      <div className="flex-1" />
      {/* The tab strip gives way to these, by scrolling: the chip never wraps or shrinks (#84). */}
      <div className="flex flex-none items-center gap-1.5">
        {/* Unmounted with nothing waiting, so a wait that returns finds the list closed. */}
        {waits.length > 0 && (
          <NeedsYouChip
            waits={waits}
            sessions={sessions}
            tabs={liveSessions}
            onGoToTab={onGoToTab}
          />
        )}
        <Button
          ref={auditButtonRef}
          variant="outline"
          size="sm"
          onClick={onOpenAudit}
          className="gap-1.5"
        >
          <ChartColumnStacked aria-hidden className="size-3.5" />
          Open audit
        </Button>
      </div>
    </header>
  )
}
