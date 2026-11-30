import { describe, expect, it } from 'vitest'
import { EASE_OUT, FRAME_PADDING, REFIT_DURATION_MS, frameC } from './framing'

// Padding top 96, right/bottom/left 48. A 1048x744 view leaves a 952x600 area whose origin is (48, 96),
// so its centre is x 524 and the graph's vertical centre sits at 96 + 0.4 * 600 = 336.
const VIEW = { width: 1048, height: 744 }
const at = (x: number, y: number, width: number, height: number) => ({ x, y, width, height })

function expectFrame(
  got: { x: number; y: number; zoom: number } | null,
  want: { x: number; y: number; zoom: number },
) {
  expect(got).not.toBeNull()
  const frame = got as { x: number; y: number; zoom: number }
  expect(frame.zoom).toBeCloseTo(want.zoom, 6)
  expect(frame.x).toBeCloseTo(want.x, 6)
  expect(frame.y).toBeCloseTo(want.y, 6)
}

describe('framing constants', () => {
  it('pads 96 on top and 48 on the other sides, and re-fits over 600 ms', () => {
    expect(FRAME_PADDING).toEqual({ top: 96, right: 48, bottom: 48, left: 48 })
    expect(REFIT_DURATION_MS).toBe(600)
  })

  it('eases out: starts at 0, ends at 1, and is past halfway at the midpoint', () => {
    expect(EASE_OUT(0)).toBeCloseTo(0, 6)
    expect(EASE_OUT(1)).toBeCloseTo(1, 6)
    expect(EASE_OUT(0.5)).toBeGreaterThan(0.5)
    expect(EASE_OUT(0.25)).toBeGreaterThan(0.25)
  })
})

describe('frameC', () => {
  it('fits a wide graph to the area width, centred across it, 40% down the area', () => {
    // zoom = min(952 / 2000, 600 / 400) = 0.476; scaled height 190.4, centred at y 336.
    expectFrame(frameC(at(0, 0, 2000, 400), VIEW), { zoom: 0.476, x: 48, y: 336 - 200 * 0.476 })
  })

  it('fits a tall graph to the area height and pulls it down to the top padding', () => {
    // zoom = min(952 / 400, 600 / 1500) = 0.4. Scaled height 600 centred at 336 would start at 36,
    // above the 96 padding, so its top lands on 96 (centre 396). The bounds origin is offset.
    expectFrame(frameC(at(100, 50, 400, 1500), VIEW), {
      zoom: 0.4,
      x: 524 - (100 + 200) * 0.4,
      y: 396 - (50 + 750) * 0.4,
    })
  })

  it('draws a graph that exactly fills the area at zoom 1 from the left and top padding', () => {
    expectFrame(frameC(at(0, 0, 952, 600), VIEW), { zoom: 1, x: 48, y: 96 })
  })

  it('zooms a small graph in to 2, no further, with the 40% vertical offset', () => {
    // One node: 232 x 106 would fit at 4.1x; clamped to 2. Scaled 464 x 212, centre (524, 336).
    expectFrame(frameC(at(0, 0, 232, 106), VIEW), { zoom: 2, x: 524 - 116 * 2, y: 336 - 53 * 2 })
  })

  it('clamps at zoom 0.3 and puts the top of an overflowing graph on the top padding', () => {
    // 3000 x 3000 wants 0.2; at 0.3 it is 900 tall in a 600 area.
    const frame = frameC(at(0, 0, 3000, 3000), VIEW)
    expectFrame(frame, { zoom: 0.3, x: 524 - 1500 * 0.3, y: 96 })
  })

  it('returns null when the padded area has no positive width or height', () => {
    expect(frameC(at(0, 0, 232, 106), { width: 0, height: 0 })).toBeNull()
    expect(frameC(at(0, 0, 232, 106), { width: 96, height: 744 })).toBeNull()
    expect(frameC(at(0, 0, 232, 106), { width: 1048, height: 144 })).toBeNull()
    expect(frameC(at(0, 0, 232, 106), { width: 50, height: 100 })).toBeNull()
  })

  it('frames the smallest positive area rather than refusing it', () => {
    expect(frameC(at(0, 0, 232, 106), { width: 97, height: 145 })).not.toBeNull()
  })
})
