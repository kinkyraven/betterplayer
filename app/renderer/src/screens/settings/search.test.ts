import { expect, it } from 'vitest'
import { searchSettings } from './search'

it.each(['top', 'bottom'])('finds the L0 %s shortcut directly', (end) => {
  expect(searchSettings(`L0 ${end}`)[0]).toMatchObject({ page: 'shortcuts', label: `L0 to ${end}` })
})

it.each(['vibration', 'Lovense', 'vibrator', 'Bluetooth'])('finds the device controls for %s', (query) => {
  expect(searchSettings(query)[0]).toMatchObject({ page: 'devices', label: 'Manage devices' })
})

it('finds both the speed limit and device mapping for stroke speed', () => {
  expect(searchSettings('stroke speed')).toEqual(expect.arrayContaining([
    expect.objectContaining({ page: 'axes', label: 'Speed limit' }),
    expect.objectContaining({ page: 'devices', label: 'Manage devices' }),
  ]))
})

it('finds the global switch for stop auto-tagging', () => {
  expect(searchSettings('stop auto-tagging')[0]).toMatchObject({ page: 'tagging', label: 'Auto tagging' })
})

it.each(['block tags', 'manage tags'])('finds the tag manager for %s', (query) => {
  expect(searchSettings(query)[0]).toMatchObject({ page: 'tagging', label: 'Manage tags' })
})

it.each([
  ['Scripts only', 'Videos without a script'],
  ['Turn off AI', 'Videos without a script'],
  ['PMV', 'Music videos'],
  ['Cock hero', 'Music videos'],
])('finds %s on AI tracking', (query, label) => {
  expect(searchSettings(query)).toContainEqual(expect.objectContaining({ page: 'tracking', label, advanced: false }))
})
