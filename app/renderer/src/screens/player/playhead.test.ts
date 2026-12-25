import { describe, expect, it } from 'vitest'
import { createPlayhead } from './playhead'

function setup(width = 1000) {
  const writes: number[] = []
  const css = { visible: true, reads: 0 }
  const style = { setProperty: (_name: string, value: string) => writes.push(Number(value)) } as unknown as CSSStyleDeclaration
  const head = createPlayhead({
    style,
    checkVisibility: () => {
      css.reads++
      return css.visible
    },
  })
  head.move(0)
  head.resize(width)
  writes.length = 0
  return { head, writes, css }
}

describe('createPlayhead', () => {
  it('writes before the width is known', () => {
    const writes: string[] = []
    const head = createPlayhead({ style: { setProperty: (_: string, v: string) => writes.push(v) } as unknown as CSSStyleDeclaration, checkVisibility: () => true })
    head.move(0.3)
    expect(writes).toEqual(['0.30000'])
  })

  it('skips moves under a quarter of a device pixel, measured from the last write', () => {
    const { head, writes, css } = setup()
    head.move(0.0001)
    head.move(0.0002)
    expect(writes).toEqual([])
    head.move(0.0003)
    expect(writes).toEqual([0.0003])
    head.move(0.0004)
    expect(writes).toHaveLength(1)
    expect(css.reads).toBe(0)
  })

  it('shows a seek at once, in either direction', () => {
    const { head, writes } = setup()
    head.move(0.9)
    head.move(0.1)
    expect(writes).toEqual([0.9, 0.1])
  })

  it('moves through the fade, stops when it is over and writes once on return', () => {
    const { head, writes, css } = setup()
    head.setHidden(true)
    head.move(0.1)
    expect(writes).toEqual([0.1])
    css.visible = false
    for (const f of [0.2, 0.3, 0.4]) head.move(f)
    head.resize(2000)
    expect(writes).toEqual([0.1])
    expect(css.reads).toBe(2)
    head.setHidden(false)
    expect(writes).toEqual([0.1, 0.4])
  })

  it('writes the skipped remainder when the width changes', () => {
    const { head, writes } = setup()
    head.move(0.0002)
    head.resize(4000)
    expect(writes).toEqual([0.0002])
    head.move(0.0003)
    expect(writes).toEqual([0.0002, 0.0003])
  })
})
