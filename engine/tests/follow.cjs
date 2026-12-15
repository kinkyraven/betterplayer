const { test } = require('node:test')
const assert = require('node:assert/strict')
const { mkdtempSync, rmSync, writeFileSync } = require('node:fs')
const { createServer } = require('node:net')
const { createSocket } = require('node:dgram')
const { tmpdir } = require('node:os')
const { join } = require('node:path')
const { setTimeout: delay } = require('node:timers/promises')
const { Engine } = require(process.env.BP_TEST_ENGINE ?? '..')

async function until(condition) {
  const deadline = Date.now() + 3000
  while (!condition()) {
    assert.ok(Date.now() < deadline, 'timed out waiting for the engine')
    await delay(5)
  }
}

test('Whirligig resolves a quoted file and keeps its own clock across script changes', async () => {
  const engine = new Engine(64, 64, Array.from({ length: 3 }, () => new Uint8Array(64 * 64 * 4)))
  const dir = mkdtempSync(join(tmpdir(), 'bp-follow-'))
  const media = join(dir, 'Test clip.mp4')
  const server = createServer(socket => {
    socket.write(`C "${media}"\r\nP 12,5\r\n`)
  })
  try {
    const script = JSON.stringify({ actions: [{ at: 0, pos: 0 }, { at: 15000, pos: 100 }] })
    writeFileSync(join(dir, 'Test clip.funscript'), script)
    writeFileSync(join(dir, 'Test clip.slow.funscript'), script)
    await new Promise(resolve => server.listen(0, '127.0.0.1', resolve))
    engine.setRate(1.5)
    await until(() => engine.state().rate === 1.5)
    engine.follow('whirligig', '127.0.0.1', server.address().port)
    await until(() => engine.followState()?.status === 'connected')
    assert.equal(engine.state().rate, 1)
    await until(() => !engine.state().paused)
    assert.equal(engine.followState().path, media)
    assert.equal(engine.followState().timeMs, 12500)
    const info = await engine.loadScripts(engine.followState().path, { L0: 'slow' })
    assert.deepEqual(info.scripts.filter(s => s.selected).map(s => s.variant), ['slow'])
    await until(() => engine.state().timeMs >= 12500)
    engine.unload()
    assert.ok(engine.state().timeMs >= 12500, 'dropping the last script reset the headset clock')
    assert.deepEqual(engine.selectVariant('L0'), [])
    engine.unfollow()
    assert.equal(engine.state().rate, 1.5)
  } finally {
    engine.close()
    server.close()
    rmSync(dir, { recursive: true, force: true })
  }
})

test('an abandoned headset scan cannot install its scripts after stop', async () => {
  const engine = new Engine(64, 64, Array.from({ length: 3 }, () => new Uint8Array(64 * 64 * 4)))
  try {
    await assert.rejects(engine.loadScripts('Test clip.mp4', undefined, [], AbortSignal.abort()), { code: 'Cancelled' })
    assert.equal(engine.state().loaded, false)
    const controller = new AbortController()
    const pending = engine.loadScripts('Test clip.mp4', undefined, [], controller.signal)
    controller.abort()
    engine.unload()
    await assert.rejects(pending, { code: 'Cancelled' })
    assert.equal(engine.state().loaded, false)
  } finally {
    engine.close()
  }
})

test('a path change invalidates old scans and resets a sub-second clock difference before the next poll', async () => {
  const engine = new Engine(2, 2, Array.from({ length: 3 }, () => new Uint8Array(16)))
  const dir = mkdtempSync(join(tmpdir(), 'bp-handoff-'))
  let peer
  const server = createServer(socket => {
    peer = socket
    socket.write('C "A.mp4"\r\nP 0.8\r\n')
  })
  try {
    const media = join(dir, 'local.mp4')
    writeFileSync(join(dir, 'local.funscript'), JSON.stringify({ actions: [{ at: 0, pos: 0 }, { at: 1000, pos: 100 }] }))
    await new Promise(resolve => server.listen(0, '127.0.0.1', resolve))
    engine.follow('whirligig', '127.0.0.1', server.address().port)
    await until(() => engine.followState()?.playing)
    const first = engine.followState().fileId
    await engine.loadScripts(media, undefined, [], undefined, first)
    assert.ok(engine.state().timeMs >= 800)
    peer.write('C "B.mp4"\r\nP 0\r\n')
    await until(() => engine.followState()?.path === 'B.mp4' && engine.state().timeMs < 500)
    assert.equal(engine.state().loaded, false)
    await assert.rejects(engine.loadScripts(media, undefined, [], undefined, first), { code: 'Cancelled' })
    assert.deepEqual(engine.selectVariant('L0'), [])
  } finally {
    engine.close()
    server.close()
    rmSync(dir, { recursive: true, force: true })
  }
})

test('a delayed output drops the old script when files switch at the same timestamp', async () => {
  const engine = new Engine(2, 2, Array.from({ length: 3 }, () => new Uint8Array(16)))
  let peer
  const server = createServer(socket => {
    peer = socket
    socket.write('C "A.mp4"\r\nP 0\r\n')
  })
  const receiver = createSocket('udp4')
  let commands = 0
  receiver.on('message', message => { if (/\bL0\d{4}I/.test(message.toString())) commands++ })
  try {
    await new Promise(resolve => receiver.bind(0, '127.0.0.1', resolve))
    const id = engine.connect({ kind: 'udp', host: '127.0.0.1', port: receiver.address().port })
    engine.setOutputDelay(id, 1200)
    await until(() => engine.state().outputs[0]?.status === 'connected')
    await new Promise(resolve => server.listen(0, '127.0.0.1', resolve))
    engine.follow('whirligig', '127.0.0.1', server.address().port)
    await until(() => engine.followState()?.playing)
    const times = Float64Array.from({ length: 80 }, (_, i) => i * 100)
    engine.setDraft('L0', times, times.map((_, i) => i % 2))
    await until(() => commands > 12)
    peer.write('C "B.mp4"\r\nP ' + engine.state().timeMs / 1000 + '\r\n')
    await until(() => engine.followState().path === 'B.mp4')
    engine.unload()
    await delay(60)
    const afterSwitch = commands
    await delay(300)
    assert.equal(commands, afterSwitch, 'previous stroke was replayed from delay history')
  } finally {
    engine.close()
    receiver.close()
    server.close()
  }
})
