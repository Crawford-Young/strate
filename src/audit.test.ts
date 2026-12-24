import { describe, expect, it } from 'vitest'
import { audit, node, slice } from '../tests/audit-fixtures'
import {
  compact,
  dailyChart,
  dayRange,
  groupGithubErrors,
  hasPath,
  hoursLabel,
  lastDays,
  localDay,
  measured,
  modelLabel,
  modelPalette,
  repoChips,
  roleLabel,
  rolePalette,
  segments,
  shortDay,
  UNLINKED,
} from './audit'

const HOUR = 3_600_000

describe('local days', () => {
  it('formats a date as its local YYYY-MM-DD', () => {
    expect(localDay(new Date(2026, 9, 5, 23, 59))).toBe('2026-10-05')
    expect(localDay(new Date(2026, 0, 1, 0, 0))).toBe('2026-01-01')
  })

  it('spans the last n local days, today included', () => {
    expect(lastDays(7, new Date(2026, 9, 13, 10))).toEqual({ from: '2026-10-07', to: '2026-10-13' })
    expect(lastDays(14, new Date(2026, 2, 3, 1))).toEqual({ from: '2026-02-18', to: '2026-03-03' })
    expect(lastDays(1, new Date(2026, 9, 13))).toEqual({ from: '2026-10-13', to: '2026-10-13' })
  })

  it('labels a day by its local date', () => {
    const want = new Intl.DateTimeFormat(undefined, { month: 'short', day: 'numeric' }).format(
      new Date(2026, 9, 5),
    )
    expect(shortDay('2026-10-05')).toBe(want)
  })

  it('lists every day from..=to, across a month end', () => {
    expect(dayRange('2026-09-29', '2026-10-02')).toEqual([
      '2026-09-29',
      '2026-09-30',
      '2026-10-01',
      '2026-10-02',
    ])
    expect(dayRange('2026-10-02', '2026-10-02')).toEqual(['2026-10-02'])
  })
})

describe('node paths', () => {
  const tree = audit([
    node('repo', 'acme/web', {}, [node('issue', '11')]),
    node('repo', 'acme/api'),
  ])

  it('finds a path step by step from the root', () => {
    expect(hasPath(tree.root, [['repo', 'acme/web']])).toBe(true)
    expect(
      hasPath(tree.root, [
        ['repo', 'acme/web'],
        ['issue', '11'],
      ]),
    ).toBe(true)
  })

  it('misses a path when any step is gone, or matches on kind or key alone', () => {
    expect(
      hasPath(tree.root, [
        ['repo', 'acme/api'],
        ['issue', '11'],
      ]),
    ).toBe(false)
    expect(hasPath(tree.root, [['epic', 'acme/web']])).toBe(false)
    expect(hasPath(tree.root, [['repo', 'acme/x']])).toBe(false)
  })
})

describe('numbers', () => {
  it('shortens counts to k and M', () => {
    expect(compact(0)).toBe('0')
    expect(compact(950)).toBe('950')
    expect(compact(1_234)).toBe('1.2k')
    expect(compact(3_400_000)).toBe('3.4M')
  })

  it('shows time in one unit, to three digits', () => {
    expect(hoursLabel(0)).toBe('0m')
    expect(hoursLabel(0.0005)).toBe('1.8s')
    expect(hoursLabel(0.0095)).toBe('34.2s')
    expect(hoursLabel(0.019)).toBe('1.14m')
    expect(hoursLabel(0.38)).toBe('22.8m')
    expect(hoursLabel(1.05)).toBe('1.05h')
    expect(hoursLabel(12)).toBe('12h')
    expect(hoursLabel(1155)).toBe('1155h')
  })

  it('carries a value that rounds up to the next unit', () => {
    expect(hoursLabel(59.97 / 3600)).toBe('1m')
    expect(hoursLabel(59.97 / 60)).toBe('1h')
  })

  // Steps as recharts picks them: multiples of 0.05 of the step's power of ten.
  it.each([
    0.0005, 0.0095, 0.019, 0.035, 0.0495, 0.095, 0.19, 0.285, 0.35, 0.6, 1.05, 2.85, 28.5, 350,
  ])(
    'keeps the labels of an axis stepping by %d hours apart, and short enough for one line',
    (step) => {
      const labels = [0, 1, 2, 3, 4].map((i) => hoursLabel(i * step))
      expect(new Set(labels).size).toBe(labels.length)
      for (const label of labels) expect(label).toMatch(/^[\d.]{1,4}[smh]$/)
    },
  )
})

describe('the daily chart', () => {
  // A tree's top rows, as the core sorts them: repos by slug, then Unlinked. Each carries its
  // $ and agent-hours per day.
  const tree = audit([
    node('repo', 'acme/api', {
      byDay: [slice('2026-10-07', 1, 3 * HOUR)],
    }),
    node('repo', 'acme/web', {
      byDay: [slice('2026-10-05', 2, 2 * HOUR), slice('2026-10-07', 4, HOUR)],
    }),
    node('unlinked', '', { byDay: [slice('2026-10-05', 0.5, HOUR / 2)] }, [], {
      label: 'Unlinked',
    }),
  ])

  it('stacks one series per top row of the tree, in its order, a row per day in range', () => {
    const chart = dailyChart(tree, 'usd', '2026-10-05', '2026-10-07')
    expect(chart.series.map((s) => s.label)).toEqual(['acme/api', 'acme/web', 'Unlinked'])
    const [api, web, unlinked] = chart.series.map((s) => s.key)
    expect(chart.data).toEqual([
      { day: '2026-10-05', [web as string]: 2, [unlinked as string]: 0.5 },
      { day: '2026-10-06' },
      { day: '2026-10-07', [api as string]: 1, [web as string]: 4 },
    ])
  })

  it('uses series keys a chart reads as plain fields, whatever the slug', () => {
    const chart = dailyChart(tree, 'usd', '2026-10-05', '2026-10-05')
    for (const s of chart.series) expect(s.key).toMatch(/^[a-z0-9]+$/)
  })

  it('charts agent-hours (wall) on the hours measure', () => {
    const chart = dailyChart(tree, 'hours', '2026-10-07', '2026-10-07')
    const [api, web] = chart.series.map((s) => s.key)
    expect(chart.data).toEqual([{ day: '2026-10-07', [api as string]: 3, [web as string]: 1 }])
  })

  // Six rows have a colour each. `usd` is each repo's $ on the 5th; its hours run the other way.
  const many = (usd: number[]) =>
    audit(
      usd.map((n, i) => {
        const day = slice('2026-10-05', n, (10 - n) * HOUR)
        return node('repo', `acme/r${i}`, { costUsd: n, agentMs: day.agentMs, byDay: [day] })
      }),
    )

  it('names every row while each has its own colour', () => {
    const chart = dailyChart(many([1, 2, 3, 4, 5, 6]), 'usd', '2026-10-05', '2026-10-05')
    expect(chart.series.map((s) => s.label)).toEqual([0, 1, 2, 3, 4, 5].map((i) => `acme/r${i}`))
  })

  it('past that names the five largest, in tree order, and adds up the rest', () => {
    const tree = many([1, 9, 3, 8, 2, 7, 6])
    const chart = dailyChart(tree, 'usd', '2026-10-05', '2026-10-06')
    expect(chart.series.map((s) => s.label)).toEqual([
      'acme/r1',
      'acme/r2',
      'acme/r3',
      'acme/r5',
      'acme/r6',
      '2 more',
    ])
    expect(new Set(chart.series.map((s) => s.key)).size).toBe(6)
    const rest = chart.series[5]?.key as string
    expect(chart.data[0]?.[rest]).toBe(3)
    // A day on which none of the rest worked stays empty.
    expect(chart.data[1]).toEqual({ day: '2026-10-06' })
  })

  it('picks the largest on the measure shown', () => {
    const chart = dailyChart(many([1, 9, 3, 8, 2, 7, 6]), 'hours', '2026-10-05', '2026-10-05')
    expect(chart.series.map((s) => s.label)).toEqual([
      'acme/r0',
      'acme/r2',
      'acme/r4',
      'acme/r5',
      'acme/r6',
      '2 more',
    ])
    expect(chart.data[0]?.[chart.series[5]?.key as string]).toBe(3)
  })
})

describe('repo chips', () => {
  it('lists the repos of the read, sorted, then Unlinked when the range has any', () => {
    const read = audit([], { repos: ['acme/api', 'acme/web'], unlinked: true })
    expect(repoChips(read, [])).toEqual(['acme/api', 'acme/web', UNLINKED])
    expect(repoChips(audit([], { repos: ['acme/web'] }), [])).toEqual(['acme/web'])
  })

  it('keeps a picked repo the range no longer holds, so it can be unpicked', () => {
    const read = audit([], { repos: ['acme/web'] })
    expect(repoChips(read, ['acme/old', UNLINKED])).toEqual(['acme/old', 'acme/web', UNLINKED])
  })

  it('lists only the picked ones before the first read lands', () => {
    expect(repoChips(null, [])).toEqual([])
    expect(repoChips(null, ['acme/web'])).toEqual(['acme/web'])
  })
})

describe('breakdown colours', () => {
  it('pins main agents to --chart-6, the other roles by $ to 1..4', () => {
    const p = rolePalette([
      slice('implementer', 5),
      slice('main', 9),
      slice('recon', 1),
      slice('reviewer', 2),
    ])
    expect([...p.named]).toEqual([
      ['main', 6],
      ['implementer', 1],
      ['reviewer', 2],
      ['recon', 3],
    ])
    expect(p.other).toBeNull()
  })

  it('gives the models by $ 4, 3, 2, 1 then 6', () => {
    const p = modelPalette([slice('model-a', 1), slice('model-b', 3), slice('model-c', 2)])
    expect([...p.named]).toEqual([
      ['model-b', 4],
      ['model-c', 3],
      ['model-a', 2],
    ])
  })

  it('keeps --chart-5 for Other in both splits, so no named series shares its colour', () => {
    const keys = ['a', 'b', 'c', 'd', 'e', 'f', 'g'].map((k, i) => slice(k, 10 - i))
    for (const p of [rolePalette(keys), modelPalette(keys)]) {
      expect(p.other).toBe(5)
      expect([...p.named.values()]).not.toContain(5)
    }
    expect([...modelPalette(keys).named.values()]).toEqual([4, 3, 2, 1, 6])
  })

  it('breaks a $ tie by key, so the colours never swap between reads', () => {
    const p = modelPalette([slice('b', 1), slice('a', 1)])
    expect([...p.named.keys()]).toEqual(['a', 'b'])
  })

  it('folds every key past the free colours into Other', () => {
    const types = ['a', 'b', 'c', 'd', 'e', 'f'].map((k, i) => slice(k, 10 - i))
    const p = rolePalette(types)
    expect([...p.named]).toEqual([
      ['a', 1],
      ['b', 2],
      ['c', 3],
      ['d', 4],
    ])
    expect(p.other).toBe(5)
    // Four roles besides main fit without folding.
    expect(rolePalette(types.slice(0, 4)).other).toBeNull()
    expect(rolePalette(types.slice(0, 5)).other).toBe(5)
  })

  // Segment keys can never clash: Other's is no slice key, and '' is one (Unknown, No requests).
  it('draws the slices of a row in legend order, Other last, on the chosen measure', () => {
    const p = rolePalette(['a', 'b', 'c', 'd', 'e', 'f'].map((k, i) => slice(k, 10 - i)))
    const row = [slice('f', 1, HOUR), slice('b', 2, 2 * HOUR), slice('e', 3), slice('x', 4)]
    expect(segments(row, p, 'usd', roleLabel)).toEqual([
      { key: 'slice:b', label: 'b', value: 2, color: 2 },
      { key: 'other', label: 'Other', value: 8, color: 5 },
    ])
    expect(segments(row, p, 'hours', roleLabel)).toEqual([
      { key: 'slice:b', label: 'b', value: 2, color: 2 },
      { key: 'other', label: 'Other', value: 1, color: 5 },
    ])
  })

  it('names the empty keys and the main agent: an unknown role, a cell with no requests', () => {
    expect(roleLabel('')).toBe('Unknown')
    expect(roleLabel('main')).toBe('main agent')
    expect(roleLabel('recon')).toBe('recon')
    expect(modelLabel('')).toBe('No requests')
    expect(modelLabel('model-a')).toBe('model-a')
  })

  it('measures $, or agent-hours in hours', () => {
    expect(measured(slice('a', 2.5, 90 * 60_000), 'usd')).toBe(2.5)
    expect(measured(slice('a', 2.5, 90 * 60_000), 'hours')).toBe(1.5)
  })
})

describe('groupGithubErrors', () => {
  const failed = (repo: string, error: string) => ({ repo, error })

  it('says a single repo plainly, with its message as it came', () => {
    const error = 'GitHub: no repository acme/web'
    expect(groupGithubErrors([failed('web', error)])).toEqual([{ who: 'web', error }])
    expect(groupGithubErrors([])).toEqual([])
  })

  it('says each message once, naming up to three repos', () => {
    const same = (...repos: string[]) => groupGithubErrors(repos.map((r) => failed(r, 'gh: down')))
    expect(same('a', 'b')).toEqual([{ who: '2 repos (a, b)', error: 'gh: down' }])
    expect(same('a', 'b', 'c')).toEqual([{ who: '3 repos (a, b, c)', error: 'gh: down' }])
    expect(same('a', 'b', 'c', 'd', 'e')).toEqual([
      { who: '5 repos (a, b, c and 2 more)', error: 'gh: down' },
    ])
  })

  it('puts the largest group first and keeps ties in the order they came', () => {
    const groups = groupGithubErrors([
      failed('a', 'first'),
      failed('b', 'second'),
      failed('c', 'third'),
      failed('d', 'third'),
    ])
    expect(groups.map((g) => g.who)).toEqual(['2 repos (c, d)', 'a', 'b'])
  })

  it('groups messages that differ only by the repo they name, and keeps the owner', () => {
    const cannot = (name: string) =>
      `Could not resolve to a Repository with the name '${name}'. See github.com/${name}.`
    expect(
      groupGithubErrors([
        failed('web', cannot('acme-labs/web')),
        failed('api.v2', cannot('acme-labs/api.v2')),
        failed('cli', cannot('other-org/cli')),
      ]),
    ).toEqual([
      { who: '2 repos (web, api.v2)', error: cannot('acme-labs/<repo>') },
      { who: 'cli', error: cannot('other-org/cli') },
    ])
  })

  it('takes only owner/name for the repo, not the same word elsewhere', () => {
    // Repos named like parts of gh's own text.
    const error = 'Post "https://api.github.com/graphql": gh timed out'
    expect(
      groupGithubErrors([failed('graphql', error), failed('gh', error), failed('api', error)]),
    ).toEqual([{ who: '3 repos (graphql, gh, api)', error }])
    // A longer name that starts with the repo's is another repo.
    expect(
      groupGithubErrors([
        failed('web', 'no repository o/web-old'),
        failed('app', 'no repository o/web-old'),
        failed('lib', 'no repository o/lib.js'),
        failed('cli', 'no repository o/lib.js'),
      ]).map((g) => g.who),
    ).toEqual(['2 repos (web, app)', '2 repos (lib, cli)'])
  })
})
