import { invoke } from '@/ipc'
import { flatEye, type Projection } from '@shared/projection'
import { defaultDlss, type DlssSettings, type FrameGenOverride, type UpscalingSettings } from '@shared/settings'
import { isFree, useAccount } from '@/state/account'
import type { ModelInfo } from '@shared/tracking'
import type { DetectorFiles, ModelVariant } from 'bp-engine'
import { SharedFrames, canImport } from './shared'

type EngineModule = typeof import('bp-engine')

const ENGINE_ARG = '--bp-engine='
const enginePath = process.argv.find((a) => a.startsWith(ENGINE_ARG))?.slice(ENGINE_ARG.length)

let mod: EngineModule | null = null
let modError: Error | null = null

function getMod(): EngineModule {
  if (modError) throw modError
  if (mod) return mod
  try {
    if (!enginePath) throw new Error('Missing --bp-engine argument; main passes it through webPreferences.additionalArguments')
    mod = window.require(enginePath) as EngineModule
    return mod
  } catch (error) {
    modError = error instanceof Error ? error : new Error(String(error))
    throw modError
  }
}

export const axes: EngineModule['axes'] = (...args) => getMod().axes(...args)
export const listPorts: EngineModule['listPorts'] = (...args) => getMod().listPorts(...args)
export const probeSerial: EngineModule['probeSerial'] = (...args) => getMod().probeSerial(...args)
export const bleScan: EngineModule['bleScan'] = (...args) => getMod().bleScan(...args)
export const toyScan: EngineModule['toyScan'] = (...args) => getMod().toyScan(...args)
export const toyDevices: EngineModule['toyDevices'] = (...args) => getMod().toyDevices(...args)
export const version: EngineModule['version'] = (...args) => getMod().version(...args)
export const funscriptJson: EngineModule['funscriptJson'] = (...args) => getMod().funscriptJson(...args)
export const funscriptBundle: EngineModule['funscriptBundle'] = (...args) => getMod().funscriptBundle(...args)
export const simplifyIndices: EngineModule['simplifyIndices'] = (...args) => getMod().simplifyIndices(...args)
export const beatAnalyse: EngineModule['beatAnalyse'] = (...args) => getMod().beatAnalyse(...args)
export const beatAnalyseAsync: EngineModule['beatAnalyseAsync'] = (...args) => getMod().beatAnalyseAsync(...args)
export const beatGenerate: EngineModule['beatGenerate'] = (...args) => getMod().beatGenerate(...args)
export const vrAvailable: EngineModule['vrAvailable'] = (...args) => getMod().vrAvailable(...args)

export async function readScripts(path: string) {
  return getMod().readScripts(path, await invoke('library:scriptFolders', path))
}

export const models = (): ModelInfo[] => getMod().models() as ModelInfo[]

export function modelFiles(model: ModelInfo, paths: readonly string[]): ModelVariant[] {
  return model.files.map((f, i) => ({ width: f.width ?? 640, height: f.height ?? 640, path: paths[i] ?? '' }))
}

export function detectorFiles(model: ModelInfo, paths: readonly string[]): DetectorFiles {
  return { id: model.id, classes: model.classes ?? [], files: modelFiles(model, paths) }
}

export const MAX_HEIGHT = 1440
export const MAX_OUTPUT_PIXELS = 3840 * 2160
const MAX_OUTPUT_DIMENSION = 8192

export let width = 0
export let height = 0
export let frames: Uint8Array[] = []
let shared: SharedFrames | null = null
let gl: WebGL2RenderingContext | null = null
let shareable = false
const SETTLE_MS = 300
let unsettledAt = 0
export let drawnWidth = 0
export let drawnHeight = 0
export let half: Half | null = null

export type Half = 'left' | 'right' | 'top' | 'bottom'

export function shownHalf(p: Projection): Half | null {
  if (p.layout === 'sbs') return p.swapEyes ? 'right' : 'left'
  if (p.layout === 'ou') return p.swapEyes ? 'bottom' : 'top'
  return null
}

let upscalerOn = false

export function outputSize(cssWidth: number, cssHeight: number, projection: Projection, videoWidth: number, videoHeight: number): [number, number] {
  const dpr = window.devicePixelRatio
  let w = Math.round(cssWidth * dpr)
  let h = Math.round(cssHeight * dpr)
  if (projection.kind === 'flat' && videoWidth > 0 && videoHeight > 0) {
    const shown = flatEye(projection, videoWidth, videoHeight)
    const aspect = shown.width / shown.height
    if (w / h > aspect) w = Math.round(h * aspect)
    else h = Math.round(w / aspect)
    if (projection.layout === 'mono' && !upscalerOn && (w > videoWidth || h > videoHeight)) {
      w = videoWidth
      h = videoHeight
    }
  }
  const scale = Math.min(1, upscalerOn ? 1 : MAX_HEIGHT / h,
    Math.sqrt(MAX_OUTPUT_PIXELS / (w * h)), MAX_OUTPUT_DIMENSION / Math.max(w, h))
  w = Math.floor(w * scale)
  h = Math.floor(h * scale)
  return [Math.max(2, w & ~1), Math.max(2, h & ~1)]
}

export function makeBuffers(w: number, h: number): Uint8Array[] {
  return [0, 1, 2].map(() => new Uint8Array(w * h * 4))
}

const BUFFER_SETS = 4
const BUFFER_CACHE_BYTES = 128 * 1024 * 1024
const bufferSets = new Map<string, Uint8Array[]>()

let slot = { cssWidth: 0, cssHeight: 0 }
let fit: { projection: Projection; videoWidth: number; videoHeight: number; whole: boolean; pixels: boolean } | null = null

function buffersFor(w: number, h: number): Uint8Array[] {
  const key = `${w}x${h}`
  const set = bufferSets.get(key) ?? makeBuffers(w, h)
  bufferSets.delete(key)
  bufferSets.set(key, set)
  const byteSize = (buffers: Uint8Array[]) => buffers.reduce((sum, buffer) => sum + buffer.byteLength, 0)
  let bytes = [...bufferSets.values()].reduce((sum, buffers) => sum + byteSize(buffers), 0)
  for (const [old, buffers] of bufferSets) {
    if (bufferSets.size <= BUFFER_SETS && bytes <= BUFFER_CACHE_BYTES) break
    bufferSets.delete(old)
    bytes -= byteSize(buffers)
  }
  return set
}

;[width, height] = [2, 2]
;[drawnWidth, drawnHeight] = [width, height]
frames = buffersFor(width, height)

type Engine = InstanceType<EngineModule['Engine']>
type EnhanceCapabilities = ReturnType<Engine['enhanceCapabilities']>

export let engine: Engine
export let enhanceCapabilities: EnhanceCapabilities

const ytdlp = process.argv.find((a) => a.startsWith('--bp-ytdlp='))?.slice('--bp-ytdlp='.length)
export const hasYtdlp = Boolean(ytdlp)

const PICTURE_OPTIONS = { keepaspect: 'no', 'sub-auto': 'no', sid: 'no', 'audio-display': 'no' }

export function createEngine() {
  const m = getMod()
  engine = new m.Engine(width, height, frames, {
    mpvOptions: {
      ...PICTURE_OPTIONS,
      ...(ytdlp ? { ytdl: 'yes', 'script-opts': `ytdl_hook-ytdl_path=${ytdlp}`, 'ytdl-format': 'bestvideo[vcodec^=avc1][height<=1440]+bestaudio/bestvideo[vcodec^=hev][height<=1440]+bestaudio/bestvideo[height<=1440]+bestaudio/best[height<=1440]/best' } : {}),
    },
  })
  enhanceCapabilities = engine.enhanceCapabilities()
  if (navigator.platform === 'Win32' && typeof engine.resizeShared === 'function' && canImport()) {
    void engine.started().then((up) => (shareable = up), () => {})
  }
  setInterval(() => {
    for (const line of engine.takeLog()) console.debug(`mpv: ${line}`)
  }, 1000)
  window.addEventListener('beforeunload', () => engine.close())
}

export function createVideoPlayer(w: number, h: number, buffers: Uint8Array[]) {
  return new (getMod().VideoPlayer)(w, h, buffers, { hwdec: engine.hwdec(), mpvOptions: PICTURE_OPTIONS })
}

let displayHz = 60

export function setDisplayHz(hz: number) {
  displayHz = hz > 0 ? hz : 60
}

const effectiveDlss = (dlss: DlssSettings): DlssSettings => (isFree(useAccount.getState()) ? defaultDlss() : dlss)

export function applyEnhance(upscaling: UpscalingSettings, override?: FrameGenOverride) {
  const target = override === 'off' ? 'off' : override === 'on' && upscaling.frameGen === 'off' ? 'display' : upscaling.frameGen
  const targetFps = target === 'off' ? undefined : target === 'display' ? displayHz : Number(target)
  const d = effectiveDlss(upscaling.dlss)
  const dlss = {
    nrPreset: d.nrPreset,
    nrStyle: d.nrStyle,
    intensity: d.intensity,
    localTone: d.localTone,
    localStructure: d.localStructure,
    skinStructure: d.skinStructure,
    autoMask: d.autoMask,
    modelPreset: d.modelPreset,
    factor: d.factor,
    inputHeight: d.inputHeight,
    rate: d.rate,
    guide: d.guide,
    bufferSeconds: d.bufferSeconds,
  }
  engine.setEnhance({ upscaler: upscaling.upscaler, targetFps, dlss })
  const on = upscaling.upscaler !== 'off'
  if (on !== upscalerOn) {
    upscalerOn = on
    if (fit) resize(slot.cssWidth, slot.cssHeight, fit.projection, fit.videoWidth, fit.videoHeight, fit.whole, fit.pixels)
  }
}

export function frameFit(drawn: [number, number], projection: Projection, whole: boolean): { size: [number, number]; half: Half | null; drawn: [number, number] } {
  const half = whole ? null : shownHalf(projection)
  if (!half) return { size: drawn, half, drawn }
  const across = half === 'left' || half === 'right'
  const w = across ? Math.max(2, (drawn[0] / 2) & ~1) : drawn[0]
  const h = across ? drawn[1] : Math.max(2, (drawn[1] / 2) & ~1)
  return { size: [w, h], half, drawn: across ? [w * 2, h] : [w, h * 2] }
}

export function shareWith(context: WebGL2RenderingContext) {
  gl = context
}

export function dropShared() {
  shared?.close()
  shared = null
}

function sharing(pixels: boolean): boolean {
  if (pixels) unsettledAt = performance.now()
  return !pixels && shareable && gl !== null && !gl.isContextLost() && performance.now() - unsettledAt >= SETTLE_MS
}

export const routed = (pixels: boolean) => (shared !== null || frames.length > 0) && sharing(pixels) === (shared !== null)

function openShared(w: number, h: number, half: Half | null): SharedFrames | null {
  try {
    return SharedFrames.open(gl!, engine, w, h, half)
  } catch (error) {
    stopSharing(error)
    return null
  }
}

function stopSharing(error: unknown) {
  shareable = false
  console.warn(`Frames go through memory from now on: ${error instanceof Error ? error.message : String(error)}`)
}

function attach(w: number, h: number, half: Half | null, pixels: boolean) {
  const share = sharing(pixels)
  const next = share ? openShared(w, h, half) : null
  if (share) {
    dropShared()
    frames = []
  }
  if (!next) {
    const buffers = buffersFor(w, h)
    engine.resize(w, h, buffers, half)
    dropShared()
    frames = buffers
    return
  }
  shared = next
  bufferSets.clear()
}

export function resize(cssWidth: number, cssHeight: number, projection: Projection, videoWidth: number, videoHeight: number, whole: boolean, pixels: boolean) {
  slot = { cssWidth, cssHeight }
  fit = { projection, videoWidth, videoHeight, whole, pixels }
  const next = frameFit(outputSize(cssWidth, cssHeight, projection, videoWidth, videoHeight), projection, whole)
  const [w, h] = next.size
  if (w !== width || h !== height) unsettledAt = performance.now()
  else if (next.half === half && routed(pixels)) return
  attach(w, h, next.half, pixels)
  width = w
  height = h
  half = next.half
  ;[drawnWidth, drawnHeight] = next.drawn
}

export function route(pixels: boolean) {
  if (!routed(pixels)) attach(width, height, half, pixels)
}

export function warm(projection: Projection, videoWidth: number, videoHeight: number) {
  if (shared || slot.cssWidth === 0 || videoWidth === 0 || videoHeight === 0) return
  const [w, h] = frameFit(outputSize(slot.cssWidth, slot.cssHeight, projection, videoWidth, videoHeight), projection, fit?.whole ?? true).size
  buffersFor(w, h)
}

export interface SharedFrame {
  copy: (w: number, h: number) => boolean
  drop: () => void
}

export function acquireFrame(): Uint8Array | SharedFrame | null {
  shared?.poll()
  const index = engine.acquire()
  if (index < 0) return null
  const from = shared
  if (!from) return frames[index] ?? null
  return {
    copy: (w, h) => {
      try {
        if (w === from.width && h === from.height) {
          from.copy(index)
          return true
        }
      } catch (error) {
        if (!gl!.isContextLost()) stopSharing(error)
      }
      from.release(index)
      return false
    },
    drop: () => from.release(index),
  }
}
