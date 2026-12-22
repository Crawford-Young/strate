// The console body for a cloud session (#178): what the company's roster says of it, read-only.
// A cloud session's transcript, cost and context stay on claude.ai, so they read as unknown, never
// 0; its page opens in the browser, strate's only way to it (strate never controls an agent).
import { Alert, AlertDescription, Badge, Button } from '@crawfordyoung/ui'
import { ExternalLink } from 'lucide-react'
import { useState, type ReactNode } from 'react'
import { openCloudSession, type CloudAgent, type CloudRoster, type GraphAgent } from './api'
import { CLOUD_STATUS_LABEL, clockTime, isStale, rosterAge } from './format'
import { useClock } from './hooks'

interface CloudConsoleProps {
  agent: GraphAgent
  cloud: CloudAgent
  /** The roster it came from; null when the graph carries none. */
  roster: CloudRoster | null
  /** The console heading's id, which names this region. */
  labelledBy: string
}

const UNKNOWN = <span className="italic text-muted-foreground">unknown</span>

export function CloudConsole({ agent, cloud, roster, labelledBy }: CloudConsoleProps) {
  const { url } = cloud
  const written = roster?.writtenAtMs ?? null
  // Ticks on the roster's own minute, so its age changes exactly when its number does.
  const now = useClock(written ?? 0)
  const [failure, setFailure] = useState<string | null>(null)
  const open = (url: string) => {
    setFailure(null)
    openCloudSession(url).catch((e: unknown) => setFailure(String(e)))
  }
  const rows: [string, ReactNode][] = [
    ['Title', agent.name ?? <span className="italic text-muted-foreground">untitled</span>],
    ['Status', CLOUD_STATUS_LABEL[cloud.status]],
    ['Model', agent.model ?? UNKNOWN],
    ['Tags', cloud.tags.length > 0 ? cloud.tags.join(', ') : 'none'],
    [
      'Updated',
      <time dateTime={cloud.updatedAt} title={cloud.updatedAt} className="font-mono tabular-nums">
        {clockTime(cloud.updatedAt)}
      </time>,
    ],
    [
      'Roster',
      written === null ? (
        'not read yet'
      ) : (
        <span className="inline-flex items-center gap-1.5">
          <span className="font-mono tabular-nums">{rosterAge(written, now)}</span>
          {isStale(roster, now) && (
            <Badge asChild variant="warning" className="px-1.5 py-0 text-[10.5px]">
              <span>stale</span>
            </Badge>
          )}
        </span>
      ),
    ],
    ['Cost', UNKNOWN],
    ['Context', UNKNOWN],
    [
      'Transcript',
      <span className="italic text-muted-foreground">unknown: it stays on claude.ai</span>,
    ],
  ]
  if (url === null) rows.push(['Link', 'none in the roster'])
  return (
    // A stop of its own, so the keyboard can scroll it, as the transcript's is.
    <section
      aria-labelledby={labelledBy}
      tabIndex={0}
      className="relative min-h-0 flex-1 overflow-y-auto p-3 text-sm outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-ring"
    >
      <dl className="grid grid-cols-[auto_1fr] gap-x-4 gap-y-1.5 text-xs">
        {rows.map(([term, value]) => (
          <div key={term} className="contents">
            <dt className="text-muted-foreground">{term}</dt>
            <dd className="min-w-0 break-words">{value}</dd>
          </div>
        ))}
      </dl>
      {roster?.error != null && (
        <Alert variant="warning" className="mt-3">
          <AlertDescription>Last roster read failed: {roster.error}</AlertDescription>
        </Alert>
      )}
      {url !== null && (
        <Button variant="outline" size="sm" onClick={() => open(url)} className="mt-4 gap-1.5">
          <ExternalLink aria-hidden className="size-3.5" />
          Open in claude.ai
        </Button>
      )}
      {failure !== null && (
        <Alert variant="destructive" className="mt-2">
          <AlertDescription>Couldn&apos;t open the link: {failure}</AlertDescription>
        </Alert>
      )}
    </section>
  )
}
