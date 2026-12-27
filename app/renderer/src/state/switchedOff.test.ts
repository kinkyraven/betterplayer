import { expect, it, vi } from 'vitest'

const state = vi.hoisted(() => ({ switchedOff: undefined as unknown }))
vi.mock('@/engine/client', () => ({ engine: { enhanceState: () => state } }))
import { checkSwitchedOff, useSwitchedOff } from './switchedOff'

function told(id?: number) {
  state.switchedOff = id && { id, feature: 'dlss', cause: 'slow', detail: '' }
  checkSwitchedOff()
  const { shown, hide } = useSwitchedOff.getState()
  hide()
  return shown
}

it('tells each switch off once, also when the same one is reported again', () => {
  expect(told()).toBe(false)
  expect(told(1)).toBe(true)
  expect(told(1)).toBe(false)
  expect(told()).toBe(false)
  expect(told(1)).toBe(false)
  expect(told(2)).toBe(true)
})
