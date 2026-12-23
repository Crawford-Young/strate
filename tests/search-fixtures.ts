import type { SearchResult } from '../src/api'

/** A finished subagent's search result: synthetic, `over` it. */
export function searchResult(over: Partial<SearchResult> & Pick<SearchResult, 'id'>): SearchResult {
  return {
    kind: 'subagent',
    name: `lorem-${over.id}`,
    agentType: null,
    description: 'Lorem ipsum dolor',
    cwd: '/work/lorem',
    sessionId: 's-1',
    agentId: `a-${over.id}`,
    firstMs: new Date(2026, 9, 12, 9).getTime(),
    lastMs: new Date(2026, 9, 12, 10).getTime(),
    links: [],
    ...over,
  }
}
