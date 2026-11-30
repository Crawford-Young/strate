// A stand-in for the library's resizable panels. happy-dom has no layout, so
// the real group never measures and never reports a layout. This one keeps a
// layout per group, applies `resize`/`collapse` to it and reports every change
// through `onLayoutChanged`, as the real group does after an imperative call. Its handle
// renders the library's drag state as `data-separator`, which happy-dom cannot reach by
// hit-testing: `pressHitMargin` stands in for a drag taken beside the line.
import type {
  PanelImperativeHandle,
  ResizableHandleProps,
  ResizablePanelGroupProps,
} from '@crawfordyoung/ui'
import { screen } from '@testing-library/react'
import {
  createContext,
  type ComponentProps,
  useContext,
  useEffect,
  useImperativeHandle,
  useLayoutEffect,
  useRef,
  useState,
  useSyncExternalStore,
  type ReactNode,
  type Ref,
} from 'react'

type Layout = Record<string, number>

interface Group {
  defaultLayout: Layout
  layout: Layout
  report?: (layout: Layout) => void
}

const groups = new Map<string, Group>()
const GroupId = createContext('')

function change(groupId: string, panelId: string, size: number) {
  const group = groups.get(groupId) as Group
  group.layout = { ...group.layout, [panelId]: size }
  group.report?.(group.layout)
}

/** Drags a group to `layout`, as a user would. */
export function dragTo(groupId: string, layout: Layout) {
  const group = groups.get(groupId) as Group
  group.layout = layout
  group.report?.(layout)
}

/** The `defaultLayout` a group mounted with. */
export function defaultLayoutOf(groupId: string): Layout {
  return (groups.get(groupId) as Group).defaultLayout
}

export function resetGroups() {
  groups.clear()
  interaction = 'inactive'
}

export function ResizablePanelGroup({
  id,
  orientation,
  defaultLayout,
  onLayoutChanged,
  children,
}: ResizablePanelGroupProps) {
  const groupId = String(id)
  useLayoutEffect(() => {
    const group = groups.get(groupId) ?? {
      defaultLayout: { ...defaultLayout },
      layout: { ...defaultLayout },
    }
    group.report = (layout) => onLayoutChanged?.(layout, { isUserInteraction: false })
    groups.set(groupId, group)
    group.report(group.layout)
  })
  return (
    <div data-testid={`group-${groupId}`} data-orientation={orientation}>
      <GroupId.Provider value={groupId}>{children}</GroupId.Provider>
    </div>
  )
}

/** The real panel's content box scrolls (`overflow: auto`) and takes `className`; so does this. */
export const panelClass = (className?: string) => `overflow-auto ${className ?? ''}`.trim()

export function ResizablePanel({
  id,
  panelRef,
  collapsible,
  className,
  children,
}: {
  id?: string | number
  collapsible?: boolean
  panelRef?: Ref<PanelImperativeHandle | null>
  className?: string
  children?: ReactNode
}) {
  const groupId = useContext(GroupId)
  const panelId = String(id)
  useImperativeHandle(panelRef, () => ({
    // Like the real panel, collapse does nothing unless the panel is collapsible.
    collapse: () => {
      if (collapsible) change(groupId, panelId, 0)
    },
    expand: () => {
      throw new Error('strate opens panels with resize(), not expand()')
    },
    resize: (size) => change(groupId, panelId, Number.parseFloat(String(size))),
    isCollapsed: () => groups.get(groupId)?.layout[panelId] === 0,
    getSize: () => ({ asPercentage: groups.get(groupId)?.layout[panelId] ?? 0, inPixels: 0 }),
  }))
  return (
    <section data-testid={`panel-${panelId}`} className={panelClass(className)}>
      {children}
    </section>
  )
}

/**
 * The library's one pointer-interaction state (module-level there too): `active` from a
 * pointerdown it accepts, anywhere in a separator's hit region, until the pointer's release,
 * a pointercancel or the window's blur.
 */
let interaction: 'inactive' | 'active' = 'inactive'
const watchers = new Set<() => void>()
function interact(next: typeof interaction) {
  interaction = next
  for (const watcher of watchers) watcher()
}
const watch = (watcher: () => void) => {
  watchers.add(watcher)
  return () => {
    watchers.delete(watcher)
  }
}

/**
 * A pointerdown in the library's hit margin beside the 1 px line: it lands on the neighbouring
 * panel (`panelId`), never on the separator, and the library still takes it as a drag.
 */
export function pressHitMargin(panelId: string) {
  screen
    .getByTestId(`panel-${panelId}`)
    .dispatchEvent(new PointerEvent('pointerdown', { bubbles: true }))
  interact('active')
}

/**
 * Forwards its props, as the library handle does to the real separator, and renders the
 * separator's `data-separator` the way the library does: `active` while a drag it accepted is
 * on, else `focus` while focused (keyboard resizing is no drag), else `inactive`.
 */
export function ResizableHandle({ elementRef, ...props }: ResizableHandleProps) {
  const state = useSyncExternalStore(watch, () => interaction)
  const [focused, setFocused] = useState(false)
  const element = useRef<HTMLDivElement>(null)
  useEffect(() => {
    const handle = element.current as HTMLDivElement
    const press = () => interact('active')
    const end = () => interact('inactive')
    // Like the library, only the window's own blur (an Alt-Tab mid-drag) ends a drag.
    const blur = (e: Event) => {
      if (e.target === e.currentTarget) end()
    }
    handle.addEventListener('pointerdown', press)
    window.addEventListener('pointerup', end)
    window.addEventListener('pointercancel', end)
    window.addEventListener('blur', blur)
    return () => {
      handle.removeEventListener('pointerdown', press)
      window.removeEventListener('pointerup', end)
      window.removeEventListener('pointercancel', end)
      window.removeEventListener('blur', blur)
    }
  }, [])
  // `elementRef` gets the separator element, as the library's does.
  useImperativeHandle(elementRef, () => element.current as HTMLDivElement)
  return (
    <div
      role="separator"
      {...(props as ComponentProps<'div'>)}
      ref={element}
      data-separator={state === 'active' ? 'active' : focused ? 'focus' : 'inactive'}
      onFocus={() => setFocused(true)}
      onBlur={() => setFocused(false)}
    />
  )
}
