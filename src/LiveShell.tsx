// The live view: the header, then two resizable panels, the canvas centre and the console right.
// The console opens when a node is selected and shows its transcript, or for a cloud session (#178)
// what the roster says of it. A picked search result (#20) opens there too, live or past, read-only
// and marked History. Audit is the only full-screen view:
// while it shows, this view stays mounted, `hidden` instead, so its state survives the visit.
import {
  Badge,
  ResizableHandle,
  ResizablePanel,
  ResizablePanelGroup,
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
  Tabs,
} from '@crawfordyoung/ui'
import { CloudOff, MousePointerClick, X } from 'lucide-react'
import { useEffect, useImperativeHandle, useRef, useState, type Ref, type RefObject } from 'react'
import {
  listing,
  liveGraph,
  needsYou,
  status,
  tabs,
  type GraphAgent,
  type SearchResult,
  type Tab,
} from './api'
import { Canvas, agentName } from './Canvas'
import { CloudConsole } from './CloudConsole'
import { AgentTranscript } from './Console'
import { Header } from './Header'
import { COVERED_RING } from './focus'
import { daySpan } from './format'
import { useEscape, useLoad, useStoreVersion } from './hooks'
import { IconButton } from './IconButton'
import { MIN_SIZE, type Layout } from './layout'
import { IconEmptyState } from './States'
import { usePanels } from './usePanels'

/** The tab and node the user picked; `tab` null means "none yet", so the first live tab shows. */
interface Selection {
  tab: number | null
  agent: number | null
  /** An earlier link of the picked chain whose transcript shows; null means the latest. */
  link: number | null
}
const NONE: Selection = { tab: null, agent: null, link: null }

/** Has its own place in the strip: live and not nested under a director's tab. */
const inStrip = (w: Tab) => w.live && w.director === null

const isLive = (sessions: Tab[], id: number | null) =>
  sessions.some((w) => inStrip(w) && w.id === id)

/** The search result the console shows in place of a picked node, and which of its rows. */
interface History {
  result: SearchResult
  viewed: number
}

export interface LiveShellHandle {
  /** Opens the console on a search result. The live view must be showing. */
  openHistory: (result: SearchResult) => void
  /** Moves focus to the open console's heading. */
  focusConsole: () => void
}

interface LiveShellProps {
  ref?: Ref<LiveShellHandle>
  hidden: boolean
  auditButtonRef: RefObject<HTMLButtonElement | null>
  onOpenAudit: () => void
}

/** The console heading's id: it names the transcript's scroll region. */
const HEADING_ID = 'console-heading'

/** An agent's charge key and where it came from, or that it has none. */
const chargeLine = (a: GraphAgent) =>
  a.chargeKey === null ? 'no charge' : `charge ${a.chargeKey} from ${a.chargeSource}`

/** Picks a `/clear` chain's link by its place in start order. */
function ChainLinks(props: { links: number[]; viewed: number; onPick: (link: number) => void }) {
  const { links, viewed, onPick } = props
  return (
    <Select value={String(viewed)} onValueChange={(v) => onPick(Number(v))}>
      <SelectTrigger aria-label="Chain link" className="h-7 w-auto flex-none gap-1 px-2 text-xs">
        <SelectValue>{`${links.indexOf(viewed) + 1}/${links.length}`}</SelectValue>
      </SelectTrigger>
      <SelectContent>
        {links.map((l, i) => (
          <SelectItem key={l} value={String(l)}>
            {`${i + 1}/${links.length}${i === links.length - 1 ? ' latest' : ''}`}
          </SelectItem>
        ))}
      </SelectContent>
    </Select>
  )
}

export function LiveShell({ ref, hidden, auditButtonRef, onOpenAudit }: LiveShellProps) {
  const version = useStoreVersion(hidden)
  const [selection, setSelection] = useState<Selection>(NONE)
  const overview = useLoad('overview', version, async () => {
    // Before the tabs: `read` said of tabs from before the read would claim there are none.
    const listed = await listing()
    const loaded = await Promise.all([status(), tabs(), needsYou(), listed])
    // A pick whose session is gone is forgotten, with its node, so neither returns if the tab
    // reappears. Done as the data lands, in the same batch as the data, since that is the only time the live set changes.
    setSelection((s) => (s.tab === null || isLive(loaded[1], s.tab) ? s : NONE))
    return loaded
  })
  // Apart from the selection, so a session that stops doesn't close what is being read.
  const [history, setHistory] = useState<History | null>(null)
  // A new tab shows with no node selected.
  const pickTab = (tab: number) => {
    setHistory(null)
    setSelection({ tab, agent: null, link: null })
  }
  // Returns the same object when nothing changes, so a repeated layout event rerenders nothing.
  // A new node starts on its latest link; a chain's own follow keeps an earlier pick.
  const setAgent = (agent: number | null, keepLink = false) =>
    setSelection((s) => (s.agent === agent ? s : { ...s, agent, link: keepLink ? s.link : null }))
  const panels = usePanels()
  const canvasRef = useRef<HTMLElement>(null)
  // A pointer drag of the panel handle, as the panel library has it: the handle reads
  // `data-separator="active"` from a pointerdown the library takes (on the line or in the hit
  // margin beside it, where the pointerdown lands on a panel) until the release, a pointercancel
  // or the window's blur. The canvas holds the graph still meanwhile. Keyboard resizing is no drag.
  const handleRef = useRef<HTMLDivElement>(null)
  const [resizing, setResizing] = useState(false)
  useEffect(() => {
    const handle = handleRef.current as HTMLDivElement
    const observer = new MutationObserver(() =>
      setResizing(handle.getAttribute('data-separator') === 'active'),
    )
    observer.observe(handle, { attributeFilter: ['data-separator'] })
    return () => observer.disconnect()
  }, [])

  const [storeStatus, sessions, waits, listed] =
    overview && 'value' in overview ? overview.value : [null, [], [], 'waiting' as const]
  // Only live, top-level sessions get a tab: past ones belong to the audit view, and units
  // show on their director's canvas.
  const liveSessions = sessions.filter(inStrip)
  const active = liveSessions.find((w) => w.id === selection.tab) ?? liveSessions[0] ?? null
  const activeKey = active && String(active.id)
  const picked = selection.agent

  const graphLoad = useLoad(activeKey, version, () => liveGraph(Number(activeKey)))
  const currentGraphLoad = graphLoad?.target === activeKey ? graphLoad : null
  const graph = currentGraphLoad && 'value' in currentGraphLoad ? currentGraphLoad.value : undefined
  const error =
    (overview && 'error' in overview ? overview.error : null) ??
    (currentGraphLoad && 'error' in currentGraphLoad ? currentGraphLoad.error : null)
  // A picked orchestrator names its whole `/clear` chain: after a /clear the chain draws its next
  // link, a new row, and the pick follows it there (#133).
  const selectedAgent =
    picked === null
      ? undefined
      : graph?.agents.find((a) => a.id === picked || a.links.includes(picked))
  const agentId = selectedAgent?.id ?? picked
  // Kept, so the latest link's transcript stays open should the chain leave the canvas too.
  if (agentId !== picked) setAgent(agentId, true)
  // A chain that left the canvas forgets its earlier pick, and stays reset if it is drawn again.
  if (graph && picked !== null && !selectedAgent && selection.link !== null)
    setSelection((s) => ({ ...s, link: null }))
  // Re-picking the drawn link means "latest", so a later /clear is followed again.
  const pickLink = (link: number) =>
    setSelection((s) => ({ ...s, link: link === agentId ? null : link }))
  // A finished agent leaves the canvas but its transcript stays open, so the heading keeps its name.
  const [lastNamed, setLastNamed] = useState<{ id: number; name: string; charge: string } | null>(
    null,
  )
  const named = selectedAgent && {
    id: selectedAgent.id,
    name: agentName(selectedAgent),
    charge: chargeLine(selectedAgent),
  }
  if (
    named &&
    (lastNamed?.id !== named.id ||
      lastNamed.name !== named.name ||
      lastNamed.charge !== named.charge)
  )
    setLastNamed(named)
  const shown = named ?? (lastNamed?.id === agentId ? lastNamed : null)
  const heading = history ? agentName(history.result) : shown ? shown.name : 'Console'
  const subline = history
    ? [daySpan(history.result.firstMs, history.result.lastMs), history.result.cwd]
        .filter(Boolean)
        .join(' · ')
    : shown?.charge
  // A chain of several links lists them, in start order, the drawn one last. A chosen link the
  // chain no longer lists reads as the latest.
  const links = (history ? history.result : selectedAgent)?.links ?? []
  const viewed = history ? history.viewed : (links.find((l) => l === selection.link) ?? agentId)

  const headingRef = useRef<HTMLHeadingElement>(null)
  useImperativeHandle(ref, () => ({
    openHistory: (result) => {
      setAgent(null)
      setHistory({ result, viewed: result.id })
      panels.open('console')
    },
    focusConsole: () => (headingRef.current as HTMLHeadingElement).focus(),
  }))
  // A search result can be at work in another live session than the tab's, which that session's own
  // graph tells. A past one has no live session, so nothing more is read for it.
  const historySession =
    history && sessions.find((w) => w.live && w.sessionId === history.result.sessionId)
  const historyKey =
    historySession && historySession.id !== active?.id ? String(historySession.id) : null
  const historyLoad = useLoad(historyKey, version, () => liveGraph(Number(historyKey)))
  const historyGraph =
    historyLoad?.target === historyKey && 'value' in historyLoad ? historyLoad.value : null
  const working = [graph, historyGraph].some((g) =>
    g?.agents.some((a) => a.id === viewed && a.state === 'working'),
  )

  const selectAgent = (id: number) => {
    setHistory(null)
    setAgent(id)
    panels.open('console')
  }
  const closeConsole = (moveFocus: boolean) => {
    if (moveFocus) {
      // The console unmounts once collapsed; keep focus on the node it showed.
      const canvas = canvasRef.current as HTMLElement
      const card = canvas.querySelector<HTMLElement>(`[data-agent="${agentId}"]`)
      ;(card ?? canvas).focus()
    }
    panels.close('console')
  }
  const consoleRef = useRef<HTMLElement>(null)
  // Not mid-drag: the library still holds the handle and would open the console again.
  useEscape(!hidden && !resizing && panels.prefs.console.open, consoleRef, closeConsole)
  // However the console closes (×, drag), what it showed goes with it.
  const onLayout = (layout: Layout) => {
    if (layout.console === 0) {
      setAgent(null)
      setHistory(null)
    }
    panels.onLayout(layout)
  }

  return (
    <Tabs
      value={activeKey ?? ''}
      onValueChange={(value) => pickTab(Number(value))}
      hidden={hidden}
      className="flex min-h-0 flex-1 flex-col bg-background text-foreground"
    >
      <Header
        sessions={sessions}
        liveSessions={liveSessions}
        waits={waits}
        onGoToTab={pickTab}
        activeKey={activeKey}
        auditButtonRef={auditButtonRef}
        onOpenAudit={onOpenAudit}
      />

      <ResizablePanelGroup
        id="strate-columns"
        orientation="horizontal"
        defaultLayout={panels.columns}
        onLayoutChanged={onLayout}
        className="min-h-0 flex-1"
      >
        <ResizablePanel id="canvas" minSize={`${MIN_SIZE.canvas}%`} className="relative">
          <main
            ref={canvasRef}
            tabIndex={-1}
            className={`relative h-full overflow-hidden bg-background outline-none ${COVERED_RING}`}
          >
            <Canvas
              error={error}
              status={storeStatus}
              listing={listed}
              active={active}
              graph={graph}
              selected={agentId}
              onSelect={selectAgent}
              resizing={resizing}
            />
          </main>
        </ResizablePanel>
        <ResizableHandle elementRef={handleRef} />
        <ResizablePanel
          id="console"
          panelRef={panels.refs.console}
          collapsible
          minSize={`${MIN_SIZE.console}%`}
          className="relative"
        >
          {panels.prefs.console.open && (
            <aside
              ref={consoleRef}
              aria-label="Console"
              className="flex h-full flex-col bg-surface"
            >
              <div className="flex h-10 flex-none items-center gap-2 border-b border-border px-3">
                <div className="flex min-w-0 flex-1 flex-col">
                  <h2
                    ref={headingRef}
                    id={HEADING_ID}
                    tabIndex={-1}
                    className="-mx-1 truncate rounded px-1 text-sm font-semibold outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-ring"
                  >
                    {heading}
                  </h2>
                  {/* Visible, so a sighted keyboard user reads what the node's chip only speaks. */}
                  {subline && (
                    <p
                      title={subline}
                      className="truncate font-mono text-[11px] text-muted-foreground"
                    >
                      {subline}
                    </p>
                  )}
                </div>
                {history && <Badge variant="secondary">History</Badge>}
                {viewed !== null && links.length > 1 && (
                  <ChainLinks
                    links={links}
                    viewed={viewed}
                    onPick={(link) =>
                      history ? setHistory({ ...history, viewed: link }) : pickLink(link)
                    }
                  />
                )}
                <IconButton
                  label="Close console"
                  icon={X}
                  onClick={() => closeConsole(true)}
                  className="size-7"
                />
              </div>
              {viewed === null ? (
                <IconEmptyState
                  icon={MousePointerClick}
                  message="Select an agent to see its transcript."
                />
              ) : selectedAgent?.cloud ? (
                <CloudConsole
                  key={viewed}
                  agent={selectedAgent}
                  cloud={selectedAgent.cloud}
                  roster={graph?.roster ?? null}
                  labelledBy={HEADING_ID}
                />
              ) : viewed < 0 ? (
                // A cloud id names no agent row: there is no transcript to read. It left the
                // roster, or its launch (#113) left the canvas.
                <IconEmptyState
                  icon={CloudOff}
                  message="This cloud session is no longer shown here."
                />
              ) : (
                // Its own instance per agent, so each starts at its own newest entry; and gone
                // while the console is closed, so a reopen reads afresh.
                // A finished agent is on no graph, so it reads as not working.
                <AgentTranscript
                  key={viewed}
                  agent={viewed}
                  working={working}
                  version={version}
                  labelledBy={HEADING_ID}
                />
              )}
            </aside>
          )}
        </ResizablePanel>
      </ResizablePanelGroup>
    </Tabs>
  )
}
