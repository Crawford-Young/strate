// The search palette (#20): Ctrl K from either view finds any agent in the store, live or past, by
// name, task or day. The store does the matching, so the list shows results as they come.
import {
  Alert,
  AlertDescription,
  Command,
  CommandInput,
  CommandItem,
  CommandList,
  Dialog,
  DialogContent,
  DialogDescription,
  DialogTitle,
  Kbd,
} from '@crawfordyoung/ui'
import { useEffect, useRef, useState } from 'react'
import { search, type SearchResult } from './api'
import { agentName } from './AgentCard'
import { daySpan } from './format'
import { useLoad } from './hooks'

/** The most results shown, the newest first. */
const LIMIT = 50

const countLine = (n: number) =>
  n === 0
    ? 'No matches'
    : n === LIMIT
      ? `Newest ${LIMIT} matches`
      : `${n} ${n === 1 ? 'match' : 'matches'}`

function Result({ result, onSelect }: { result: SearchResult; onSelect: () => void }) {
  return (
    <CommandItem value={String(result.id)} onSelect={onSelect} className="gap-4 py-2">
      <span className="flex min-w-0 flex-1 flex-col">
        <span className="truncate font-medium">{agentName(result)}</span>
        <span className="truncate text-xs text-muted-foreground">
          {[result.kind, result.links.length > 1 && `${result.links.length} links`]
            .concat(result.description ?? result.cwd ?? false)
            .filter(Boolean)
            .join(' · ')}
        </span>
      </span>
      <span className="flex-none font-mono text-[11px] text-muted-foreground">
        {daySpan(result.firstMs, result.lastMs)}
      </span>
    </CommandItem>
  )
}

/** What the open palette holds. It unmounts on close, so each opening starts blank. */
function Search({ onPick }: { onPick: (result: SearchResult) => void }) {
  const [text, setText] = useState('')
  const query = text.trim()
  const loaded = useLoad(query || null, 0, () => search(query, LIMIT))
  // The last search's results stay until the next one's land, so the list doesn't blink.
  const shown = query === '' ? null : loaded
  const results = shown && 'value' in shown ? shown.value : []
  // cmdk selects the first item to mount while none is selected, so each read's results land with
  // the selection cleared and, by the read in their keys, as new items: also a second read of the
  // same text.
  const [selected, setSelected] = useState({ search: shown, read: 0, value: '' })
  if (selected.search !== shown) setSelected({ search: shown, read: selected.read + 1, value: '' })
  // cmdk 1.1.1 tells a screen reader of the arrows' moves but not of a first match it selected.
  const inputRef = useRef<HTMLInputElement>(null)
  const listRef = useRef<HTMLDivElement>(null)
  useEffect(() => {
    const option = (listRef.current as HTMLDivElement).querySelector('[aria-selected="true"]')
    const input = inputRef.current as HTMLInputElement
    if (option) input.setAttribute('aria-activedescendant', option.id)
    else input.removeAttribute('aria-activedescendant')
  }, [selected])
  const pick = (result: SearchResult) => {
    // A result of the search before is not what the text asks for now.
    if (shown?.target === query) onPick(result)
  }
  return (
    <Command
      label="Search agents"
      shouldFilter={false}
      vimBindings={false}
      value={selected.value}
      onValueChange={(value) => setSelected((s) => ({ ...s, value }))}
    >
      <CommandInput
        ref={inputRef}
        value={text}
        onValueChange={setText}
        placeholder="Search agents by name, task or day"
      />
      {/* A fixed height, so the centred palette holds still as results come and go. */}
      <div className="relative h-[360px] max-h-[50vh]">
        <CommandList ref={listRef} label="Matches" className="relative max-h-full">
          {results.map((r) => (
            <Result key={`${selected.read}:${r.id}`} result={r} onSelect={() => pick(r)} />
          ))}
        </CommandList>
        {/* Beside the list, not in it: a listbox holds only options. */}
        {shown && 'error' in shown ? (
          <Alert variant="destructive" className="m-2 w-auto">
            <AlertDescription>{`Couldn't search the store: ${shown.error}`}</AlertDescription>
          </Alert>
        ) : (
          results.length === 0 && (
            <p className="px-3 py-6 text-center text-sm text-muted-foreground">
              Search by name, task or day, like 2026-10-12 or 2026-10-01..2026-10-12.
            </p>
          )
        )}
      </div>
      <div className="flex h-9 flex-none items-center gap-3 border-t border-border px-3 text-xs text-muted-foreground">
        <p role="status" className="flex-1">
          {shown && 'value' in shown ? countLine(results.length) : ''}
        </p>
        <span>
          <Kbd>↑</Kbd> <Kbd>↓</Kbd> move
        </span>
        <span>
          <Kbd>Enter</Kbd> open
        </span>
        <span>
          <Kbd>Esc</Kbd> close
        </span>
      </div>
    </Command>
  )
}

interface SearchPaletteProps {
  onPick: (result: SearchResult) => void
  /** The palette closed on a pick: focus is the picked result's to take. */
  onPicked: () => void
}

/**
 * Where focus is, to return it there. In an open menu that is its button: the menu closes as the
 * palette takes focus, and what was focused in it goes too.
 */
function focusedNow(): HTMLElement | null {
  const focused = document.activeElement as HTMLElement | null
  const menu = focused?.closest('[role="dialog"]')
  return menu ? document.querySelector<HTMLElement>(`[aria-controls="${menu.id}"]`) : focused
}

export function SearchPalette({ onPick, onPicked }: SearchPaletteProps) {
  const [open, setOpen] = useState(false)
  // Where focus was at Ctrl K. With no trigger to return to, the dialog would drop it.
  const cameFrom = useRef<HTMLElement | null>(null)
  const picked = useRef(false)
  const contentRef = useRef<HTMLDivElement>(null)
  useEffect(() => {
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key.toLowerCase() !== 'k' || !(e.ctrlKey || e.metaKey) || e.shiftKey || e.altKey) return
      e.preventDefault()
      // Not over an open select: it and the dialog each turn the page's pointer events off and back
      // on, and closing in this order would leave them off.
      if (open || document.activeElement?.closest('[role="listbox"]')) return
      setOpen(true)
      // Reopened while it still animates out, it never gave focus back, so that is still owed to
      // the same place.
      if (contentRef.current) return
      cameFrom.current = focusedNow()
      picked.current = false
    }
    window.addEventListener('keydown', onKeyDown)
    return () => window.removeEventListener('keydown', onKeyDown)
  }, [open])
  return (
    <Dialog open={open} onOpenChange={setOpen}>
      <DialogContent
        ref={contentRef}
        size="lg"
        className="overflow-hidden p-0"
        onCloseAutoFocus={(e) => {
          e.preventDefault()
          if (picked.current) onPicked()
          else cameFrom.current?.focus()
        }}
      >
        <DialogTitle className="sr-only">Search agents</DialogTitle>
        <DialogDescription className="sr-only">
          Finds any agent, live or past. A result opens read-only in the console.
        </DialogDescription>
        <Search
          onPick={(result) => {
            picked.current = true
            onPick(result)
            setOpen(false)
          }}
        />
      </DialogContent>
    </Dialog>
  )
}
