import { fireEvent, render, screen, within } from '@testing-library/react'
import type { ComponentProps } from 'react'
import { describe, expect, it } from 'vitest'
import { node, slice } from '../tests/audit-fixtures'
import type { AuditNode } from './api'
import { shortDay } from './audit'
import { AuditTable } from './AuditTable'

const HOUR = 3_600_000

const web = node('repo', 'acme/web', {}, [node('issue', '1', {}, [], { label: '#1 Fix' })])
const api = node('repo', 'acme/api', {}, [node('issue', '2', {}, [], { label: '#2 Add' })])

const root = (children: AuditNode[], over: Parameters<typeof node>[2] = {}) =>
  node('root', '', over, children)

/** The table over `children`, on the $ measure over Oct 5..7 unless `props` say otherwise. */
const table = (children: AuditNode[], props: Partial<ComponentProps<typeof AuditTable>> = {}) => (
  <AuditTable
    root={root(children)}
    days={['2026-10-05', '2026-10-06', '2026-10-07']}
    measure="usd"
    selected={null}
    onSelect={() => {}}
    {...props}
  />
)

const shown = () => screen.getAllByRole('button', { name: /^(acme|#)/ }).map((b) => b.textContent)
/** The table row holding the name button `name`. */
const row = (name: string) => screen.getByRole('button', { name }).closest('tr') as HTMLElement

describe('AuditTable', () => {
  it('keeps a row expanded when a refresh inserts a sibling before it', () => {
    const { rerender } = render(table([web]))
    fireEvent.click(screen.getByRole('button', { name: 'Expand repo acme/web' }))
    expect(shown()).toEqual(['acme/web', '#1 Fix'])
    rerender(table([api, web]))
    expect(shown()).toEqual(['acme/api', 'acme/web', '#1 Fix'])
  })

  it('keeps rows apart whose keys would join into the same id', () => {
    // A repo `a` with issue `b`, and a repo whose slug reads like that pair joined.
    const x = node('repo', 'a', {}, [
      node('issue', 'b', {}, [node('agent', 's', {}, [], { label: 'S1' })], { label: 'b' }),
    ])
    const y = node('repo', 'a/issue:b', {}, [node('agent', 't', {}, [], { label: 'T1' })])
    render(table([x, y]))
    fireEvent.click(screen.getByRole('button', { name: 'Expand repo a/issue:b' }))
    fireEvent.click(screen.getByRole('button', { name: 'Expand repo a' }))
    expect(screen.getByRole('button', { name: 'Expand issue b' })).toBeInTheDocument()
    expect(screen.queryByRole('button', { name: 'S1' })).toBeNull()
  })

  it('disables picking a row while the rollup on screen is being replaced', () => {
    const picked: unknown[] = []
    render(table([web], { onSelect: (p) => picked.push(p), disabled: true }))
    const name = screen.getByRole('button', { name: 'acme/web' })
    // Not `disabled`, which can't take focus: closing the detail hands focus to its row.
    expect(name).toHaveAttribute('aria-disabled', 'true')
    expect(name).toHaveClass(
      'aria-disabled:cursor-not-allowed',
      'not-aria-disabled:hover:underline',
    )
    expect(name).not.toHaveClass('hover:underline')
    fireEvent.click(name)
    expect(picked).toEqual([])
  })

  it('pins the Name column, and only it, while the table scrolls sideways (#195)', () => {
    render(table([web]))
    fireEvent.click(screen.getByRole('button', { name: 'Expand repo acme/web' }))
    const [name, ...rest] = screen.getAllByRole('columnheader')
    expect(name).toHaveTextContent('Name')
    expect(name).toHaveAttribute('data-pinned', 'true')
    rest.forEach((h) => expect(h).not.toHaveAttribute('data-pinned'))
    for (const label of ['acme/web', '#1 Fix']) {
      const [first, ...others] = within(row(label)).getAllByRole('cell')
      expect(first).toHaveAttribute('data-pinned', 'true')
      others.forEach((c) => expect(c).not.toHaveAttribute('data-pinned'))
    }
  })

  it('passes the path and label of the row picked', () => {
    const picked: unknown[] = []
    render(table([web], { onSelect: (...args) => picked.push(args) }))
    fireEvent.click(screen.getByRole('button', { name: 'acme/web' }))
    expect(picked).toEqual([[[['repo', 'acme/web']], 'acme/web']])
  })
})

describe('layout', () => {
  const NUMERIC = [
    'Elapsed',
    'Active',
    'Agent-hours (wall)',
    'Waiting on you',
    '$',
    'Tokens',
    'Sessions',
    'Agents',
    'Peer messages',
    'Progress',
  ]

  it('pads every header and cell compactly', () => {
    render(table([web]))
    for (const cell of [
      ...screen.getAllByRole('columnheader'),
      ...within(row('acme/web')).getAllByRole('cell'),
    ])
      expect(cell).toHaveClass('px-2.5', 'py-2')
  })

  it('leaves a row as tall as its content, under no minimum height from the library', () => {
    render(table([web]))
    for (const cell of within(row('acme/web')).getAllByRole('cell'))
      expect(cell).toHaveClass('[&:is(td)]:h-auto')
  })

  it('sets the numeric columns, and only them, right-aligned in tabular mono', () => {
    render(table([web]))
    const cells = within(row('acme/web')).getAllByRole('cell')
    const numeric = screen.getAllByRole('columnheader').filter((h, i) => {
      const right = h.classList.contains('text-right')
      expect((cells[i] as HTMLElement).classList.contains('text-right')).toBe(right)
      if (right) expect(cells[i]).toHaveClass('font-mono', 'tabular-nums')
      return right
    })
    expect(numeric.map((h) => h.textContent)).toEqual(NUMERIC)
  })

  it('keeps the header and a row to one line, letting only a long title wrap', () => {
    render(table([web]))
    for (const cell of [
      ...screen.getAllByRole('columnheader'),
      ...within(row('acme/web')).getAllByRole('cell'),
    ])
      expect(cell).toHaveClass('whitespace-nowrap')
    // The name is as wide as its text up to a cap, and wraps past it; the badge never shrinks.
    const name = screen.getByRole('button', { name: 'acme/web' })
    expect(name).toHaveClass('w-max', 'max-w-64', 'shrink-0', 'whitespace-normal', 'wrap-anywhere')
  })

  it('steps the Name column the same at every level', () => {
    render(table([web]))
    fireEvent.click(screen.getByRole('button', { name: 'Expand repo acme/web' }))
    const name = within(row('acme/web')).getAllByRole('cell')[0]
    expect(name).toHaveClass('pl-4')
    // The library's indent starts at 0.75rem; mr-1 adds the 0.25rem that takes it to pl-4.
    const nested = within(row('#1 Fix')).getAllByRole('cell')[0] as HTMLElement
    expect(nested.style.paddingLeft).toBe('calc(0.75rem + 1 * 1.5rem)')
    expect(nested).toHaveClass('[&[style]]:before:mr-1')
    expect(screen.getByRole('columnheader', { name: 'Name' })).toHaveClass('pl-4')
  })

  it('marks the selected row, and only it, for the row-wide tint', () => {
    const marked = () =>
      screen
        .getAllByRole('row')
        .filter((r) => r.querySelector('[data-state=selected]'))
        .map((r) => within(r).getAllByRole('cell')[0]?.textContent)
    const { container, rerender } = render(table([web, api]))
    expect(marked()).toEqual([])
    rerender(table([web, api], { selected: [['repo', 'acme/api']] }))
    expect(marked()).toEqual([expect.stringContaining('acme/api')])
    // Every cell takes the tint, the pinned Name one included, which is opaque.
    const tint = '[&_tr:has([data-state=selected])>td]:bg-surface-raised'
    expect([...container.querySelectorAll('div')].some((d) => d.classList.contains(tint))).toBe(
      true,
    )
  })
})

describe('level badges', () => {
  it('names the level of every row, agents straight under the PR, Unlinked as no issue', () => {
    const chain = node('repo', 'acme/web', {}, [
      node(
        'epic',
        '10',
        {},
        [
          node(
            'issue',
            '11',
            {},
            [
              node(
                'pr',
                '12',
                {},
                [
                  // A main agent and its subagent: the charge tree has no session level.
                  node('agent', '/work/acme/acme-11', {}, [], { label: 'acme-11' }),
                  node('agent', 's-1/a-1', {}, [], { label: 'implementer' }),
                ],
                { label: 'PR #12' },
              ),
            ],
            { label: '#11 Fix' },
          ),
        ],
        { label: '#10 Epic' },
      ),
    ])
    const unlinked = node('unlinked', '', {}, [], { label: 'Unlinked' })
    const topic = node('topic', 'docs', {}, [], { label: 'docs' })
    render(table([chain, topic, unlinked]))
    fireEvent.click(screen.getByRole('button', { name: 'Expand all' }))
    const level = (name: string) => within(row(name)).getByTestId('level').textContent
    expect(level('acme/web')).toBe('repo')
    expect(level('#10 Epic')).toBe('epic')
    expect(level('#11 Fix')).toBe('issue')
    expect(level('PR #12')).toBe('PR')
    expect(level('acme-11')).toBe('agent')
    expect(level('implementer')).toBe('agent')
    expect(level('docs')).toBe('topic')
    expect(level('Unlinked')).toBe('no issue')
    expect(document.body.textContent).not.toContain('›')
    expect(screen.queryByText('session')).toBeNull()
  })
})

describe('peer messages', () => {
  it('shows each row its own peer-message count, agent rows included', () => {
    const issue = node(
      'issue',
      '11',
      { peerMessages: 3 },
      [
        node('agent', 'p-1/acme-11', { peerMessages: 2 }, [], { label: 'acme-11' }),
        node('agent', 's-1/a-1', { peerMessages: 1 }, [], { label: 'implementer' }),
        node('agent', 's-1/a-2', {}, [], { label: 'reviewer' }),
      ],
      { label: '#11 Fix' },
    )
    render(table([issue]))
    fireEvent.click(screen.getByRole('button', { name: 'Expand all' }))
    const at = screen
      .getAllByRole('columnheader')
      .map((h) => h.textContent)
      .indexOf('Peer messages')
    expect(at).toBeGreaterThan(0)
    const count = (name: string) => within(row(name)).getAllByRole('cell')[at]?.textContent
    expect(count('#11 Fix')).toBe('3')
    expect(count('acme-11')).toBe('2')
    expect(count('implementer')).toBe('1')
    expect(count('reviewer')).toBe('0')
  })
})

describe('breakdown columns', () => {
  // Oct 5 and 7 have work; a main agent and an implementer on two models.
  const busy = node('repo', 'acme/web', {
    costUsd: 3,
    agentMs: 2 * HOUR,
    byDay: [slice('2026-10-05', 1, HOUR), slice('2026-10-07', 2, HOUR)],
    byRole: [slice('implementer', 2, 2 * HOUR), slice('main', 1)],
    byModel: [slice('model-a', 1), slice('model-b', 2, 2 * HOUR)],
  })
  // Only the implementer: its one segment keeps the implementer's colour.
  const solo = node('repo', 'acme/api', {
    costUsd: 1,
    byRole: [slice('implementer', 1)],
    byModel: [slice('model-b', 1)],
  })
  const tree = root([busy, solo], {
    byRole: [slice('implementer', 3, 2 * HOUR), slice('main', 1), slice('', 0.5)],
    byModel: [slice('model-a', 1), slice('model-b', 3, 2 * HOUR)],
  })
  const days = ['2026-10-05', '2026-10-06', '2026-10-07']
  const [d5, d6, d7] = days.map(shortDay)

  it('come after $, unsortable, before Tokens', () => {
    render(table([busy]))
    const headers = screen.getAllByRole('columnheader').map((h) => h.textContent)
    const at = headers.indexOf('$')
    expect(headers.slice(at, at + 5)).toEqual(['$', 'By day', 'By role', 'By model', 'Tokens'])
    for (const name of ['By day', 'By role', 'By model'])
      expect(within(screen.getByRole('columnheader', { name })).queryByRole('button')).toBeNull()
  })

  it('show $ per day of the range, a quiet day as $0', () => {
    render(table([busy], { root: tree }))
    expect(within(row('acme/web')).getByRole('img', { name: /^By day/ })).toHaveAccessibleName(
      `By day: ${d5} $1.00, ${d6} $0.00, ${d7} $2.00`,
    )
  })

  it('split $ by role and model, naming the biggest share under the bar', () => {
    render(table([busy], { root: tree }))
    const r = within(row('acme/web'))
    expect(r.getByRole('img', { name: /^By role/ })).toHaveAccessibleName(
      'By role: main agent $1.00 (33%), implementer $2.00 (67%)',
    )
    expect(r.getByRole('img', { name: /^By model/ })).toHaveAccessibleName(
      'By model: model-b $2.00 (67%), model-a $1.00 (33%)',
    )
    expect(r.getByText('implementer 67%')).toBeInTheDocument()
    expect(r.getByText('model-b 67%')).toBeInTheDocument()
  })

  it('switch to agent-hours on the hours measure', () => {
    render(table([busy], { root: tree, measure: 'hours' }))
    const r = within(row('acme/web'))
    expect(r.getByRole('img', { name: /^By day/ })).toHaveAccessibleName(
      `By day: ${d5} 1h, ${d6} 0m, ${d7} 1h`,
    )
    expect(r.getByRole('img', { name: /^By role/ })).toHaveAccessibleName(
      'By role: implementer 2h (100%)',
    )
    expect(r.getByText('implementer 100%')).toBeInTheDocument()
  })

  it('keep a series in one colour on every row, picked over the whole tree', () => {
    render(table([busy, solo], { root: tree }))
    const colours = (name: string, breakdown: string) =>
      [
        ...within(row(name))
          .getByRole('img', { name: new RegExp(`^${breakdown}`) })
          .querySelectorAll('[data-segment]'),
      ].map((s) => s.className.match(/bg-chart-\d/)?.[0])
    expect(colours('acme/web', 'By role')).toEqual(['bg-chart-6', 'bg-chart-1'])
    expect(colours('acme/api', 'By role')).toEqual(['bg-chart-1'])
    expect(colours('acme/web', 'By model')).toEqual(['bg-chart-4', 'bg-chart-3'])
    expect(colours('acme/api', 'By model')).toEqual(['bg-chart-4'])
  })

  it('name no biggest share on a row with nothing to split', () => {
    const idle = node('repo', 'acme/idle')
    render(table([idle], { root: root([idle], { byRole: tree.metrics.byRole }) }))
    expect(within(row('acme/idle')).queryByText(/%$/)).toBeNull()
  })

  it('are keyed by colour above the tree, for roles and models', () => {
    render(table([busy, solo], { root: tree }))
    const legend = (name: string) =>
      within(screen.getByRole('list', { name }))
        .getAllByRole('listitem')
        .map((li) => ({
          label: li.textContent,
          swatch: li.querySelector('span')?.className.match(/bg-chart-\d/)?.[0],
        }))
    expect(legend('Role colours')).toEqual([
      { label: 'main agent', swatch: 'bg-chart-6' },
      { label: 'implementer', swatch: 'bg-chart-1' },
      { label: 'Unknown', swatch: 'bg-chart-2' },
    ])
    expect(legend('Model colours')).toEqual([
      { label: 'model-b', swatch: 'bg-chart-4' },
      { label: 'model-a', swatch: 'bg-chart-3' },
    ])
  })

  it('key the folded series as Other in the legend', () => {
    const types = ['a', 'b', 'c', 'd', 'e', 'f'].map((k, i) => slice(k, 10 - i))
    render(table([busy], { root: root([busy], { byRole: types }) }))
    const items = within(screen.getByRole('list', { name: 'Role colours' }))
      .getAllByRole('listitem')
      .map((li) => li.textContent)
    expect(items).toEqual(['a', 'b', 'c', 'd', 'Other'])
  })
})
