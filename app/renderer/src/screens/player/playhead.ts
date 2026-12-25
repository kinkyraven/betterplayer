const MIN_MOVE_PX = 0.25

export function createPlayhead(el: Pick<HTMLElement, 'style' | 'checkVisibility'>) {
  let latest = 0
  let written = NaN
  let width = Infinity
  let hidden = false
  let gone = false

  const write = () => {
    written = latest
    el.style.setProperty('--p', latest.toFixed(5))
  }
  return {
    move(fraction: number) {
      latest = fraction
      if (gone || Math.abs(latest - written) * width < MIN_MOVE_PX) return
      if (hidden && !el.checkVisibility({ visibilityProperty: true })) gone = true
      else write()
    },
    resize(deviceWidth: number) {
      width = deviceWidth
      if (!gone) write()
    },
    setHidden(next: boolean) {
      hidden = next
      if (hidden) return
      gone = false
      write()
    },
  }
}
