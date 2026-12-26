import type { SharedTextureImportedSubtle } from 'electron'
import type { Engine } from 'bp-engine'

const PATTERN = [[200, 40, 90], [30, 60, 160]] as const
const STEP = 30

type Gl = WebGL2RenderingContext

export function canImport(): boolean {
  return typeof electronShared()?.importSharedTexture === 'function'
}

function electronShared() {
  return (window.require('electron') as Partial<typeof import('electron')>).sharedTexture?.subtle
}

function renderer(gl: Gl): string {
  const info = gl.getExtension('WEBGL_debug_renderer_info')
  return String(info && gl.getParameter(info.UNMASKED_RENDERER_WEBGL))
}

export class SharedFrames {
  private readonly textures: SharedTextureImportedSubtle[] = []
  private readonly copying: { index: number; done: WebGLSync }[] = []

  private constructor(
    private readonly gl: Gl,
    private readonly engine: Engine,
    private readonly set: number,
    readonly width: number,
    readonly height: number,
  ) {}

  static open(gl: Gl, engine: Engine, width: number, height: number, half: string | null): SharedFrames {
    const { set, handles, adapter } = engine.resizeShared(width, height, half)
    const here = renderer(gl)
    if (!adapter || !here.includes(`, ${adapter} Direct3D11 `)) throw new Error(`the window is drawn by ${here}, the video by ${adapter ?? 'a GPU without a name'}`)
    const shared = new SharedFrames(gl, engine, set, width, height)
    try {
      for (const ntHandle of handles) shared.textures.push(electronShared()!.importSharedTexture({ pixelFormat: 'rgba', codedSize: { width, height }, handle: { ntHandle } }))
      shared.check()
    } catch (error) {
      shared.close()
      throw error
    }
    handles.forEach((_, index) => engine.releaseFrame(set, index))
    return shared
  }

  private check() {
    const { gl, width, height } = this
    const tex = gl.createTexture()
    const fbo = gl.createFramebuffer()
    const bound = gl.getParameter(gl.TEXTURE_BINDING_2D) as WebGLTexture | null
    const column = new Uint8Array(height * 4)
    try {
      gl.bindTexture(gl.TEXTURE_2D, tex)
      gl.texStorage2D(gl.TEXTURE_2D, 1, gl.RGBA8, width, height)
      gl.bindFramebuffer(gl.FRAMEBUFFER, fbo)
      gl.framebufferTexture2D(gl.FRAMEBUFFER, gl.COLOR_ATTACHMENT0, gl.TEXTURE_2D, tex, 0)
      this.textures.forEach((_, index) => {
        this.upload(index)
        gl.readPixels(width - 1, 0, 1, height, gl.RGBA, gl.UNSIGNED_BYTE, column)
        PATTERN.forEach(([r, g, b], half) => {
          const got = [...column.subarray(half * (height - 1) * 4, half * (height - 1) * 4 + 3)]
          if ([r, g + index * STEP, b].some((want, i) => Math.abs(want - (got[i] ?? 0)) > 1)) throw new Error(`texture ${index} shows ${got.join(' ')}`)
        })
      })
    } finally {
      gl.bindFramebuffer(gl.FRAMEBUFFER, null)
      gl.bindTexture(gl.TEXTURE_2D, bound)
      gl.deleteFramebuffer(fbo)
      gl.deleteTexture(tex)
    }
  }

  private upload(index: number) {
    const { gl } = this
    const frame = this.textures[index]!.getVideoFrame()
    try {
      gl.texSubImage2D(gl.TEXTURE_2D, 0, 0, 0, this.width, this.height, gl.RGBA, gl.UNSIGNED_BYTE, frame)
    } finally {
      frame.close()
    }
  }

  copy(index: number) {
    const { gl } = this
    this.upload(index)
    const done = gl.fenceSync(gl.SYNC_GPU_COMMANDS_COMPLETE, 0)
    gl.flush()
    if (done) this.copying.push({ index, done })
    else this.release(index)
  }

  release(index: number) {
    this.engine.releaseFrame(this.set, index)
  }

  poll() {
    const { gl, copying } = this
    while (copying[0] && gl.clientWaitSync(copying[0].done, 0, 0) !== gl.TIMEOUT_EXPIRED) {
      const { index, done } = copying.shift()!
      gl.deleteSync(done)
      this.release(index)
    }
  }

  close() {
    for (const { done } of this.copying.splice(0)) this.gl.deleteSync(done)
    for (const texture of this.textures.splice(0)) texture.release()
  }
}
