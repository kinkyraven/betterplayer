import { afterEach, beforeEach, expect, it, vi } from 'vitest'
import { FLAT } from '@shared/projection'

vi.mock('@/state/account', () => ({ isFree: () => true, useAccount: { getState: () => ({}) } }))
vi.mock('@/ipc', () => ({ invoke: vi.fn() }))

const argv = [...process.argv]
const SLOTS = 4
type Shows = 'right' | 'black'
const GPU = 'NVIDIA GeForce RTX 4090 (0x00002684)'
const PAGE = `ANGLE (NVIDIA, ${GPU} Direct3D11 vs_5_0 ps_5_0, D3D11)`

let warn: ReturnType<typeof vi.spyOn>
beforeEach(() => {
  vi.useFakeTimers()
  warn = vi.spyOn(console, 'warn').mockImplementation(() => {})
})
afterEach(() => {
  process.argv = argv
  vi.unstubAllGlobals()
  vi.useRealTimers()
  vi.restoreAllMocks()
  vi.resetModules()
})

function context(page: string) {
  let shown: { index: number; shows: Shows } | null = null
  const gl = {
    lost: false,
    copied: [] as number[],
    fences: [] as { done: boolean }[],
    TIMEOUT_EXPIRED: 1,
    isContextLost: () => gl.lost,
    getExtension: () => ({ UNMASKED_RENDERER_WEBGL: 'renderer' }),
    getParameter: (name: unknown) => (name === 'renderer' ? page : null),
    texSubImage2D: (...args: unknown[]) => {
      shown = args[8] as typeof shown
      gl.copied.push(shown!.index)
    },
    readPixels: (_x: number, _y: number, _w: number, h: number, _f: number, _t: number, out: Uint8Array) => {
      for (let y = 0; y < h; y++) out.set(shown!.shows === 'black' ? [0, 0, 0, 255] : y < h / 2 ? [200, 40 + 30 * shown!.index, 90, 255] : [30, 60 + 30 * shown!.index, 160, 255], y * 4)
    },
    fenceSync: () => {
      const fence = { done: false }
      gl.fences.push(fence)
      return fence
    },
    clientWaitSync: (fence: { done: boolean }) => (fence.done ? 0 : gl.TIMEOUT_EXPIRED),
  }
  const rest = ['createTexture', 'createFramebuffer', 'bindTexture', 'texStorage2D', 'bindFramebuffer', 'framebufferTexture2D', 'deleteFramebuffer', 'deleteTexture', 'deleteSync', 'flush']
  return Object.assign(gl, Object.fromEntries(rest.map((name) => [name, () => ({})])))
}

async function client({ shows = 'right' as Shows, addon = true, open = () => {}, page = PAGE, adapter = GPU as string | null } = {}) {
  const live = new Set<number>()
  let opened = 0
  let set = 0
  const native = {
    resize: vi.fn(),
    setEnhance: vi.fn(),
    enhanceCapabilities: () => ({}),
    started: () => Promise.resolve(true),
    takeLog: () => [],
    acquire: vi.fn(() => -1),
    releaseFrame: vi.fn(),
    ...(addon ? { resizeShared: vi.fn(() => ({ set: ++set, adapter, handles: Array.from({ length: SLOTS }, () => Buffer.alloc(8)) })) } : {}),
  }
  const importSharedTexture = vi.fn(() => {
    open()
    const id = opened++
    live.add(id)
    return { getVideoFrame: () => ({ index: id % SLOTS, shows, close: () => {} }), release: () => live.delete(id) }
  })
  process.argv = [...argv, '--bp-engine=test-engine']
  vi.stubGlobal('navigator', { platform: 'Win32' })
  vi.stubGlobal('window', {
    devicePixelRatio: 1,
    addEventListener: vi.fn(),
    require: (name: string) => (name === 'electron' ? { sharedTexture: { subtle: { importSharedTexture } } } : { Engine: class { constructor() { return native } } }),
  })
  const c = await import('./client')
  const gl = context(page)
  c.shareWith(gl as unknown as WebGL2RenderingContext)
  c.createEngine()
  const fit = (pixels: boolean, w = 640) => c.resize(w, 360, FLAT, 1920, 1080, false, pixels)
  fit(false)
  await vi.advanceTimersByTimeAsync(300)
  return { c, gl, native, live, fit, importSharedTexture }
}

it('brings frames in textures once a size has settled, and gives each back when the GPU has copied it', async () => {
  const { c, gl, native, live, fit } = await client()
  expect([native.resize.mock.calls.length, c.frames.length, c.routed(false)]).toEqual([1, 3, false])
  fit(false)
  expect([native.resizeShared!.mock.calls.length, c.frames.length, live.size, c.routed(false)]).toEqual([1, 0, SLOTS, true])
  expect(native.releaseFrame.mock.calls).toEqual([[1, 0], [1, 1], [1, 2], [1, 3]])

  native.releaseFrame.mockClear()
  native.acquire.mockReturnValueOnce(2)
  const frame = c.acquireFrame() as import('./client').SharedFrame
  expect([frame.copy(640, 360), gl.copied.at(-1)]).toEqual([true, 2])
  c.acquireFrame()
  expect(native.releaseFrame).not.toHaveBeenCalled()
  gl.fences[0]!.done = true
  c.acquireFrame()
  expect(native.releaseFrame.mock.calls).toEqual([[1, 2]])
  expect(warn).not.toHaveBeenCalled()
})

it('gives a texture back that is not copied', async () => {
  const { c, gl, native, fit } = await client()
  fit(false)
  native.releaseFrame.mockClear()
  native.acquire.mockReturnValueOnce(1).mockReturnValueOnce(2).mockReturnValueOnce(3)
  const next = () => c.acquireFrame() as import('./client').SharedFrame
  expect(next().copy(320, 180)).toBe(false)
  next().drop()
  expect([warn.mock.calls.length, c.routed(false)]).toEqual([0, true])
  gl.texSubImage2D = () => { throw new Error('no') }
  expect(next().copy(640, 360)).toBe(false)
  expect(native.releaseFrame.mock.calls).toEqual([[1, 1], [1, 2], [1, 3]])
  expect([warn.mock.calls.length, c.routed(false)]).toEqual([1, false])
})

it('goes to memory for pixels and while a window is dragged, letting go of the textures', async () => {
  const { c, native, live, fit } = await client()
  fit(false)
  c.route(true)
  expect([c.frames.length, live.size, c.routed(true)]).toEqual([3, 0, true])
  await vi.advanceTimersByTimeAsync(300)
  c.route(false)
  expect([c.frames.length, live.size]).toEqual([0, SLOTS])
  for (const w of [600, 560, 520]) fit(false, w)
  expect([native.resizeShared!.mock.calls.length, c.frames.length, live.size]).toEqual([2, 3, 0])
})

it('opens nothing between two readers of pixels less than the wait apart', async () => {
  const { c, native, fit } = await client()
  const reads = async (pixels: boolean, ms: number) => {
    for (let at = 0; at < ms; at += 10) {
      if (!c.routed(pixels)) fit(pixels)
      await vi.advanceTimersByTimeAsync(10)
    }
  }
  await reads(true, 1000)
  await reads(false, 290)
  await reads(true, 1000)
  expect([native.resizeShared!.mock.calls.length, native.resize.mock.calls.length]).toEqual([0, 1])
  await reads(false, 310)
  expect([native.resizeShared!.mock.calls.length, c.routed(false)]).toEqual([1, true])
})

it('makes new textures after a lost context', async () => {
  const { c, gl, native, live, fit } = await client()
  fit(false)
  gl.lost = true
  c.dropShared()
  expect(live.size).toBe(0)
  fit(false)
  expect(c.frames.length).toBe(3)
  gl.lost = false
  fit(false)
  expect([native.resizeShared!.mock.calls.length, live.size]).toEqual([2, SLOTS])
  expect(warn).not.toHaveBeenCalled()
})

it('makes new textures after a context lost during a copy', async () => {
  const { c, gl, native, live, fit } = await client()
  fit(false)
  native.releaseFrame.mockClear()
  native.acquire.mockReturnValueOnce(1)
  const frame = c.acquireFrame() as import('./client').SharedFrame
  const copy = gl.texSubImage2D
  gl.texSubImage2D = () => {
    gl.lost = true
    throw new Error('lost')
  }
  expect([frame.copy(640, 360), native.releaseFrame.mock.calls]).toEqual([false, [[1, 1]]])
  c.dropShared()
  Object.assign(gl, { lost: false, texSubImage2D: copy })
  fit(false)
  expect([warn.mock.calls.length, live.size]).toEqual([0, SLOTS])
})

it.each([
  ['a texture that shows black', { shows: 'black' as Shows }],
  ['an import that throws', { open: () => { throw new Error('no') } }],
])('stays with memory for the session after %s', async (_, options) => {
  const { c, native, live, fit } = await client(options)
  fit(false)
  fit(false)
  await vi.advanceTimersByTimeAsync(1000)
  fit(false, 500)
  expect([native.resizeShared!.mock.calls.length, c.frames.length, live.size, c.routed(false)]).toEqual([1, 3, 0, true])
  expect(native.releaseFrame).not.toHaveBeenCalled()
  expect(warn).toHaveBeenCalledTimes(1)
})

it.each([
  ['the page on another GPU', { page: PAGE.replace(GPU, 'AMD Radeon(TM) Graphics (0x0000164E)') }],
  ['the page on another card of that name', { page: PAGE.replace('2684', '2685') }],
  ['the page drawn in software', { page: 'ANGLE (Google, Vulkan 1.3.0 (SwiftShader Device (Subzero) (0x0000C0DE)), SwiftShader driver)' }],
  ['the page on that GPU through something else', { page: PAGE.replace('Direct3D11', 'Direct3D9Ex') }],
  ['a GPU without a name', { adapter: null }],
])('opens nothing with %s, which would lose the context', async (_, options) => {
  const { c, native, fit, importSharedTexture } = await client(options)
  fit(false)
  fit(false)
  expect([native.resizeShared!.mock.calls.length, c.frames.length, c.routed(false)]).toEqual([1, 3, true])
  expect(importSharedTexture).not.toHaveBeenCalled()
  expect(warn).toHaveBeenCalledTimes(1)
})

it('stays with memory after an import that loses the context, once that is back too', async () => {
  let gl: { lost: boolean } | undefined
  const made = await client({ open: () => {
    gl!.lost = true
    throw new Error('lost')
  } })
  const { c, fit, importSharedTexture } = made
  gl = made.gl
  fit(false)
  c.dropShared()
  gl.lost = false
  await vi.advanceTimersByTimeAsync(1000)
  fit(false)
  c.route(false)
  expect([importSharedTexture.mock.calls.length, warn.mock.calls.length, c.frames.length]).toEqual([1, 1, 3])
})

it('never tries textures with an older addon', async () => {
  const { c } = await client({ addon: false })
  expect([c.routed(false), c.frames.length]).toEqual([true, 3])
})
