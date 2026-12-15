const { test } = require('node:test')
const assert = require('node:assert/strict')
const { createSocket } = require('node:dgram')
const { setTimeout: delay } = require('node:timers/promises')
const { Engine } = require(process.env.BP_TEST_ENGINE ?? '..')

async function until(condition) {
  const deadline = Date.now() + 4500
  while (!condition()) {
    assert.ok(Date.now() < deadline, 'Timed out waiting for ' + condition)
    await delay(10)
  }
}

test('idle endpoint moves use the device range and respect Hold and Stop', async () => {
  const receiver = createSocket('udp4')
  const positions = []
  receiver.on('message', message => {
    const stroke = message.toString().match(/\bL0(\d{4})I/)
    if (stroke) positions.push(Number(stroke[1]))
  })
  const engine = new Engine(2, 2, Array.from({ length: 3 }, () => new Uint8Array(16)))
  try {
    assert.equal(engine.parkStroke(true), false)
    await new Promise(resolve => receiver.bind(0, '127.0.0.1', resolve))
    const id = engine.connect({ kind: 'udp', host: '127.0.0.1', port: receiver.address().port })
    const clamp = { min: 0.2, max: 0.8, enabled: false }
    engine.setOutputClamp(id, 'L0', clamp)
    await until(() => engine.state().outputs[0]?.status === 'connected')
    assert.equal(engine.parkStroke(true), false)
    engine.setOutputClamp(id, 'L0', { ...clamp, enabled: true })
    assert.equal(engine.parkStroke(true), true)
    await until(() => positions.at(-1) === 7999)
    assert.ok(positions.some(v => v > 5500 && v < 7500), 'the ramp starts after the connect glide')
    positions.length = 0
    assert.equal(engine.parkStroke(false), true)
    await until(() => positions.at(-1) === 2000)
    assert.ok(positions.some(v => v > 3000 && v < 7000))
    assert.ok(positions.every(v => v >= 2000 && v <= 7999))
    engine.setDraft('L0', Float64Array.of(0, 10000), Float64Array.of(0.5, 0.5))
    await delay(100)
    assert.equal(positions.at(-1), 2000)
    engine.play(true)
    await until(() => positions.at(-1) > 4500)
    engine.holdSensation(true)
    assert.equal(engine.parkStroke(true), false)
    engine.holdSensation(false)
    assert.equal(engine.parkStroke(true), false)
    await delay(550)
    assert.equal(engine.parkStroke(true), true)
    await until(() => positions.at(-1) > 7000)
    assert.equal(engine.stopSensation(1), true)
    engine.resetSensation()
    await until(() => Math.abs(positions.at(-1) - 5000) < 50)
    assert.equal(engine.parkStroke(true), true)
    engine.haltSensation()
    assert.equal(engine.parkStroke(false), false)
  } finally {
    engine.close()
    receiver.close()
  }
})

test('parking only drives existing stroke outputs and Hold interrupts the timed command', async () => {
  const engine = new Engine(2, 2, Array.from({ length: 3 }, () => new Uint8Array(16)))
  const sockets = []
  async function connect(profile, axis) {
    const receiver = createSocket('udp4')
    sockets.push(receiver)
    const sent = []
    const command = new RegExp('\\b' + axis + '(\\d{4})I(\\d+)')
    receiver.on('message', message => {
      const match = message.toString().match(command)
      if (match) sent.push({ value: Number(match[1]), duration: Number(match[2]) })
    })
    await new Promise(resolve => receiver.bind(0, '127.0.0.1', resolve))
    const id = engine.connect({ kind: 'udp', host: '127.0.0.1', port: receiver.address().port, profile })
    await until(() => engine.state().outputs.find(o => o.id === id)?.status === 'connected')
    return { id, sent }
  }
  try {
    const { id, sent: stroke } = await connect('stroker', 'L0')
    const { sent: volume } = await connect('restim', 'V0')
    engine.setEstim({ ...engine.estim(), volumeFloor: 0.75, volumeMax: 0.85, volumeBoost: { enabled: true, axis: 'L0', amount: 0.2 } })
    engine.setLive('EA', 0.8)
    engine.setLive('EV', 0.5)
    await until(() => volume.at(-1)?.value === 7999)
    assert.equal(engine.parkStroke(true), true)
    await until(() => stroke.at(-1)?.value === 9999)
    assert.equal(volume.at(-1)?.value, 7999)
    const { id: lateId, sent: late } = await connect('stroker', 'L0')
    await delay(100)
    assert.deepEqual(late, [])
    const count = stroke.length
    engine.holdSensation(true)
    await until(() => stroke.length > count)
    assert.deepEqual(stroke.at(-1), { value: 9999, duration: 1 })
    assert.deepEqual(late, [])
    engine.holdSensation(false)
    await delay(550)
    assert.deepEqual(late, [])
    assert.equal(engine.disconnect(lateId), true)
    assert.equal(engine.parkStroke(true), true)
    const { sent: replacement } = await connect('stroker', 'L0')
    assert.equal(engine.disconnect(id), true)
    await delay(1600)
    assert.deepEqual(replacement, [])
    assert.equal(engine.parkStroke(false), true)
    await until(() => replacement.at(-1)?.value === 0)
    assert.deepEqual(replacement[0], { value: 5000, duration: 1500 })
  } finally {
    engine.close()
    for (const socket of sockets) socket.close()
  }
})
