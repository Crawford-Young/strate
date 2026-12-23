// The canvas node card, "C: chips": the library's AgentNodeCard contents plus one chips row (path
// chip beside branch chip) between the lane/charge row and the context gauge. Composed here from
// the library's StatusDot, AgentNodeCharge and ContextGauge because the library card has no slot
// for the chips; its markup and classes are reproduced. A cloud session (#178) runs nowhere local:
// its chips row holds its model instead, and its state reads as the roster's status.
import { AgentNodeCharge, ContextGauge, StatusDot } from '@crawfordyoung/ui'
import { Cpu, Folder, GitBranch } from 'lucide-react'
import type { ButtonHTMLAttributes } from 'react'
import type { AgentState, GraphAgent } from './api'
import { STATE_LABEL, cloudStatusLabel, laneLabel, money, nodeState } from './format'

export const agentName = (a: Pick<GraphAgent, 'name' | 'agentType' | 'kind'>) =>
  a.name ?? a.agentType ?? a.kind

/** A path cut at its last separator (`/` or `\`, a trailing one ignored): the head keeps its separator. */
export function splitPath(path: string): { head: string; leaf: string } {
  const trimmed = path.length > 1 ? path.replace(/[\\/]$/, '') : path
  const cut = Math.max(trimmed.lastIndexOf('/'), trimmed.lastIndexOf('\\')) + 1
  // A root-only path ("/") has nothing to split off.
  return cut >= trimmed.length
    ? { head: '', leaf: trimmed }
    : { head: trimmed.slice(0, cut), leaf: trimmed.slice(cut) }
}

const STATE_TEXT: Record<AgentState, string> = {
  working: 'text-success-text',
  needs_you: 'text-warning-text',
  idle: 'text-muted-foreground',
  done: 'text-muted-foreground',
}

const CHIP =
  'inline-flex min-w-0 items-center gap-1 rounded-full border border-border px-2 font-mono text-[11px] font-medium leading-5 text-muted-foreground'
const ABSENT = 'border-dashed font-normal italic opacity-70'

function PathChip({ path }: { path: string | null }) {
  if (path === null) {
    return (
      <span data-slot="path-chip" className={`${CHIP} ${ABSENT} flex-1 basis-0`}>
        <Folder aria-hidden="true" className="size-3 shrink-0" />
        no path
      </span>
    )
  }
  const { head, leaf } = splitPath(path)
  return (
    <span data-slot="path-chip" title={path} className={`${CHIP} flex-1 basis-0`}>
      <Folder aria-hidden="true" className="size-3 shrink-0" />
      <span className="flex min-w-0 flex-1">
        <span data-slot="path-head" className="min-w-0 shrink-[100] truncate">
          {head}
        </span>
        <span data-slot="path-leaf" className="min-w-[3ch] shrink truncate text-foreground">
          {leaf}
        </span>
      </span>
    </span>
  )
}

function BranchChip({ branch }: { branch: string | null }) {
  return (
    <span
      data-slot="branch-chip"
      title={branch ?? undefined}
      className={`${CHIP} max-w-[55%] shrink ${branch === null ? ABSENT : ''}`}
    >
      <GitBranch aria-hidden="true" className="size-3 shrink-0" />
      <span className="truncate">{branch ?? 'none'}</span>
    </span>
  )
}

/** `absent` is what it says with no model: none, or not known. */
function ModelChip({ model, absent }: { model: string | null; absent: string }) {
  return (
    <span
      data-slot="model-chip"
      title={model ?? undefined}
      className={`${CHIP} min-w-0 shrink ${model === null ? ABSENT : ''}`}
    >
      <Cpu aria-hidden="true" className="size-3 shrink-0" />
      <span className="truncate">{model ?? absent}</span>
    </span>
  )
}

interface AgentCardProps extends Omit<
  ButtonHTMLAttributes<HTMLButtonElement>,
  'type' | 'children'
> {
  agent: GraphAgent
  selected: boolean
}

/** The node card: a button (the tab stop); its click and focus go to the caller. */
export function AgentCard({ agent: a, selected, className, ...props }: AgentCardProps) {
  const state = nodeState(a.state)
  const cls = [
    'flex w-[232px] flex-col gap-1 rounded-lg border border-border bg-surface px-2.5 py-2 text-left transition-colors hover:bg-item-hover focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring',
    selected ? 'ring-2 ring-accent' : '',
    a.state === 'needs_you' ? 'agent-card-glow' : '',
    className ?? '',
  ]
    .filter(Boolean)
    .join(' ')
  return (
    <button
      type="button"
      data-agent={a.id}
      title={a.description ?? undefined}
      aria-pressed={selected}
      className={cls}
      {...props}
    >
      <span className="flex items-center gap-1.5">
        <StatusDot
          data-slot="dot"
          state={state}
          className={a.state === 'working' ? 'agent-dot-breathe' : undefined}
        />
        <span className="min-w-0 truncate text-xs font-medium text-foreground">
          {a.role ?? agentName(a)}
        </span>
        <span className={`ml-auto shrink-0 text-[10.5px] font-medium ${STATE_TEXT[a.state]}`}>
          <span data-slot="cost" className="mr-1 font-normal tabular-nums text-muted-foreground">
            {money(a.costUsd)}
          </span>{' '}
          {a.cloud ? cloudStatusLabel(a.cloud.status) : STATE_LABEL[a.state]}
        </span>
      </span>
      <span
        data-slot="meta"
        className="flex min-w-0 items-center gap-1.5 text-[11px] text-muted-foreground"
      >
        <span className="shrink-0">{laneLabel(a.lane)}</span>
        <AgentNodeCharge chargeKey={a.chargeKey} source={a.chargeSource} />
      </span>
      <span data-slot="chips" className="flex min-w-0 gap-1">
        {a.cloud ? (
          <ModelChip
            model={a.model}
            absent={a.cloud.status === null ? 'model unknown' : 'no model'}
          />
        ) : (
          <>
            <PathChip path={a.cwd} />
            <BranchChip branch={a.gitBranch} />
          </>
        )}
      </span>
      {a.contextPct !== null && (
        <ContextGauge value={a.contextPct} label={`${Math.round(a.contextPct)}%`} />
      )}
    </button>
  )
}
