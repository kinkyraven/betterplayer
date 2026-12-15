import type { FollowState } from 'bp-engine'
import type { Translate } from '@shared/i18n'

const timestampOff = (state: FollowState, reached: boolean) => state.kind === 'heresphere' && !reached && /timed out|refused/i.test(state.error ?? '')

export function followStatus(t: Translate, state: FollowState, ready: boolean | 'error' | null, reached: boolean): string {
  if (state.status === 'error') return timestampOff(state, reached) ? t('settings.headsets.hereSphereTimestamp') : (state.error ?? t('common.error'))
  if (state.status !== 'connected') return t('common.connecting')
  if (!state.path) return t(state.kind === 'whirligig' ? 'settings.headsets.playInWhirligig' : 'settings.headsets.nothingOpen')
  if (ready === null) return t('settings.screen.loading')
  if (ready === 'error') return t('common.error')
  if (!ready) return t('settings.headsets.noScript')
  return state.playing ? t('settings.headsets.playing') : t('settings.headsets.paused')
}

export const followDot = (state: FollowState, ready: boolean | 'error' | null) => (state.status === 'error' || ready === 'error' ? 'danger' : state.status !== 'connected' || (state.path && !ready) ? 'warn' : '')
