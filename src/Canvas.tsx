// The canvas centre: the selected tab's company as a tiered graph, its root orchestrator on top and
// every running agent beneath it, across lanes and at any depth, laid out by ELK and drawn by
// React Flow. Selecting a node opens its transcript in the console.
import {
  Alert,
  AlertDescription,
  MOTION,
  TabsContent,
  useReducedMotionSafe,
} from '@crawfordyoung/ui'
import {
  Background,
  BackgroundVariant,
  Handle,
  Position,
  ReactFlow,
  ReactFlowProvider,
  useReactFlow,
  type Dimensions,
  type Edge,
  type Node,
  type NodeChange,
  type NodeProps,
} from '@xyflow/react'
import '@xyflow/react/dist/base.css'
import { CircleHelp, Inbox, Minus, Plus, Workflow } from 'lucide-react'
import {
  useCallback,
  useEffect,
  useLayoutEffect,
  useRef,
  useState,
  type CSSProperties,
} from 'react'
import type { GraphAgent, GraphEdge, Listing, LiveGraph, Status, Tab } from './api'
import { AgentCard } from './AgentCard'
import { cloudLine, sessionLine } from './format'
import {
  EASE_OUT,
  MAX_ZOOM,
  MIN_ZOOM,
  REFIT_DURATION_MS,
  frameC,
  type Bounds,
  type Viewport,
} from './framing'
import { NODE_HEIGHT, NODE_WIDTH, drawnEdges, type Point, type Positions } from './graphLayout'
import { COVERED_RING } from './focus'
import { useClock } from './hooks'
import { IconButton } from './IconButton'
import { IconEmptyState, LoadingState } from './States'
import { useGraphLayout } from './useGraphLayout'

export { agentName } from './AgentCard'

interface CanvasProps {
  error: string | null
  status: Status | null
  listing: Listing
  active: Tab | null
  /** Undefined while the active tab's graph loads; null when it has no session. */
  graph: LiveGraph | null | undefined
  selected: number | null
  onSelect: (agent: number) => void
  /** A panel handle is being dragged: the graph holds still until the drag ends. */
  resizing?: boolean
}

export function Canvas({
  error,
  status,
  listing,
  active,
  graph,
  selected,
  onSelect,
  resizing = false,
}: CanvasProps) {
  // Outlives tab switches, so a session's count goes on while another tab shows.
  const [firstSeen] = useState(() => new Map<string, FirstSeen>())
  if (error !== null) {
    return (
      <div className="p-4">
        <Alert variant="destructive">
          <AlertDescription>Couldn&apos;t read the store: {error}</AlertDescription>
        </Alert>
      </div>
    )
  }
  if (status !== 'live') return <LoadingState message="Indexing…" />
  if (active === null) {
    if (listing === 'waiting') {
      return <LoadingState message="Waiting for the list of running sessions…" />
    }
    if (listing === 'failing') {
      return <IconEmptyState icon={CircleHelp} message="Can't tell which sessions are live." />
    }
    return <IconEmptyState icon={Inbox} message="No live sessions." />
  }
  return (
    <TabsContent
      value={String(active.id)}
      // The library's own ring is outside the panel, where the canvas clips it.
      className={`mt-0 h-full focus-visible:ring-0 focus-visible:ring-offset-0 ${COVERED_RING}`}
    >
      <SessionHeader tab={active} graph={graph ?? null} firstSeen={firstSeen} />
      {graph === null && (
        <div className="p-4 pt-16">
          <IconEmptyState icon={Workflow} message="No session to draw yet." />
        </div>
      )}
      {graph && (
        // One flow per tab and session: another one lays out and fits fresh.
        <ReactFlowProvider key={`${active.id}:${graph.sessionId}`}>
          <GraphView graph={graph} selected={selected} onSelect={onSelect} resizing={resizing} />
        </ReactFlowProvider>
      )}
    </TabsContent>
  )
}

type AgentNodeData = {
  agent: GraphAgent
  selected: boolean
  /** Set on a node whose agent left: called with its id once its fade-out ends. */
  onGone?: (id: string) => void
}

type AgentFlowNode = Node<AgentNodeData, 'agent'>

/** How long a node takes to fade in on joining, or out on leaving (`.agent-node-*` in index.css). */
const TWEEN_MS = MOTION.hero

/**
 * The node card, with hidden handles for the edges to meet it. The card
 * is the tab stop; a card that takes focus off-screen is centred, since the
 * flow resets any scroll the browser does to reveal it.
 */
function AgentNode({
  id,
  data: { agent: a, selected, onGone },
  positionAbsoluteX,
  positionAbsoluteY,
}: NodeProps<AgentFlowNode>) {
  const { setCenter, getZoom, flowToScreenPosition } = useReactFlow()
  const reduced = useReducedMotionSafe()
  // A departed node stays drawn through its fade, then goes.
  useEffect(() => {
    if (!onGone) return
    const timer = setTimeout(() => onGone(id), TWEEN_MS)
    return () => clearTimeout(timer)
  }, [id, onGone])
  const reveal = (card: HTMLElement) => {
    // From the flow's own transform: mid-focus, the card's DOM box reflects the
    // browser's reveal scroll, which the flow is about to undo.
    const view = (card.closest('.react-flow') as HTMLElement).getBoundingClientRect()
    const { x: left, y: top } = flowToScreenPosition({ x: positionAbsoluteX, y: positionAbsoluteY })
    const end = flowToScreenPosition({
      x: positionAbsoluteX + NODE_WIDTH,
      y: positionAbsoluteY + NODE_HEIGHT,
    })
    const box = { left, top, right: end.x, bottom: end.y }
    const inView =
      box.left >= view.left &&
      box.right <= view.right &&
      box.top >= view.top &&
      box.bottom <= view.bottom
    if (inView) return
    void setCenter(positionAbsoluteX + NODE_WIDTH / 2, positionAbsoluteY + NODE_HEIGHT / 2, {
      zoom: getZoom(),
      duration: reduced ? 0 : 200,
    })
  }
  return (
    <>
      <Handle type="target" position={Position.Top} isConnectable={false} className="opacity-0" />
      <AgentCard agent={a} selected={selected} onFocus={(e) => reveal(e.currentTarget)} />
      <Handle
        type="source"
        position={Position.Bottom}
        isConnectable={false}
        className="opacity-0"
      />
    </>
  )
}

const nodeTypes = { agent: AgentNode }

const EDGE_STYLE = { stroke: 'rgb(var(--muted-foreground) / 0.5)', strokeWidth: 2 }
/** By edge kind; a kind not listed (one added after this build) is drawn in `EDGE_STYLE`. */
const EDGE_STYLES: ReadonlyMap<string, CSSProperties> = new Map<string, CSSProperties>([
  ['dispatch', EDGE_STYLE],
  ['teammate', { ...EDGE_STYLE, strokeDasharray: '6 4' }],
  // A spawned session under its spawner: solid like dispatch, at the full muted colour so it
  // reads as the stronger link.
  ['directs', { ...EDGE_STYLE, stroke: 'rgb(var(--muted-foreground))' }],
])
/** A drawn edge, parent to child, as the flow's step edge. */
const edgeOf = (e: GraphEdge) => ({
  id: `${e.kind}:${e.parent}>${e.child}`,
  source: String(e.parent),
  target: String(e.child),
  type: 'step',
})

/** An edge into a working agent: dots (zero-length dashes, round caps) that flow down it. */
const FLOW_STYLE: CSSProperties = { strokeDasharray: '0 8', strokeLinecap: 'round' }

/** A departed node, fading: out of the pointer's and the keyboard's reach. */
const LEAVING_STYLE: CSSProperties = { pointerEvents: 'none' }
const LEAVING_ATTRS = { inert: true }

/** The graph's box in flow coordinates: every node's top-left corner plus the node footprint. */
function boundsOf(positions: Positions): Bounds {
  const xs = [...positions.values()].map((p) => p.x)
  const ys = [...positions.values()].map((p) => p.y)
  const x = Math.min(...xs)
  const y = Math.min(...ys)
  return {
    x,
    y,
    width: Math.max(...xs) + NODE_WIDTH - x,
    height: Math.max(...ys) + NODE_HEIGHT - y,
  }
}

/** `boundsOf(positions)` as one comparable value. */
function boundsKey(positions: Positions): string {
  const { x, y, width, height } = boundsOf(positions)
  return `${x},${y},${width},${height}`
}

/**
 * Frames the graph on framing C (src/framing.ts) at every canvas size, through the returned ref
 * on the flow's root. The first size that has room lands at once; every later one (the console
 * opening or closing, a window resize, a return from Audit) eases there, live, and so does a
 * join or a leave that moves the graph's bounds. A hidden canvas reports 0x0 and frames nothing;
 * its next real size eases. While `resizing` (a handle drag) the graph holds still, and the
 * drag's end eases once onto the final size and layout.
 *
 * The flow's pan-zoom can come up after the first size: until then `setViewport` does nothing
 * and answers false, so `onInit` (the viewport is ready) lands the first frame at the latest
 * size instead. `shown` stays false until a first frame has landed, so nothing paints off it.
 */
function useFraming(positions: Positions | null, resizing: boolean) {
  const flow = useReactFlow()
  const reduced = useReducedMotionSafe()
  const now = useRef({ positions, resizing, reduced })
  useLayoutEffect(() => {
    now.current = { positions, resizing, reduced }
  })
  // The size a drag held back, to ease onto when it ends.
  const held = useRef<{ width: number; height: number } | null>(null)
  // The latest size with room, for `onInit` to land the first frame on if it has not landed.
  const latest = useRef<{ width: number; height: number } | null>(null)
  const [shown, setShown] = useState(false)
  const landed = useRef(false)
  const frame = useCallback(
    (size: { width: number; height: number }) =>
      frameC(boundsOf(now.current.positions as Positions), size),
    [],
  )
  /** Sets `viewport` at once, as the first frame; the flow shows once one lands. */
  const land = useCallback(
    (viewport: Viewport) =>
      void flow.setViewport(viewport).then((done) => {
        if (!done) return
        landed.current = true
        setShown(true)
      }),
    [flow],
  )
  const onInit = useCallback(() => {
    if (landed.current || latest.current === null) return
    land(frame(latest.current) as Viewport)
  }, [land, frame])
  const ease = useCallback(
    (viewport: Viewport) =>
      void flow.setViewport(viewport, {
        duration: now.current.reduced ? 0 : REFIT_DURATION_MS,
        ease: EASE_OUT,
      }),
    [flow],
  )
  useLayoutEffect(() => {
    const size = held.current
    if (resizing || size === null) return
    held.current = null
    ease(frame(size) as Viewport)
  })
  // The canvas's size now while it has room; null while it is hidden (0x0) or not yet sized.
  const room = useRef<{ width: number; height: number } | null>(null)
  // A join or a leave moves the graph's bounds once its new layout lands: ease onto them at the
  // current size, or hold for a drag like a size change does. A poll that changes no agent or
  // edge lays nothing out, and a relayout inside the same bounds frames the same: neither moves.
  const bounds = positions && boundsKey(positions)
  const framedOn = useRef(bounds)
  useLayoutEffect(() => {
    if (bounds === framedOn.current) return
    framedOn.current = bounds
    const size = room.current
    if (size === null) return
    if (now.current.resizing) held.current = size
    else ease(frame(size) as Viewport)
  }, [bounds, ease, frame])
  const observe = useCallback(
    (box: HTMLDivElement) => {
      let last: string | null = null
      let framed = false
      const observer = new ResizeObserver(([entry]) => {
        const { width, height } = (entry as ResizeObserverEntry).contentRect
        const viewport = frame({ width, height })
        const size = viewport && `${width}x${height}`
        if (size === last) return
        last = size
        held.current = null
        room.current = viewport && { width, height }
        if (viewport === null) return
        latest.current = { width, height }
        if (!framed) {
          framed = true
          land(viewport)
        } else if (now.current.resizing) held.current = { width, height }
        else ease(viewport)
      })
      observer.observe(box)
      return () => observer.disconnect()
    },
    [land, ease, frame],
  )
  return { observe, onInit, shown }
}

/** What the canvas last drew, kept so a departed agent can fade where it stood. */
interface Drawn {
  graph: LiveGraph
  positions: Positions
  /** The agents of the first draw: they never fade in. */
  first: ReadonlySet<number>
  /** Agents that left, at their last position, while they fade out. */
  gone: ReadonlyMap<number, { agent: GraphAgent; position: Point }>
}

/** `drawn` moved on to `graph` at `positions`: its departed agents fade, unless motion is reduced. */
function advance(
  drawn: Drawn | null,
  graph: LiveGraph,
  positions: Positions,
  reduced: boolean,
): Drawn {
  const ids = new Set(graph.agents.map((a) => a.id))
  const left =
    reduced || drawn === null
      ? []
      : drawn.graph.agents.flatMap((agent) => {
          const position = drawn.positions.get(agent.id)
          return !ids.has(agent.id) && position ? [[agent.id, { agent, position }] as const] : []
        })
  return {
    graph,
    positions,
    first: drawn?.first ?? ids,
    // An agent drawn again is no longer leaving.
    gone: new Map([...(drawn?.gone ?? []), ...left].filter(([id]) => !ids.has(id))),
  }
}

interface GraphViewProps {
  graph: LiveGraph
  selected: number | null
  onSelect: (agent: number) => void
  resizing: boolean
}

/**
 * Nothing until the first layout lands, so no node flashes at the origin.
 * Nodes are controlled, so each one carries the size the flow measured and
 * reported through `onNodesChange`; without it the flow re-hides the node
 * and drops its edges on every render.
 */
function GraphView({ graph, selected, onSelect, resizing }: GraphViewProps) {
  const { positions, error } = useGraphLayout(graph)
  const [measured, setMeasured] = useState<ReadonlyMap<string, Dimensions>>(new Map())
  const [drawn, setDrawn] = useState<Drawn | null>(null)
  const reduced = useReducedMotionSafe()
  const flow = useReactFlow()
  const onNodesChange = useCallback((changes: NodeChange<AgentFlowNode>[]) => {
    const sizes = changes.flatMap((c) =>
      c.type === 'dimensions' && c.dimensions ? [[c.id, c.dimensions] as const] : [],
    )
    if (sizes.length > 0) setMeasured((m) => new Map([...m, ...sizes]))
  }, [])
  const drop = useCallback(
    (id: string) =>
      setDrawn(
        (d) => d && { ...d, gone: new Map([...d.gone].filter(([gone]) => gone !== Number(id))) },
      ),
    [],
  )
  const { observe, onInit, shown } = useFraming(positions, resizing)
  const onNodeClick = useCallback(
    (_: unknown, node: AgentFlowNode) => onSelect(Number(node.id)),
    [onSelect],
  )
  const failure = error === null ? null : `Couldn't lay out the graph: ${error}`
  // A failed first layout has nothing to keep drawing.
  if (positions === null) {
    return (
      failure && (
        <div className="p-4 pt-16">
          <Alert variant="destructive">
            <AlertDescription>{failure}</AlertDescription>
          </Alert>
        </div>
      )
    )
  }
  const current =
    drawn !== null && drawn.graph === graph && drawn.positions === positions
      ? drawn
      : advance(drawn, graph, positions, reduced)
  if (current !== drawn) setDrawn(current)
  // While a relayout runs, nodes that joined wait for their position. A node that joins after
  // the first draw fades in; one that stays glides to a new position (index.css).
  const nodes: AgentFlowNode[] = [
    ...graph.agents.flatMap((agent) => {
      const position = positions.get(agent.id)
      return position
        ? [
            {
              id: String(agent.id),
              type: 'agent' as const,
              position,
              measured: measured.get(String(agent.id)),
              className: current.first.has(agent.id) ? 'agent-node' : 'agent-node agent-node-join',
              data: { agent, selected: agent.id === selected },
            },
          ]
        : []
    }),
    ...[...current.gone.values()].map(({ agent, position }) => ({
      id: String(agent.id),
      type: 'agent' as const,
      position,
      measured: measured.get(String(agent.id)),
      className: 'agent-node agent-node-leave',
      style: LEAVING_STYLE,
      domAttributes: LEAVING_ATTRS,
      data: { agent, selected: agent.id === selected, onGone: drop },
    })),
  ]
  const working = new Set(graph.agents.filter((a) => a.state === 'working').map((a) => a.id))
  const edges: Edge[] = drawnEdges(graph)
    .filter((e) => positions.has(e.parent) && positions.has(e.child))
    .map((e) => {
      const style = EDGE_STYLES.get(e.kind) ?? EDGE_STYLE
      // The edge into a working agent flows, parent to child (index.css); its dots stay under
      // reduced motion, still.
      return working.has(e.child)
        ? { ...edgeOf(e), className: 'agent-edge-flow', style: { ...style, ...FLOW_STYLE } }
        : { ...edgeOf(e), style }
    })
  return (
    <>
      <ReactFlow
        ref={observe}
        onInit={onInit}
        nodes={nodes}
        edges={edges}
        nodeTypes={nodeTypes}
        onNodesChange={onNodesChange}
        // A handler keeps pointer events on the otherwise inert nodes; a
        // card's click (or Enter) bubbles up to it.
        onNodeClick={onNodeClick}
        colorMode="dark"
        // No `fitView`: the framing is ours (useFraming), so the first draw lands on it directly.
        minZoom={MIN_ZOOM}
        maxZoom={MAX_ZOOM}
        nodesDraggable={false}
        nodesConnectable={false}
        nodesFocusable={false}
        edgesFocusable={false}
        elementsSelectable={false}
        deleteKeyCode={null}
        // The default (Space) swallows Space app-wide.
        panActivationKeyCode={null}
        // Hidden (still laid out and measured) until the first frame lands: no paint off framing C.
        className={shown ? 'bg-transparent' : 'bg-transparent invisible'}
      >
        <Background variant={BackgroundVariant.Dots} gap={20} size={1} color="rgb(var(--border))" />
      </ReactFlow>
      {failure && (
        // A failed relayout keeps the last drawn graph up, under this; opaque, as the alert isn't.
        <div className="absolute bottom-3 left-4 z-10 max-w-[calc(100%-2rem)] rounded-r-lg bg-background">
          <Alert variant="destructive">
            <AlertDescription>{failure}</AlertDescription>
          </Alert>
        </div>
      )}
      <div className="absolute right-3 top-3 z-10 flex gap-0.5 rounded-md border border-border bg-surface p-px">
        <IconButton
          label="Zoom out"
          icon={Minus}
          onClick={() => void flow.zoomOut()}
          className="size-7"
        />
        <IconButton
          label="Zoom in"
          icon={Plus}
          onClick={() => void flow.zoomIn()}
          className="size-7"
        />
      </div>
    </>
  )
}

/** A session's latest run time and when this canvas first saw it. */
interface FirstSeen {
  runMs: number | null
  at: number
}

interface SessionHeaderProps {
  tab: Tab
  graph: LiveGraph | null
  /** Per session id; one entry each, replaced when its run time moves. */
  firstSeen: Map<string, FirstSeen>
}

/** When `graph`'s session was first seen at its current run time; now for one not seen yet. */
function seenAt(firstSeen: Map<string, FirstSeen>, graph: LiveGraph | null): number {
  if (graph === null) return Date.now()
  const seen = firstSeen.get(graph.sessionId)
  if (seen?.runMs === graph.runMs) return seen.at
  const at = Date.now()
  firstSeen.set(graph.sessionId, { runMs: graph.runMs, at })
  return at
}

/**
 * The tab's name and the one line over the canvas, on a scrim so nodes panned under it stay out of
 * the text. The outer box ends short of the zoom buttons (`right-24`); the inner one is as wide as
 * its text, up to that, and cuts what doesn't fit, which its titles give on hover.
 */
function SessionHeader({ tab, graph, firstSeen }: SessionHeaderProps) {
  return (
    <div className="pointer-events-none absolute left-2 right-24 top-2.5 z-10 flex">
      <div className="pointer-events-auto flex min-w-0 flex-col gap-0.5 rounded-md bg-background/70 px-2 py-1 backdrop-blur-sm">
        <h2 title={tab.name} className="truncate font-mono text-sm font-semibold">
          {tab.name}
        </h2>
        {tab.cloud ? (
          <CloudText tab={tab} graph={graph} />
        ) : (
          // A reread with no new run time (a store change elsewhere) or a return from another tab
          // keeps the count going; a new run time starts it again.
          <SessionText
            key={`${graph?.sessionId}:${graph?.runMs}`}
            tab={tab}
            graph={graph}
            firstSeen={firstSeen}
          />
        )}
      </div>
    </div>
  )
}

/** A cloud tab's line (#178): its roster's age, ticking on the roster's own minute. */
function CloudText({ tab, graph }: { tab: Tab; graph: LiveGraph | null }) {
  const roster = graph?.roster ?? null
  const now = useClock(roster?.writtenAtMs ?? 0)
  const line = cloudLine(tab, roster, now)
  return (
    <p title={line} className="truncate text-xs tabular-nums text-muted-foreground">
      {line}
    </p>
  )
}

/** The session line, its run time ticking on from when it was first seen, as its minutes change. */
function SessionText({ tab, graph, firstSeen }: SessionHeaderProps) {
  const [readAt] = useState(() => seenAt(firstSeen, graph))
  const now = useClock(readAt - (graph?.runMs ?? 0))
  const line = sessionLine(tab, graph, now - readAt)
  return (
    <p title={line} className="truncate text-xs tabular-nums text-muted-foreground">
      {line}
    </p>
  )
}
