import { ChevronDown } from 'lucide-react'
import { useT } from '@/state/i18n'
import { useUi } from '@/state/ui'
import { Button } from './Button'
import './ExitFullscreen.css'

export function ExitFullscreen({ inline = false }: { inline?: boolean }) {
  const t = useT()
  const toggleFullscreen = useUi((s) => s.toggleFullscreen)
  const button = (
    <Button aria-keyshortcuts="F11" onClick={() => void toggleFullscreen(false)}>
      <ChevronDown aria-hidden="true" />
      {t('player.controls.exitFullscreen')} (F11)
    </Button>
  )
  return inline ? button : <div className="fullscreen-edge">{button}</div>
}
