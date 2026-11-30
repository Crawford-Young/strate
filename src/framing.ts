// Framing C: where the live canvas puts its graph. Pure, so the first frame is computed from the
// layout's positions and the node footprint, before anything is measured.
import { EASE, MOTION } from '@crawfordyoung/ui'

/** The canvas's free margin: the session header sits in the top band. */
export const FRAME_PADDING = { top: 96, right: 48, bottom: 48, left: 48 } as const

/** The flow's zoom range; a frame never asks for more or less. */
export const MIN_ZOOM = 0.3
export const MAX_ZOOM = 2

/** How long a re-fit eases onto its frame. */
export const REFIT_DURATION_MS: number = MOTION.hero

/** How far down the free area the graph's centre sits, as a share of its height. */
const VERTICAL_ANCHOR = 0.4

/** A cubic-bezier timing curve from (0, 0) to (1, 1), as a function of progress. */
function cubicBezier([x1, y1, x2, y2]: readonly [number, number, number, number]) {
  const at = (u: number, p1: number, p2: number) =>
    3 * (1 - u) ** 2 * u * p1 + 3 * (1 - u) * u ** 2 * p2 + u ** 3
  return (t: number) => {
    // x(u) rises monotonically for control points inside [0, 1], so bisection finds u for t.
    let lo = 0
    let hi = 1
    for (let i = 0; i < 40; i++) {
      const mid = (lo + hi) / 2
      if (at(mid, x1, x2) < t) lo = mid
      else hi = mid
    }
    return at((lo + hi) / 2, y1, y2)
  }
}

/** The library's ease-out (`EASE.out`, cubic-bezier(0.25, 1, 0.5, 1)). */
export const EASE_OUT = cubicBezier(EASE.out)

export interface Bounds {
  x: number
  y: number
  width: number
  height: number
}

export interface Viewport {
  x: number
  y: number
  zoom: number
}

/**
 * The viewport that frames `bounds` (flow coordinates) in a `view` of the given size: fitted
 * to the padded area, zoom clamped to the flow's range, centred across it and 40% down it, kept
 * inside it, its top on the top padding when it is taller. Null when the area has no room.
 */
export function frameC(bounds: Bounds, view: { width: number; height: number }): Viewport | null {
  const { top, right, bottom, left } = FRAME_PADDING
  const areaWidth = view.width - left - right
  const areaHeight = view.height - top - bottom
  if (areaWidth <= 0 || areaHeight <= 0) return null
  const fit = Math.min(areaWidth / bounds.width, areaHeight / bounds.height)
  const zoom = Math.min(Math.max(fit, MIN_ZOOM), MAX_ZOOM)
  const half = (bounds.height * zoom) / 2
  const centreX = left + areaWidth / 2
  // The upper limit first, so a graph taller than the area lands on the lower one: its top.
  const centreY = Math.max(
    Math.min(top + VERTICAL_ANCHOR * areaHeight, top + areaHeight - half),
    top + half,
  )
  return {
    x: centreX - (bounds.x + bounds.width / 2) * zoom,
    y: centreY - (bounds.y + bounds.height / 2) * zoom,
    zoom,
  }
}
