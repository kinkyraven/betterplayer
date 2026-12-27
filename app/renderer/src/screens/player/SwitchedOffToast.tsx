import { ChevronDown, X } from 'lucide-react'
import type { SwitchedOff } from 'bp-engine'
import { useEffect, useState } from 'react'
import type { MessageKey } from '@shared/i18n'
import { IconButton } from '@/components/ui/IconButton'
import { cx } from '@/lib/cx'
import { useT } from '@/state/i18n'
import { usePlayer } from '@/state/player'
import { checkSwitchedOff, useSwitchedOff } from '@/state/switchedOff'
import './SwitchedOffToast.css'

const CHECK_MS = 1000
const SHOW_MS = 4000
const SHOW_TV_MS = 8000

const TITLE: Record<SwitchedOff['feature'], MessageKey> = {
  dlss: 'player.switchedOff.dlss',
  frameGen: 'player.switchedOff.frameGen',
}
const WHY: Record<SwitchedOff['feature'], Record<SwitchedOff['cause'], MessageKey>> = {
  dlss: { slow: 'player.switchedOff.dlssSlow', failed: 'player.switchedOff.dlssFailed', restart: 'player.switchedOff.restart' },
  frameGen: { slow: 'player.switchedOff.frameGenSlow', failed: 'player.switchedOff.frameGenFailed', restart: 'player.switchedOff.restart' },
}

export function SwitchedOffToast({ tv = false }: { tv?: boolean }) {
  const t = useT()
  const { notice, shown, hide } = useSwitchedOff()
  const loaded = usePlayer((s) => s.path !== null && s.snapshot.loaded)
  const [held, setHeld] = useState(false)

  useEffect(() => {
    if (!loaded) return
    const timer = setInterval(checkSwitchedOff, CHECK_MS)
    return () => clearInterval(timer)
  }, [loaded])
  useEffect(() => {
    if (!shown || (held && !tv)) return
    const timer = setTimeout(hide, tv ? SHOW_TV_MS : SHOW_MS)
    return () => clearTimeout(timer)
  }, [notice, shown, held, hide, tv])
  useEffect(() => hide, [hide])

  const open = tv || held
  const hold = (on: boolean) => setHeld(shown && on)
  const close = () => {
    setHeld(false)
    hide()
  }
  return (
    <div
      className={cx('off-toast', open && 'open', !shown && 'gone')}
      role="status"
      onPointerEnter={() => hold(true)}
      onPointerLeave={(e) => hold(e.currentTarget.querySelector(':focus-visible') !== null)}
      onFocus={() => hold(true)}
      onBlur={(e) => hold(e.currentTarget.matches(':hover'))}
    >
      {notice && (
        <>
          <div className="off-head">
            {tv ? <span>{t(TITLE[notice.feature])}</span> : (
              <button type="button" className="off-title" aria-expanded={open}>
                {t(TITLE[notice.feature])}
                <ChevronDown />
              </button>
            )}
            {!tv && <IconButton label={t('common.close')} onClick={close}><X /></IconButton>}
          </div>
          <div className="off-more">
            <div>
              <p>{t(WHY[notice.feature][notice.cause])}</p>
              {notice.cause === 'failed' && notice.detail && <p className="faint">{notice.detail}</p>}
            </div>
          </div>
        </>
      )}
    </div>
  )
}
