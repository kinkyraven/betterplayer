import type { SwitchedOff } from 'bp-engine'
import { create } from 'zustand'
import { engine } from '@/engine/client'

interface State {
  notice: SwitchedOff | null
  shown: boolean
  hide: () => void
}

export const useSwitchedOff = create<State>((set) => ({
  notice: null,
  shown: false,
  hide: () => set({ shown: false }),
}))

let last = 0

export function checkSwitchedOff() {
  const now = engine.enhanceState().switchedOff
  if (!now || now.id <= last) return
  last = now.id
  useSwitchedOff.setState({ notice: now, shown: true })
}
