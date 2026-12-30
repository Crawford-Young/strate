import { useEffect, useEffectEvent, useRef, useState, type RefObject } from 'react'
import { onStoreChanged, status, type Status } from './api'

/**
 * Bumps on every `store-changed` event; the shell refetches on it, never on a timer.
 * While `paused` the returned version holds still, so nothing refetches for a hidden
 * view; the events that arrived meanwhile collapse into one bump when it resumes.
 */
export function useStoreVersion(paused = false): number {
  const [version, setVersion] = useState(0)
  useEffect(() => {
    let mounted = true
    let unlisten: (() => void) | undefined
    void onStoreChanged(() => setVersion((v) => v + 1)).then((stop) => {
      if (mounted) unlisten = stop
      else stop()
    })
    return () => {
      mounted = false
      unlisten?.()
    }
  }, [])
  const [held, setHeld] = useState(version)
  if (!paused && held !== version) setHeld(version)
  return paused ? held : version
}

/** The engine's answer to `status`, or why it could not be read; null until either. */
export type EngineStatus = Status | { error: string } | null

/**
 * The engine's status, asked while `active`, again on each store change (a failed read too), and
 * no more once live, which it stays for the rest of the run.
 */
export function useEngineStatus(active: boolean): EngineStatus {
  const [answer, setAnswer] = useState<EngineStatus>(null)
  const watching = active && answer !== 'live'
  useEffect(() => {
    if (!watching) return
    let mounted = true
    const settle = (next: EngineStatus) => {
      if (mounted) setAnswer((was) => (was === 'live' ? was : next))
    }
    const ask = () => void status().then(settle, (e: unknown) => settle({ error: String(e) }))
    const listening = onStoreChanged(ask)
    // Asked once listening, so the change that ends indexing can't slip in between.
    void listening.then(ask)
    return () => {
      mounted = false
      void listening.then((stop) => stop())
    }
  }, [watching])
  return answer
}

/** The Escs a tooltip took that still count, by event. */
const passed = new WeakSet<Event>()

/** Lets `useEscape` act on an Esc a tooltip takes: hiding a hint is not what the key was for. */
export const passEscape = (e: Event) => void passed.add(e)

/**
 * Closes `panel` on Esc while `active`, unless something on top took the key first: an open
 * dialog, menu, popover or hovered tooltip handles it on the way down and prevents its default,
 * so this listens last, on the window. A held key counts once, so it can't close two things.
 *
 * `close` is told whether to move focus to what the panel showed. That is for focus the panel would
 * take with it, or focus that is nowhere; anywhere else, focus and the scroll position stay put.
 */
export function useEscape(
  active: boolean,
  panel: RefObject<HTMLElement | null>,
  close: (moveFocus: boolean) => void,
) {
  const escape = useEffectEvent(() => {
    const from = document.activeElement
    close(from === document.body || (panel.current as HTMLElement).contains(from))
  })
  useEffect(() => {
    if (!active) return
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === 'Escape' && !e.repeat && (!e.defaultPrevented || passed.has(e))) escape()
    }
    window.addEventListener('keydown', onKeyDown)
    return () => window.removeEventListener('keydown', onKeyDown)
  }, [active])
}

type Loaded<T> = { target: string; value: T } | { target: string; error: string }

/**
 * The latest result of `load` for `target`.
 *
 * A new `target` starts a read at once and drops any result still due for the
 * old one. A `version` bump never drops a read in flight: the store changes up
 * to 4 times a second, and dropping would starve a read slower than that.
 * Instead bumps coalesce into one rerun after the read in flight lands, so at
 * most one read per target is in flight and results land in order. A null
 * `target` loads nothing and, like an unmount, drops a queued rerun.
 *
 * `load` gets the value the last read for this target landed with (undefined
 * for a new target or before any landed), so a read can add to it instead of
 * starting over; a failed read leaves it as it was. A read still in flight
 * when the target goes null and comes back lands as that last value.
 */
export function useLoad<T>(
  target: string | null,
  version: number,
  load: (last: T | undefined) => Promise<T>,
): Loaded<T> | null {
  const [loaded, setLoaded] = useState<Loaded<T> | null>(null)
  const run = useEffectEvent(load)
  const reads = useRef({
    generation: 0,
    target: null as string | null,
    busy: false,
    rerun: false,
    last: undefined as T | undefined,
  })
  // A rerun queued behind a read in flight is dropped on unmount, as it is
  // when the target goes null: nothing reads for a view that is gone.
  useEffect(() => {
    const r = reads.current
    return () => {
      r.rerun = false
    }
  }, [])
  useEffect(() => {
    const r = reads.current
    if (target === null) {
      r.rerun = false
      r.last = undefined
      return
    }
    if (r.busy && r.target === target) {
      r.rerun = true
      return
    }
    const generation = ++r.generation
    if (r.target !== target) r.last = undefined
    Object.assign(r, { target, busy: true, rerun: false })
    const read = () => run(r.last).then(settle, (e: unknown) => settle(undefined, String(e)))
    const settle = (value?: T, error?: string) => {
      if (r.generation !== generation) return
      if (error === undefined) r.last = value
      setLoaded(error === undefined ? { target, value: value as T } : { target, error })
      r.busy = r.rerun
      r.rerun = false
      if (r.busy) void read()
    }
    void read()
  }, [target, version])
  return loaded
}

/**
 * The current time, updated each time a whole `periodMs` has passed since
 * `sinceMs`: a minute display that counts from a start ticks once a minute,
 * exactly when its number changes.
 */
export function useClock(sinceMs: number, periodMs = 60_000): number {
  const [now, setNow] = useState(Date.now)
  useEffect(() => {
    let timer: ReturnType<typeof setTimeout>
    const schedule = () => {
      const elapsed = Date.now() - sinceMs
      const wait = periodMs - (((elapsed % periodMs) + periodMs) % periodMs)
      timer = setTimeout(() => {
        setNow(Date.now())
        schedule()
      }, wait)
    }
    schedule()
    return () => clearTimeout(timer)
  }, [sinceMs, periodMs])
  return now
}
