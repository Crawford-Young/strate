/**
 * A focus ring inside a box whose own children fill it. An inset ring paints under them, so this
 * one is an overlay, above the canvas's z-10 controls. The box, or its parent, must be positioned.
 */
export const COVERED_RING =
  'focus-visible:after:pointer-events-none focus-visible:after:absolute focus-visible:after:inset-0 focus-visible:after:z-20 focus-visible:after:ring-2 focus-visible:after:ring-inset focus-visible:after:ring-ring'
