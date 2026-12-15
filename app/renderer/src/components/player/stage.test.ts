import { afterEach, expect, it, vi } from 'vitest'
import { FLAT } from '@shared/projection'
import { defaultUpscaling } from '@shared/settings'

vi.mock('@/ipc', () => ({ on: vi.fn() }))
vi.mock('@/state/account', () => ({ isFree: () => true, useAccount: { getState: () => ({}) } }))
vi.mock('@/state/censor', () => ({ MAX_BOXES: 1, censorMask: () => null }))
vi.mock('@/state/live', () => ({ get: () => ({ timeMs: 0, seekGeneration: 0 }) }))
vi.mock('@/state/player', () => ({ usePlayer: { getState: () => ({ projection: FLAT }), subscribe: vi.fn() } }))
vi.mock('@/state/compare', () => ({ useCompare: { subscribe: vi.fn() } }))
vi.mock('@/state/tracking', () => ({ useTracking: { getState: () => ({ source: 'browser' }) } }))
vi.mock('@/state/vr', () => ({ useVr: { getState: () => ({ active: false }), subscribe: vi.fn() } }))

const argv = process.argv
afterEach(() => {
  process.argv = argv
  vi.useRealTimers()
  vi.unstubAllGlobals()
  vi.resetModules()
})

it('uploads the first resized frame when upscaling changes without a window or source resize', async () => {
  vi.useFakeTimers()
  process.argv = [...argv, '--bp-engine=test-engine']
  const native = {
    resize: vi.fn(), setEnhance: vi.fn(), enhanceCapabilities: () => ({}), bgra: () => false,
    videoWidth: () => 320, videoHeight: () => 180, acquire: () => 0, frameSerial: () => 1,
  }
  vi.stubGlobal('window', { devicePixelRatio: 1, addEventListener: vi.fn(), require: () => ({ Engine: class { constructor() { return native } } }) })
  const upload = vi.fn()
  const gl = new Proxy({ texSubImage2D: upload }, { get: (obj, key) => Reflect.get(obj, key) ?? (() => true) })
  const canvas = { getContext: () => gl, clientWidth: 640, clientHeight: 360, addEventListener: vi.fn(), toggleAttribute: vi.fn() }
  vi.stubGlobal('document', { createElement: (tag: string) => tag === 'canvas' ? canvas : { appendChild: vi.fn() } })
  vi.stubGlobal('ResizeObserver', class { observe() {} })
  let frame!: FrameRequestCallback
  vi.stubGlobal('requestAnimationFrame', (next: FrameRequestCallback) => { frame = next })
  const client = await import('@/engine/client')
  client.createEngine()
  const { videoStage } = await import('./stage')
  videoStage().attach(document.createElement('div'))
  frame(0)
  client.applyEnhance({ ...defaultUpscaling(), upscaler: 'sharp' })
  expect([client.width, client.height]).toEqual([640, 360])
  frame(16)
  client.applyEnhance(defaultUpscaling())
  frame(32)
  expect(upload.mock.calls.map(call => call.slice(4, 6))).toEqual([[320, 180], [640, 360], [320, 180]])
})
