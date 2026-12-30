// Typed wrappers over the Tauri commands in src-tauri/src/commands.rs.
// Shapes mirror strate_core::store::views (serialized camelCase). The UI
// refetches on `store-changed` instead of polling.
import { invoke } from '@tauri-apps/api/core'
import { listen, type UnlistenFn } from '@tauri-apps/api/event'
import { openUrl } from '@tauri-apps/plugin-opener'

export const STORE_CHANGED = 'store-changed'

/**
 * `indexing` until the initial scan is stored and what it, an upgrade or an earlier run left
 * owed (a re-read, the agent model, rollups) is done or has failed, then `live`. What failed is
 * a notice.
 */
export type Status = 'indexing' | 'live'

/**
 * Whether the live sessions are what `claude agents` lists: not `waiting` for its first answer,
 * nor `failing`, when no tab doesn't mean no live session.
 */
export type Listing = 'waiting' | 'read' | 'failing'

export type AgentState = 'working' | 'needs_you' | 'idle' | 'done'

export type AgentKind = 'orchestrator' | 'subagent' | 'teammate'

/** One tab: a `/clear` chain. */
export interface Tab {
  id: number
  name: string
  /**
   * Its orchestrator has no charge (Unlinked), so the name is not a charge key: it is the session's
   * title or registry name, which you may have set, else its cwd and branch, else its session id.
   */
  fallback: boolean
  /** Sum of priced requests; null with none. */
  costUsd: number | null
  unpriced: number
  state: AgentState
  needsYou: number
  /** The session liveGraph draws. */
  sessionId: string | null
  live: boolean
  /** The start of the chain's latest link (ISO). */
  startedAt: string | null
  /** The live tab this one nests under; null for a top-level tab. */
  director: number | null
  /** The drawn session's registry process id; null with no row or a background session. */
  pid: number | null
  /** That registry row's process start (ms since the epoch); null with no row. */
  startedAtMs: number | null
  /** That row's kind as the CLI spells it (`interactive`, `background`, ...); null with no row. */
  kind: string | null
  /** That row's background short id, what `claude attach` takes; null with no row or none given. */
  bgId: string | null
  /**
   * A cloud tab (#178): a root of the company's roster tree. Its id is negative (a cloud id never
   * names an agent row), and `startedAt` is its root's roster `updatedAt`.
   */
  cloud: boolean
}

export interface TabCost {
  tab: number
  costUsd: number | null
  unpriced: number
}

export interface NeedsYou {
  /** `cloud`: a blocked cloud session, on its root's cloud tab, `waitingFor` its title. */
  source: 'registry' | 'hook' | 'cloud'
  sessionId: string | null
  agentId: string | null
  waitingFor: string | null
  sinceMs: number | null
  tab: number | null
  /** A parked background job's id in `claude agents --json`, for `claude attach <id>`; else null. */
  bgId: string | null
}

/** Something wrong with strate itself, until its cause ends; `id` names the cause. */
export interface Notice {
  id: string
  title: string
  /** Where to look, a path in a few words. */
  place: string | null
  /** As long as it has to be: a failed migration carries its SQL. */
  detail: string
}

/** How an agent runs, kebab-case. Lanes added later arrive as their own string. */
export type Lane = 'subagent' | 'background-session' | 'interactive' | 'cloud' | (string & {})

/** A cloud session's status as claude.ai buckets it; `blocked` waits on you. */
export type CloudStatus = 'working' | 'blocked' | 'review_ready' | 'completed' | 'failed'

/**
 * What is known of a cloud session beyond the graph's fields: its roster entry (#178), or only its
 * link when the roster doesn't list a session a local agent launched (#113).
 */
export interface CloudAgent {
  /** Null (unknown) for a launched session the roster doesn't list. */
  status: CloudStatus | null
  /** Its claude.ai/code page; null when neither the roster nor its launch gives one. */
  url: string | null
  tags: string[]
  /** When the roster last saw it change (RFC 3339, as written); null as `status` is. */
  updatedAt: string | null
}

/** How fresh the cloud roster is, and whether its last read failed. */
export interface CloudRoster {
  /** The issue it is read from, `owner/repo#N`. */
  source: string
  /** The last good roster's `written_at`, as written; null before one. */
  writtenAt: string | null
  writtenAtMs: number | null
  /** When it goes stale (`writtenAtMs` plus 30 minutes); null before a good read. */
  staleAtMs: number | null
  /** The last read, good or failed (ms since the epoch). */
  checkedAtMs: number | null
  /** Why the last read failed; null after a good one. */
  error: string | null
}

export type ChargeKind = 'repo' | 'epic' | 'issue' | 'pr' | 'topic'

/** Where an agent's charge came from; `unlinked` with no charge. */
export type ChargeSource = 'branch' | 'name' | 'parent' | 'unlinked'

/** What an agent works on: `repo` and `number` as the kind needs, `topic` only for a topic. */
export interface Charge {
  kind: ChargeKind
  repo: string | null
  number: number | null
  topic: string | null
}

export interface GraphAgent {
  /** Row id; edges and `parent` refer to it. */
  id: number
  /** Null on the orchestrator. */
  agentId: string | null
  kind: AgentKind
  name: string | null
  agentType: string | null
  description: string | null
  model: string | null
  state: AgentState
  costUsd: number | null
  contextTokens: number | null
  /** Latest request depth over the model's window; null for an unknown window. */
  contextPct: number | null
  parent: number | null
  /** The agent row's session. */
  sessionId: string
  /** Its role, null when unknown; not to be read from `name`, which can be an earlier link's title. */
  role: string | null
  lane: Lane
  /** Its effective charge; null when Unlinked. */
  charge: Charge | null
  /** The charge's join key, e.g. `issue_strate-109`; null when Unlinked. */
  chargeKey: string | null
  chargeSource: ChargeSource
  /**
   * On a drawn chain's orchestrator, every link's orchestrator of its `/clear` chain, itself
   * included, in start order: an earlier link's id names this node. Empty on a worker.
   */
  links: number[]
  /** The working path it runs in; null when unrecorded. */
  cwd: string | null
  /** The git branch it works on; null when unrecorded. */
  gitBranch: string | null
  /**
   * A cloud session's roster entry, or what its launch says of it (#113); null on a local agent.
   * A cloud agent's cost, context and transcript are unknown (null, never 0): they stay on the
   * server. So does the state of one with a null `status`: its `state` is only a neutral dot.
   */
  cloud: CloudAgent | null
}

/**
 * `directs` is a spawned session's orchestrator under its spawner, across sessions. Kinds added
 * later arrive as their own string.
 */
export interface GraphEdge {
  kind: 'dispatch' | 'teammate' | 'directs' | (string & {})
  parent: number
  child: number
}

/** The live session of a tab, or its latest one, and its directed units, with their running workers. */
export interface LiveGraph {
  sessionId: string
  live: boolean
  /** The priced requests of the drawn link and the chain's links before it; null with none. */
  sessionCostUsd: number | null
  /** Those links' wall times summed, each first record to last, as of this read. */
  runMs: number | null
  agents: GraphAgent[]
  edges: GraphEdge[]
  /** The drawn session's registry process id; null with no row or a background session. */
  pid: number | null
  /** That registry row's process start (ms since the epoch); null with no row. */
  startedAtMs: number | null
  /**
   * The roster's freshness, on a cloud tab's graph and on a local one that draws a launched session
   * the roster lists (#113); else null.
   */
  roster: CloudRoster | null
}

export type TranscriptToolStatus = 'pending' | 'success' | 'error'

export type TranscriptTodoStatus = 'pending' | 'in_progress' | 'completed'

export interface TranscriptTodo {
  content: string
  status: TranscriptTodoStatus
}

/**
 * One record of an agent's transcript, at its record's time (ISO; null when it has none). `key`
 * names it for good: its event id and its place among that record's entries.
 */
export type TranscriptEntry = { key: string; timestamp: string | null } & (
  | /** A human prompt; `sender` names who sent a teammate or cross-session one. */ {
      kind: 'user'
      text: string
      sender: string | null
    }
  | /** An assistant text block. */ { kind: 'text'; text: string }
  | /** Non-empty thinking; redacted thinking is skipped. */ { kind: 'thinking'; text: string }
  | {
      kind: 'tool_call'
      id: string
      name: string
      /** The one-line `Tool(args)` summary. */
      args: string
      /** `pending` until its result arrives. */
      status: TranscriptToolStatus
      /** The result text, capped at 4000 characters. */
      result: string | null
      resultTruncated: boolean
      /** When the result arrived (ISO). */
      resultAt: string | null
      /** TodoWrite's todos; null for every other tool. */
      todos: TranscriptTodo[] | null
    }
)

/** A tool result whose call is not in its page: an earlier page's call, or none (an orphan). */
export interface TranscriptResult {
  /** The tool_use id it answers. */
  id: string
  status: Exclude<TranscriptToolStatus, 'pending'>
  /** Capped at 4000 characters. */
  result: string
  resultTruncated: boolean
  /** When the result arrived (ISO). */
  resultAt: string | null
}

/** What an agent's transcript gained after a cursor. */
export interface TranscriptPage {
  /** The new records' entries, their calls completed by the new results. */
  entries: TranscriptEntry[]
  /** The new results for calls not in `entries`; each completes the last call with its id. */
  updates: TranscriptResult[]
  /** The last event id read: the next read's cursor. The given one when nothing was read. */
  cursor: number | null
}

/** What auditRollup sums: the cells on local days `from..=to`. */
export interface AuditFilter {
  /** Local day, `YYYY-MM-DD`. */
  from: string
  /** Local day, `YYYY-MM-DD`, inclusive. */
  to: string
  /** Repo slugs, `''` for Unlinked windows; empty means every window. */
  repos: string[]
}

export type NodeKind = 'root' | 'repo' | 'topic' | 'unlinked' | 'epic' | 'issue' | 'pr' | 'agent'

export interface Tokens {
  input: number
  output: number
  cacheRead: number
  cacheWrite: number
}

/** An epic's closed and total sub-issues, from GitHub. */
export interface Progress {
  completed: number
  total: number
}

export interface Metrics {
  /** Priced requests only; `unpriced` counts the rest. */
  costUsd: number
  unpriced: number
  tokens: Tokens
  /** Agent-hours: subagent wall time. */
  agentMs: number
  activeMs: number
  /** Waiting on you. */
  waitMs: number
  /** Sessions, once per charge. */
  sessions: number
  /** Subagents. */
  agents: number
  /** Cross-session and teammate messages received, as the console shows them (#179). */
  peerMessages: number
  /** Null when the node has no start. */
  elapsedMs: number | null
  /** Elapsed runs to the last activity: the issue, epic or PR is open. */
  open: boolean
  /** On an epic, or an issue with sub-issues. */
  progress: Progress | null
  /** By local day. */
  byDay: Slice[]
  /**
   * By role: the agent's parsed role if set; else a subagent's or teammate's type (`teammate`
   * when none is recorded); else `main` for a main agent; else `''` (unknown).
   */
  byRole: Slice[]
  /** By model (`''`: a cell with no requests). */
  byModel: Slice[]
}

/** A node's $ and agent-hours under one key of a split; a split's slices are in key order. */
export interface Slice {
  key: string
  costUsd: number
  agentMs: number
}

export interface AuditNode {
  /**
   * `topic` is a top-level node per topic charge. `agent` is a main agent (the main agent of one
   * `/clear` chain's sessions within one charge, keyed `<process root>/<charge key>`) or a
   * subagent (keyed `<session id>/<agent id>`), each main agent followed by its chain's subagents.
   */
  kind: NodeKind
  /** Unique among its siblings. */
  key: string
  label: string
  /** An epic, issue or PR read from the GitHub cache; false for an issue known only from a window name. */
  github: boolean
  metrics: Metrics
  children: AuditNode[]
}

/** The issues closed as completed and the merged PRs with work in the filter. */
export interface Headline {
  issuesClosed: number
  /** Over each issue's whole life, first window ever to close. */
  medianElapsedMs: number | null
  /** Their $ in the filter over their count. */
  usdPerClosedIssue: number | null
  /** Their $ in the filter over their count; a PR closing several issues counts once. */
  usdPerMergedPr: number | null
  /** Cloud sessions are not in the store (#29), so their spend is missing. */
  cloudUncounted: boolean
}

/** A repo (slug) whose latest GitHub refresh failed, and why. */
export interface GithubError {
  repo: string
  error: string
}

export interface Audit {
  root: AuditNode
  headline: Headline
  /** The repos whose GitHub data is missing or stale. */
  githubErrors: GithubError[]
  /** The repos the range's windows are in, sorted, whatever the repo filter. */
  repos: string[]
  /** Some window in the range is in no repo. */
  unlinked: boolean
  /** The requests of the filter's repos with no usable time, so in no range's figures. */
  undated: number
}

/** An Audit node's `[kind, key]` steps from the root (the root's own may lead). */
export type AuditPath = [NodeKind, string][]

/**
 * `active`: the main agent at work. `wait`: it waits on you. `agent`: a
 * subagent at work; parallel ones overlap.
 */
export type SpanKind = 'active' | 'wait' | 'agent'

/** `[startMs, endMs)` on the day's wall clock (ms from 00:00 to the clock time), even on a DST day. */
export interface TimelineSpan {
  startMs: number
  endMs: number
  kind: SpanKind
}

/** `#N closed` or `PR #N merged`, on the day's wall clock. */
export interface TimelineMark {
  atMs: number
  label: string
}

/** One local day of a node's timeline: spans by start, marks by time. */
export interface TimelineDay {
  /** Local day, `YYYY-MM-DD`. */
  day: string
  spans: TimelineSpan[]
  marks: TimelineMark[]
}

/**
 * One local day of the range: the issues closed as completed and the PRs merged on it,
 * each at its whole-life cost (all its `<repo>-<issue>` work, in the range or not).
 */
export interface OutcomeDay {
  /** `YYYY-MM-DD`. */
  day: string
  issuesClosed: number
  usdPerClosedIssue: number | null
  /** Main-agent active time, not subagent time. */
  activeMsPerClosedIssue: number | null
  /** With linked work; a PR closing several issues counts once. */
  prsMerged: number
  usdPerMergedPr: number | null
  /** Everything spent on it. */
  spendUsd: number
}

export interface Outcome {
  /** Every local day of the range, in order, the quiet ones too. */
  days: OutcomeDay[]
  /** The range's $ on no known issue or epic: a PR the GitHub cache links to no issue is here. */
  unlinkedUsd: number
  /** Charges with work in the range, $ or not, on no known issue or epic (Unlinked counts as one). */
  unlinkedCharges: number
  /** The range's $ on issues not closed (or not in the GitHub cache). */
  openUsd: number
  openIssues: number
}

/** One role on one model, main agents apart. */
export interface AgentRow {
  /** As `Metrics.byRole`: `main` on a main agent with no parsed role; `''` when unknown. */
  role: string
  /** `''` when unknown. */
  model: string
  /** A main-agent row (a session's main agent): no dispatches, so every count is 0. */
  main: boolean
  /** Each dispatch with a cell in the range, once. */
  dispatches: number
  /** Completed with no `NEEDS_CONTEXT:` line in the final report. */
  completed: number
  blocked: number
  /** Failed or killed. */
  failed: number
  /** Never notified, and quiet for over 30 minutes before the store's newest record. */
  noReport: number
  /** Never notified, last heard within those 30 minutes: no outcome yet. */
  running: number
  /** SendMessage calls to these dispatches. */
  followups: number
  costUsd: number
  usdPerDispatch: number | null
  tokens: Tokens
  /** Cache reads over all input: fresh, read and written. */
  cacheHitPct: number | null
}

/** Your time on one local day in one repo's windows (`null`: Unlinked). */
export interface BottleneckDay {
  day: string
  repo: string | null
  /** Answering questions and plan approvals. */
  askMs: number
  /** From the last reply to your next prompt. */
  promptWaitMs: number
  /** Proxy: a blocked dispatch's last record to its parent's next prompt or dispatch, less its session's other waits. */
  blockedMs: number
  /** The main agent's active time. */
  activeMs: number
  blockedReports: number
  /** Permission prompts that started this day: the answered ones' waits, less the time their session waited for you anyway. */
  permissionMs: number
  /** Those prompts, open ones included. */
  permissionPrompts: number
}

/** What the PermissionRequest hook has recorded (#52). */
export interface PermissionWaits {
  /** The local day of the store's first recorded prompt, whatever the filter; null: none ever. */
  recordedSince: string | null
  /** Prompts in the range still unanswered: counted in `permissionPrompts`, not `permissionMs`. */
  open: number
}

export interface Bottleneck {
  /** By day, then repo; Unlinked last. */
  days: BottleneckDay[]
  permissionWaits: PermissionWaits
}

export interface LaneCount {
  /** As `AgentRow.role`. */
  role: string
  model: string
  count: number
}

export interface Peak {
  pct: number
  model: string
}

export interface Waste {
  /** SendMessage calls to a dispatch, of `sendMessages` in all. */
  followups: number
  sendMessages: number
  /** Of `dispatches`. */
  blocked: number
  dispatches: number
  noReport: number
  /** The role and model with the most no-report dispatches. */
  noReportTop: LaneCount | null
  compactions: number
  /** `/clear` successors started in the range. */
  clears: number
  /** Agents, main agents too, whose deepest request reached 80% of the window. */
  contextPeaksOver80: number
  deepestPeak: Peak | null
  /** Requests retried after an API error. */
  apiRetries: number
  /** API error messages, prompt-too-long ones included. */
  apiErrors: number
  promptTooLong: number
  /** Issues with work in the range that GitHub saw reopened. */
  reopenedIssues: number
  /** Merged revert PRs, merged in the range. */
  revertedPrs: number
  /** The repos with GitHub data the two counts above cover. */
  repos: number
}

/** The Audit performance read: every section under the same filter (days, repos). */
export interface Performance {
  outcome: Outcome
  /** Main-agent rows first, then by $ (most first). */
  agents: AgentRow[]
  bottleneck: Bottleneck
  waste: Waste
}

/** An agent the search found: a subagent, or an orchestrator's whole `/clear` chain. */
export interface SearchResult {
  /** The agent row to open; for a chain, its live link or else its latest. */
  id: number
  kind: AgentKind
  name: string | null
  agentType: string | null
  description: string | null
  cwd: string | null
  sessionId: string
  agentId: string | null
  /** When its first and last records were written; both null when none carries a time. */
  firstMs: number | null
  lastMs: number | null
  /** The chain's agent rows in start order; empty for a subagent. */
  links: number[]
}

export const status = () => invoke<Status>('status')

export const listing = () => invoke<Listing>('listing')

export const tabs = () => invoke<Tab[]>('tabs')

export const tabCosts = () => invoke<TabCost[]>('tab_costs')

export const needsYou = () => invoke<NeedsYou[]>('needs_you')

export const notices = () => invoke<Notice[]>('notices')

/** The newest `limit` agents matching every word of `query`, live or past; none for a blank one. */
export const search = (query: string, limit: number) =>
  invoke<SearchResult[]>('search', { query, limit })

/** Null when `tab` is no tab's id. */
export const liveGraph = (tab: number) => invoke<LiveGraph | null>('live_graph', { tab })

/**
 * What the agent row's own transcript records gained after event `cursor` (null: from the start),
 * every tool call included; empty when unknown.
 */
export const agentTranscript = (agent: number, cursor: number | null) =>
  invoke<TranscriptPage>('agent_transcript', { agent, cursor })

/** Rejects with the message on a bad day in the filter. */
export const auditRollup = (filter: AuditFilter) => invoke<Audit>('audit_rollup', { filter })

/** The node's days in the filter; empty for an unknown path, rejects on a bad day. */
export const auditTimeline = (filter: AuditFilter, path: AuditPath) =>
  invoke<TimelineDay[]>('audit_timeline', { filter, path })

/** The performance read under `filter`; rejects on a bad day. */
export const auditPerformance = (filter: AuditFilter) =>
  invoke<Performance>('audit_performance', { filter })

/**
 * The Audit CSV export: the app asks where to save it in a native dialog, offering
 * `suggestedName`, and writes `text` there. The webview never names a path. False when the
 * user cancels; rejects with the I/O message.
 */
export const writeExport = (text: string, suggestedName: string) =>
  invoke<boolean>('write_export', { text, suggestedName })

/**
 * Asks the engine to refresh the GitHub cache and resolves once the fetch is
 * stored, so a read after it sees the new rows. A missing or failing `gh` is not an
 * error: its repos show in `Audit.githubErrors`, their issues with no GitHub data.
 */
export const auditRefresh = (): Promise<void> => invoke('audit_refresh')

/**
 * Opens a cloud session's page in the default browser. The capability lets the opener open only
 * `https://claude.ai/code/*`, the only links strate keeps from the roster or a launch's output.
 */
export const openCloudSession = (url: string): Promise<void> => openUrl(url)

/** Calls `callback` after each (debounced) store change; resolves to the unlisten. */
export function onStoreChanged(callback: () => void): Promise<UnlistenFn> {
  return listen(STORE_CHANGED, () => callback())
}
