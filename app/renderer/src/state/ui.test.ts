import { expect, it, vi } from 'vitest'
import { useUi } from './ui'

vi.mock('./usage', () => ({ track: vi.fn() }))
vi.mock('@/ipc', () => ({ invoke: vi.fn() }))

it('opens Tags from Settings without changing the normal Utilities entry point', () => {
  const { setScreen, openUtility } = useUi.getState()
  setScreen('settings')
  openUtility('tags')
  expect(useUi.getState()).toMatchObject({ screen: 'utilities', utility: 'tags', previous: 'settings' })
  openUtility('matcher')
  expect(useUi.getState()).toMatchObject({ utility: 'matcher', previous: 'settings' })
  openUtility('tags')
  setScreen('library')
  setScreen('utilities')
  expect(useUi.getState()).toMatchObject({ utility: 'matcher', previous: 'library' })
})
