import { Badge, StatusDot, TabsTrigger } from '@crawfordyoung/ui'
import { Cloud } from 'lucide-react'
import type { Workstream } from './api'
import { STATE_LABEL, money, nodeState } from './format'

/** One orchestrator tab: status dot, name (a cloud icon on a cloud tab), total $ and a needs-you badge. */
export function OrchestratorTab({ ws }: { ws: Workstream }) {
  return (
    <TabsTrigger
      value={String(ws.id)}
      // Inset: the scrolling strip clips a ring outside the tab.
      className="h-full gap-2 px-3.5 font-mono text-[13px] focus-visible:ring-inset focus-visible:ring-offset-0"
    >
      <StatusDot state={nodeState(ws.state)} label={STATE_LABEL[ws.state]} />
      {ws.cloud && <Cloud aria-hidden className="size-3.5 text-muted-foreground" />}
      {ws.fallback ? (
        <span
          className="italic text-muted-foreground"
          title="Unnamed: no /rename yet, so named from its cwd and branch"
        >
          {ws.name}
          <span className="sr-only"> (unnamed)</span>
        </span>
      ) : (
        <span>
          {ws.name}
          {ws.cloud && <span className="sr-only"> (cloud)</span>}
        </span>
      )}
      <span className="font-sans text-xs tabular-nums text-muted-foreground">
        {money(ws.costUsd)}
      </span>
      {ws.needsYou > 0 && (
        // The dot already says "needs you" to assistive tech.
        <Badge variant="warning" aria-hidden="true" className="px-2 py-px font-sans text-[11px]">
          needs you
        </Badge>
      )}
    </TabsTrigger>
  )
}
