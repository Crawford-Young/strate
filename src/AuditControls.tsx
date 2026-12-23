// The Audit view's only bar, one row: `title` at its left start, then date range, the repo chips
// in a popover and the $ / hours toggle (the chart and breakdown columns), with `actions` at its
// right end (Refresh GitHub, Export CSV and "Back to live", #27 U2). Its box matches the live
// header's, so "Back to live" lands where "Open audit" was.
import {
  Button,
  DateRangePicker,
  FilterChip,
  Popover,
  PopoverContent,
  PopoverTrigger,
  ToggleGroup,
  ToggleGroupItem,
} from '@crawfordyoung/ui'
import { ChevronDown } from 'lucide-react'
import type { ReactNode } from 'react'
import { localDay, parseDay, UNLINKED, type Measure } from './audit'

/** The range presets, each the last that many local days. */
export const PRESET_DAYS = { '7d': 7, '14d': 14, '30d': 30 } as const
type Preset = keyof typeof PRESET_DAYS
const PRESETS = Object.keys(PRESET_DAYS) as Preset[]
export type Range = Preset | 'custom'

export interface Controls {
  range: Range
  /** The custom range's local days, used while `range` is custom. */
  custom: { from: string; to: string }
  /** The repos picked, `UNLINKED` for the windows in none; empty for every repo. */
  repos: string[]
  measure: Measure
}

interface AuditControlsProps {
  value: Controls
  /** The current range's local days, which a switch to custom starts from. */
  days: { from: string; to: string }
  onChange: (patch: Partial<Controls>) => void
  /** The repo chips, in order (see `repoChips`). */
  repos: string[]
  /** The view's heading, first in the bar. */
  title?: ReactNode
  actions?: ReactNode
}

export function AuditControls({
  value,
  days,
  onChange,
  repos,
  title,
  actions,
}: AuditControlsProps) {
  const isFiltered = value.repos.length > 0
  // The picked repos, or all of them when none is; 0 until the first rollup lists them.
  const shown = isFiltered ? value.repos.length : repos.length
  return (
    // One row at any width: a window too narrow for it scrolls the bar rather than clip Back to live.
    <header className="relative flex min-h-12 flex-none items-center gap-3 overflow-x-auto border-b border-border bg-surface px-3 py-2 *:shrink-0">
      {title}
      <ToggleGroup
        type="single"
        variant="outline"
        size="sm"
        aria-label="Range"
        value={value.range}
        onValueChange={(range: Range | '') => {
          // A single group reports '' when its pressed item is clicked again; keep the range.
          if (range === 'custom') onChange({ range, custom: days })
          else if (range) onChange({ range })
        }}
      >
        {PRESETS.map((p) => (
          <ToggleGroupItem key={p} value={p}>
            {p}
          </ToggleGroupItem>
        ))}
        <ToggleGroupItem value="custom">Custom</ToggleGroupItem>
      </ToggleGroup>
      {value.range === 'custom' && (
        <DateRangePicker
          value={{ from: parseDay(value.custom.from), to: parseDay(value.custom.to) }}
          onValueChange={(range) => {
            if (range?.from)
              onChange({
                custom: { from: localDay(range.from), to: localDay(range.to ?? range.from) },
              })
          }}
        />
      )}
      <Popover>
        <PopoverTrigger asChild>
          <Button
            variant="outline"
            size="sm"
            // With the chips out of sight, the border says a filter is on.
            className={isFiltered ? 'gap-1.5 border-accent' : 'gap-1.5'}
          >
            Repos{shown > 0 && ` (${shown})`}
            <ChevronDown aria-hidden className="size-3.5" />
          </Button>
        </PopoverTrigger>
        <PopoverContent
          align="start"
          aria-label="Filter by repo"
          className="relative max-h-(--radix-popover-content-available-height) w-80 overflow-y-auto p-3"
        >
          <div role="group" aria-label="Repos" className="flex flex-wrap gap-1.5">
            <FilterChip
              label="All repos"
              isSelected={!isFiltered}
              // Pressed again it stays: every repo is already in.
              onClick={() => onChange({ repos: [] })}
              className="h-7"
            />
            {repos.map((r) => (
              <FilterChip
                key={r}
                label={r === UNLINKED ? 'Unlinked' : r}
                title={r === UNLINKED ? undefined : r}
                isSelected={value.repos.includes(r)}
                onClick={() => {
                  const picked = new Set(value.repos)
                  if (picked.has(r)) picked.delete(r)
                  else picked.add(r)
                  onChange({ repos: repos.filter((x) => picked.has(x)) })
                }}
                className="h-7 max-w-full truncate"
              />
            ))}
          </div>
        </PopoverContent>
      </Popover>
      <ToggleGroup
        type="single"
        variant="outline"
        size="sm"
        aria-label="Measure"
        value={value.measure}
        onValueChange={(measure: Measure | '') => {
          if (measure) onChange({ measure })
        }}
      >
        <ToggleGroupItem value="usd">$</ToggleGroupItem>
        <ToggleGroupItem value="hours">Hours</ToggleGroupItem>
      </ToggleGroup>
      <div className="flex-1" />
      {actions}
    </header>
  )
}
