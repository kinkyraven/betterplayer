import { afterEach, expect, it, vi } from 'vitest'
import { FLAT } from '@shared/projection'
import { defaultUpscaling } from '@shared/settings'

vi.mock('@/ipc', () => ({ on: vi.fn() }))
vi.mock('@/state/account', () => ({ isFree: () => true, useAccount: { getState: () => ({}) } }))
const censor = vi.hoisted(() => ({ on: false }))
const player = vi.hoisted(() => ({ opening: false }))
const tracking = vi.hoisted(() => ({ source: 'browser' }))
const compare = vi.hoisted(() => ({ set: (_: { on: boolean }) => {} }))
vi.mock('@/state/censor', () => ({ MAX_BOXES: 1, censorMask: () => null, censoring: () => censor.on }))
vi.mock('@/state/live', () => ({ get: () => ({ timeMs: 0, seekGeneration: 0 }) }))
vi.mock('@/state/player', () => ({ usePlayer: { getState: () => ({ projection: FLAT, path: 'a.mp4', snapshot: { loaded: true }, ...player }), subscribe: vi.fn() } }))
vi.mock('@/state/compare', () => ({ useCompare: { subscribe: (heard: typeof compare.set) => { compare.set = heard } } }))
vi.mock('@/state/tracking', () => ({ needsFrames: () => true, useTracking: { getState: () => tracking } }))
vi.mock('@/state/vr', () => ({ useVr: { getState: () => ({ active: false }), subscribe: vi.fn() } }))

const argv = process.argv
afterEach(() => {
  process.argv = argv
  censor.on = player.opening = false
  tracking.source = 'browser'
  vi.useRealTimers()
  vi.unstubAllGlobals()
  vi.resetModules()
})

async function open() {
  vi.useFakeTimers()
  process.argv = [...argv, '--bp-engine=test-engine']
  const native = {
    resize: vi.fn(), setEnhance: vi.fn(), enhanceCapabilities: () => ({}), bgra: () => false,
    videoWidth: () => 320, videoHeight: () => 180, acquire: () => 0, frameSerial: () => 1, wantsFrames: () => false, trackFrame: vi.fn(),
  }
  vi.stubGlobal('window', { devicePixelRatio: 1, addEventListener: vi.fn(), require: () => ({ Engine: class { constructor() { return native } } }) })
  const upload = vi.fn()
  const draw = vi.fn()
  const gl = new Proxy({ texSubImage2D: upload, drawArrays: draw }, { get: (obj, key) => Reflect.get(obj, key) ?? (() => true) })
  const context = { drawImage: vi.fn() }
  const canvas = { getContext: (kind: string) => (kind === '2d' ? context : gl), clientWidth: 640, clientHeight: 360, addEventListener: vi.fn(), toggleAttribute: vi.fn(), toDataURL: () => 'data:' }
  vi.stubGlobal('document', { createElement: (tag: string) => tag === 'canvas' ? canvas : { appendChild: vi.fn() } })
  vi.stubGlobal('ResizeObserver', class { observe() {} })
  let frame!: FrameRequestCallback
  vi.stubGlobal('requestAnimationFrame', (next: FrameRequestCallback) => { frame = next })
  const client = await import('@/engine/client')
  client.createEngine()
  const { videoStage } = await import('./stage')
  const stage = videoStage()
  stage.attach(document.createElement('div'))
  return { client, native, stage, upload, draw, next: () => frame(0) }
}

it('uploads the first resized frame when upscaling changes without a window or source resize', async () => {
  const { client, upload, next } = await open()
  next()
  client.applyEnhance({ ...defaultUpscaling(), upscaler: 'sharp' })
  expect([client.width, client.height]).toEqual([640, 360])
  next()
  client.applyEnhance(defaultUpscaling())
  next()
  expect(upload.mock.calls.map(call => call.slice(4, 6))).toEqual([[320, 180], [640, 360], [320, 180]])
})

it.each([
  ['Beta Censoring', () => { censor.on = true }],
  ['the tracker', () => { tracking.source = 'player' }],
  ['the upscaler comparison', () => compare.set({ on: true })],
  ['a file still opening', () => { player.opening = true }],
])('keeps frames in memory for %s', async (_, begin) => {
  const { client, next } = await open()
  const routed = vi.spyOn(client, 'routed')
  next()
  expect(routed).toHaveBeenLastCalledWith(false)
  begin()
  next()
  next()
  expect(routed).toHaveBeenLastCalledWith(true)
})

it('leaves frames in textures while a file opens', async () => {
  const { client, next } = await open()
  const routed = vi.spyOn(client, 'routed').mockReturnValue(true)
  vi.spyOn(client, 'frames', 'get').mockReturnValue([])
  vi.spyOn(client, 'acquireFrame').mockReturnValue(null)
  player.opening = true
  next()
  expect(routed).toHaveBeenLastCalledWith(false)
})

it('takes or gives back a texture before anything that can fail', async () => {
  const { client, stage, next } = await open()
  const texture = { copy: vi.fn(() => true), drop: vi.fn() }
  vi.spyOn(client, 'acquireFrame').mockReturnValue(texture)
  ;(client.engine as unknown as { matteGrid: () => void }).matteGrid = () => { throw new Error('no') }
  stage.setKeying({ kind: 'mask', featherPx: 1 })
  expect(next).toThrow('no')
  expect(texture.copy).toHaveBeenCalledTimes(1)
})

it('draws no picture that came in a texture once Beta Censoring is on, until one came through memory', async () => {
  const { client, stage, draw, next } = await open()
  const texture = { copy: vi.fn(() => true), drop: vi.fn() }
  const frames = vi.spyOn(client, 'acquireFrame').mockReturnValue(texture)
  next()
  expect([texture.copy.mock.calls.length, draw.mock.calls.length, stage.capture()]).toEqual([1, 1, expect.anything()])

  censor.on = true
  draw.mockClear()
  next()
  expect([texture.copy.mock.calls.length, texture.drop.mock.calls.length]).toEqual([1, 1])
  frames.mockReturnValue(null)
  stage.setKeying({ kind: 'colour', key: 0, feather: 'distance', featherPx: 1 } as never)
  next()
  expect(stage.capture()).toBeNull()
  client.applyEnhance({ ...defaultUpscaling(), upscaler: 'sharp' })
  next()
  expect(draw).not.toHaveBeenCalled()

  frames.mockReturnValue(new Uint8Array(640 * 360 * 4))
  next()
  expect(draw).toHaveBeenCalledTimes(1)
  expect(stage.capture()).not.toBeNull()
})
