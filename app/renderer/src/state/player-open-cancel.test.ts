import { afterEach, beforeEach, expect, it, vi } from 'vitest'
import { defaultSettings, type Settings } from '@shared/settings'
import type { MediaDetail } from '@shared/library'

const mocks = vi.hoisted(() => ({
  invoke: vi.fn(), settings: null as Settings | null, settingsLoad: vi.fn(),
  engine: { load: vi.fn(), play: vi.fn(), setAxis: vi.fn(), setGlobalOffsetMs: vi.fn(), setVolume: vi.fn(), setMuted: vi.fn(), prepare: vi.fn() },
}))
vi.mock('@/ipc', () => ({ invoke: mocks.invoke }))
vi.mock('@/engine/client', () => ({ engine: mocks.engine, applyEnhance: vi.fn() }))
vi.mock('./estimAudio', () => ({ applyEstimAudio: vi.fn(), clearEstimAudio: vi.fn(), estimAudioOn: () => false, loadEstimAudio: vi.fn(async () => undefined) }))
vi.mock('./usage', () => ({ track: vi.fn() }))
vi.mock('./params', () => ({ pushParams: vi.fn() }))
vi.mock('./live', () => ({ get: () => ({ timeMs: 0 }) }))
vi.mock('./account', () => ({ useAccount: { subscribe: vi.fn() } }))
vi.mock('./i18n', () => ({ t: (key: string) => key }))
vi.mock('./library', () => ({ useLibrary: {} }))
vi.mock('./settings', () => ({ useSettings: { getState: () => ({ settings: mocks.settings, load: mocks.settingsLoad, addRecent: vi.fn() }) } }))
vi.mock('./subtitles', () => ({ useSubtitles: { getState: () => ({ load: vi.fn() }) } }))
vi.mock('./tracking', () => ({ useTracking: { getState: () => ({ stop: vi.fn(), autoStart: vi.fn(), setBasePlaybackRate: vi.fn() }) } }))
vi.mock('./ui', () => ({ useUi: { getState: () => ({ setScreen: vi.fn() }) } }))

let player: typeof import('./player').usePlayer
function deferred<T>() {
  let resolve!: (value: T) => void
  const promise = new Promise<T>((done) => { resolve = done })
  return { promise, resolve }
}

beforeEach(async () => {
  vi.resetModules()
  vi.resetAllMocks()
  vi.stubGlobal('window', globalThis)
  mocks.settings = defaultSettings()
  mocks.invoke.mockResolvedValue(null)
  mocks.engine.load.mockResolvedValue({ scripts: [] })
  player = (await import('./player')).usePlayer
})
afterEach(() => vi.unstubAllGlobals())

it('cancels a remote open while settings are loading', async () => {
  const settings = deferred<Settings>()
  mocks.settings = null
  mocks.settingsLoad.mockReturnValue(settings.promise)
  const controller = new AbortController()
  const opening = player.getState().open('/remote.mp4', 0, undefined, true, controller.signal)
  controller.abort()
  settings.resolve(defaultSettings())
  await opening
  expect(player.getState().path).toBeNull()
  expect(mocks.invoke).not.toHaveBeenCalled()
  expect(mocks.engine.load).not.toHaveBeenCalled()
})

it('cancels a remote open while per-video settings are loading', async () => {
  const video = deferred<null>()
  mocks.invoke.mockReturnValueOnce(video.promise)
  const controller = new AbortController()
  const opening = player.getState().open('/remote.mp4', 0, undefined, true, controller.signal)
  expect(mocks.invoke).toHaveBeenCalledWith('video:get', '/remote.mp4')
  controller.abort()
  video.resolve(null)
  await opening
  expect(player.getState().path).toBeNull()
  expect(mocks.engine.load).not.toHaveBeenCalled()
})

it('keeps a subsequent local open working when the remote open is canceled', async () => {
  const video = deferred<null>()
  mocks.invoke.mockReturnValueOnce(video.promise)
  const controller = new AbortController()
  const remote = player.getState().open('/remote.mp4', 0, undefined, true, controller.signal)
  const local = player.getState().open('/local.mp4')
  controller.abort()
  video.resolve(null)
  await Promise.all([remote, local])
  expect(player.getState().path).toBe('/local.mp4')
  expect(mocks.engine.load).toHaveBeenCalledOnce()
  expect(mocks.engine.load.mock.calls[0]?.[0]).toBe('/local.mp4')
})

it('is opening until the last open has had its turn at tracking, however it ends', async () => {
  const loaded = deferred<{ scripts: [] }>()
  mocks.engine.load.mockReturnValueOnce(loaded.promise).mockRejectedValueOnce(new Error('no'))
  const first = player.getState().open('/first.mp4')
  expect(player.getState().opening).toBe(true)
  await vi.waitFor(() => expect(mocks.engine.load).toHaveBeenCalledOnce())
  await expect(player.getState().open('/missing.mp4')).rejects.toThrow('no')
  expect(player.getState().opening).toBe(true)
  loaded.resolve({ scripts: [] })
  await first
  expect(player.getState().opening).toBe(false)
})

it('passes cancellation to native loading and suppresses playback after an aborted load', async () => {
  const loaded = deferred<{ scripts: [] }>()
  mocks.engine.load.mockReturnValueOnce(loaded.promise)
  const controller = new AbortController()
  const opening = player.getState().open('/remote.mp4', 0, undefined, true, controller.signal)
  await vi.waitFor(() => expect(mocks.engine.load).toHaveBeenCalledOnce())
  expect(mocks.engine.load.mock.calls[0]?.[5]).toBe(controller.signal)
  controller.abort()
  loaded.resolve({ scripts: [] })
  await opening
  expect(mocks.engine.play).not.toHaveBeenCalled()
})

it('drops a load the engine superseded, without an error or a retry', async () => {
  const cancelled = Object.assign(new Error('Media load cancelled'), { code: 'Cancelled' })
  let reject!: (error: Error) => void
  mocks.engine.load.mockReturnValueOnce(new Promise((_, fail) => { reject = fail }))
  const first = player.getState().open('/first.mp4')
  await vi.waitFor(() => expect(mocks.engine.load).toHaveBeenCalledOnce())
  const second = player.getState().open('/second.mp4')
  await second
  reject(cancelled)
  await expect(first).resolves.toBeUndefined()
  expect(player.getState().path).toBe('/second.mp4')
  expect(mocks.engine.play).toHaveBeenCalledOnce()
  mocks.engine.load.mockRejectedValueOnce(cancelled)
  await expect(player.getState().open('/third.mp4')).resolves.toBeUndefined()
  expect(mocks.engine.load).toHaveBeenCalledTimes(3)
  mocks.engine.load.mockRejectedValueOnce(new Error('no GPU'))
  await expect(player.getState().open('/fourth.mp4')).rejects.toThrow('no GPU')
})

it("shows the library's quick projection answer before the file loads, not the name's first", async () => {
  const vr180 = { projection: { kind: 'equirect180', layout: 'sbs', fov: 190, swapEyes: false }, source: 'picture' }
  mocks.invoke.mockImplementation(async (channel) => channel === 'library:projection' ? vr180 : null)
  let atLoad: unknown = null
  mocks.engine.load.mockImplementation(async () => {
    atLoad = player.getState().projectionSource
    return { scripts: [] }
  })
  await player.getState().open('/videos/untagged.mp4')
  expect(atLoad).toBe('picture')
  expect(player.getState().projection).toEqual(vr180.projection)
})

it('passes matching script folders to playback', async () => {
  mocks.invoke.mockImplementation(async (channel) => channel === 'library:scriptFolders' ? ['/scripts'] : null)
  await player.getState().open('/videos/scene.mp4')
  expect(mocks.invoke).toHaveBeenCalledWith('library:scriptFolders', '/videos/scene.mp4')
  expect(mocks.engine.load.mock.calls[0]?.[6]).toEqual(['/scripts'])
})

it.each([false, true])('uses the renamed library title when audio tags arrive late: %s', async (lateTags) => {
  const tags = deferred<{ video: boolean; title: string }>()
  const media: Pick<MediaDetail, 'id' | 'path' | 'title' | 'titleSet'> = { id: 1, path: '/scene.mp4', title: 'My title', titleSet: true }
  mocks.invoke.mockImplementation(async (channel) => {
    if (channel === 'library:byPath') return media
    if (channel === 'media:tags') return lateTags ? tags.promise : { video: false, title: 'Embedded title' }
    return null
  })
  await player.getState().open(media.path)
  tags.resolve({ video: false, title: 'Embedded title' })
  await vi.waitFor(() => expect(player.getState().title).toBe('My title'))
})

it('cancels while matching script folders are being found', async () => {
  const folders = deferred<string[]>()
  mocks.invoke.mockImplementation(async (channel) => channel === 'library:scriptFolders' ? folders.promise : null)
  const controller = new AbortController()
  const opening = player.getState().open('/videos/scene.mp4', 0, undefined, true, controller.signal)
  await vi.waitFor(() => expect(mocks.invoke).toHaveBeenCalledWith('library:scriptFolders', '/videos/scene.mp4'))
  controller.abort()
  folders.resolve(['/scripts'])
  await opening
  expect(mocks.engine.load).not.toHaveBeenCalled()
  expect(player.getState().path).toBeNull()
})

it('drops overrides from settings read before Reset all overrides', async () => {
  const tracking = { region: null, own: { L0: { source: 'beat' as const } }, on: false, pace: 0.8 }
  mocks.engine.prepare.mockResolvedValue(undefined)
  mocks.invoke.mockImplementation(async (channel) => channel === 'video:get' ? { globalOffsetMs: 0, axes: {}, tracking } : null)
  await player.getState().prepare('/next.mp4')
  player.getState().dropOverrides()
  await player.getState().open('/next.mp4')
  expect(player.getState().video.tracking).toEqual({ region: null, own: {}, pace: 0.8 })
  const video = deferred<{ globalOffsetMs: number; axes: object; tracking: typeof tracking }>()
  mocks.invoke.mockImplementation(async (channel) => channel === 'video:get' ? video.promise : null)
  const opening = player.getState().open('/other.mp4')
  await vi.waitFor(() => expect(mocks.invoke).toHaveBeenCalledWith('video:get', '/other.mp4'))
  player.getState().dropOverrides()
  video.resolve({ globalOffsetMs: 0, axes: {}, tracking })
  await opening
  expect(player.getState().video.tracking).toEqual({ region: null, own: {}, pace: 0.8 })
})
