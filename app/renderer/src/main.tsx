import './styles/tokens.css'
import './styles/base.css'
import './styles/motion.css'
import './components/ui/Sheet.css'
import { StrictMode } from 'react'
import { createRoot } from 'react-dom/client'
import { flushSync } from 'react-dom'
import { App } from './app/App'
import { Recover, RecoverScreen } from './app/Recover'
import { applyEnhance, createEngine, engine, setDisplayHz } from './engine/client'
import { startEngineEvents } from './engine/events'
import { startAccount } from './state/account'
import { startChaster } from './state/chaster'
import { startDenial } from './state/denial'
import { startCensor } from './state/censor'
import { applyIntiface } from './state/intiface'
import { invoke, on } from './ipc'
import type { PortalDevOp } from '@shared/portals'
import { startBroadcast } from './state/broadcast'
import { useBrowser } from './state/browser'
import { pushStopOnPause, useDevices } from './state/devices'
import { useEditor } from './state/editor'
import { pushEstim } from './state/estim'
import { startHeadsets, useFollow } from './state/follow'
import { startHeadsetCensor } from './state/headsetCensor'
import { startI18n } from './state/i18n'
import { useLibrary } from './state/library'
import { usePlayer } from './state/player'
import { startQuestDom } from './state/questDom'
import { startQuestToys } from './state/questToys'
import { useSession } from './state/session'
import { useRemote } from './state/remote'
import { useSettings } from './state/settings'
import { useTracking } from './state/tracking'
import { useUi } from './state/ui'
import { startVr, useVr } from './state/vr'
import { startPassthrough } from './state/passthrough'
import { startCreator } from './state/passthroughCreator'

document.documentElement.dataset.platform = process.platform

const RESHUFFLE_IDLE_MS = 30 * 60_000

Object.assign(window, {
  __bp: { get engine() { return engine }, usePlayer, useSession, useDevices, useSettings, useUi, useFollow, useTracking, useBrowser, useRemote, useEditor, useVr, invoke, portalsDev: (op: PortalDevOp) => invoke('portals:dev', op) },
})

async function boot() {
  const root = document.getElementById('root')
  if (!root) throw new Error('Missing #root')
  const report = (where: string, error: unknown) => void invoke('app:reportError', `${where}: ${error instanceof Error ? (error.stack ?? error.message) : String(error)}`)
  window.addEventListener('error', (e) => report('uncaught', e.error instanceof Error ? e.error : e.message))
  window.addEventListener('unhandledrejection', (e) => report('unhandled rejection', e.reason))
  const reactRoot = createRoot(root)
  flushSync(() =>
    reactRoot.render(
      <StrictMode>
        <Recover>
          <App />
        </Recover>
      </StrictMode>,
    ),
  )
  void startI18n().catch((error: unknown) => report('i18n', error))
  await new Promise<void>((resolve) => requestAnimationFrame(() => setTimeout(resolve)))
  performance.mark('shell-painted')
  const fail = (error: unknown) => {
    report('boot', error)
    flushSync(() => reactRoot.render(<RecoverScreen />))
  }
  try {
    useLibrary.getState().init()
    createEngine()
    performance.mark('engine-created')
    engine.started().catch((error) => {
      useDevices.getState().disconnectAll()
      fail(error)
    })

    const settings = await useSettings.getState().load()
    engine.setHwdec(settings.playback.hwdec)
    pushEstim(settings.estim)
    setDisplayHz(await invoke('window:displayHz'))
    applyEnhance(settings.upscaling)
    useDevices.getState().connectSaved(settings.devices.outputs)
    pushStopOnPause(settings.devices.stopOnPause)
    applyIntiface(settings.intiface)
    useUi.getState().setFullscreen(await invoke('window:isFullscreen'))
    on('window:fullscreen', (fullscreen) => useUi.getState().setFullscreen(fullscreen))
    if (settings.appearance.startInMediaCentre) useUi.getState().setMediaCentre(true)
    startEngineEvents()
    startHeadsets()
    startQuestToys()
    startQuestDom()
    startChaster()
    startCensor()
    startDenial()
    startAccount()
    startVr()
    startPassthrough()
    startCreator()
    startHeadsetCensor()
    void useRemote.getState().init()
    void startBroadcast()
    useBrowser.getState().init()
    useUi.subscribe((ui, prev) => {
      if (ui.screen !== 'browser' || prev.screen === 'browser') return
      const player = usePlayer.getState()
      if (player.snapshot.loaded && !player.snapshot.paused) player.pause()
    })
    let lastActive = Date.now()
    const active = () => {
      const now = Date.now()
      const { loaded, paused } = usePlayer.getState().snapshot
      if (now - lastActive > RESHUFFLE_IDLE_MS && !(loaded && !paused)) void useLibrary.getState().reshuffle()
      lastActive = now
    }
    for (const type of ['pointermove', 'pointerdown', 'keydown', 'wheel']) window.addEventListener(type, active, { capture: true, passive: true })
    usePlayer.subscribe((s, prev) => {
      if (s.snapshot.paused !== prev.snapshot.paused) lastActive = Date.now()
    })
    const fileArg = process.argv.find((a) => a.startsWith('--bp-file='))
    const startArg = process.argv.find((a) => a.startsWith('--bp-start='))
    if (fileArg) void usePlayer.getState().open(fileArg.slice('--bp-file='.length), startArg ? Number(startArg.slice('--bp-start='.length)) : undefined)
    on('app:openFile', (path) => void usePlayer.getState().open(path))
  } catch (error) {
    fail(error)
  }
}

void boot()
