import { Badge, StatusDot, TabsTrigger } from '@crawfordyoung/ui'
import { Cloud } from 'lucide-react'
import type { Tab } from './api'
import { STATE_LABEL, money, nodeState } from './format'

const UNLINKED = 'Unlinked: its orchestrator is charged to no repo, epic, issue, PR or topic'

/** One orchestrator tab: status dot, name (cut off when long), total $ and a needs-you badge. */
export function OrchestratorTab({ tab }: { tab: Tab }) {
  return (
    <TabsTrigger
      value={String(tab.id)}
      // Inset: the scrolling strip clips a ring outside the tab.
      className="h-full gap-2 px-3.5 font-mono text-[13px] focus-visible:ring-inset focus-visible:ring-offset-0"
    >
      <StatusDot state={nodeState(tab.state)} label={STATE_LABEL[tab.state]} />
      {tab.cloud && <Cloud aria-hidden className="size-3.5 text-muted-foreground" />}
      <span
        className={tab.fallback ? 'italic text-muted-foreground' : undefined}
        // Its own line: a direction override in the name ends at the line break.
        title={tab.fallback ? `${tab.name}\n${UNLINKED}` : tab.name}
      >
        {/* A box of its own (`block`), not only <bdi>'s isolate: a stray U+2069 or U+2029 in a
            name ends an inline isolate, and the override after it reaches the text around it. */}
        <bdi className="block max-w-[32ch] truncate">{tab.name}</bdi>
        {tab.fallback && <span className="sr-only"> (unlinked)</span>}
        {!tab.fallback && tab.cloud && <span className="sr-only"> (cloud)</span>}
      </span>
      <span className="font-sans text-xs tabular-nums text-muted-foreground">
        {money(tab.costUsd)}
      </span>
      {tab.needsYou > 0 && (
        // The dot already says "needs you" to assistive tech.
        <Badge variant="warning" aria-hidden="true" className="px-2 py-px font-sans text-[11px]">
          needs you
        </Badge>
      )}
    </TabsTrigger>
  )
}
