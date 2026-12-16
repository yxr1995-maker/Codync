import { readFileSync } from 'node:fs'
import assert from 'node:assert/strict'
import { describe, it } from 'node:test'
import {
  clampSlotGeometry,
  initialSlotGeometry,
  MAX_FLOATING_AND_PIP_WINDOWS,
  MAX_FULLSCREEN_OVERLAYS,
  popTopFloatingOrPipSlot,
  removeFloatingOrPipByPlugin,
  upsertFloatingOrPipSlot,
  type PluginFloatingWindowItem,
} from './plugin-floating-state.ts'

describe('plugin-floating-state', () => {
  it('enforces shared quota floating-window + pip <= 2 (FIFO eviction) and fullscreen <= 1', () => {
    assert.equal(MAX_FLOATING_AND_PIP_WINDOWS, 2)
    assert.equal(MAX_FULLSCREEN_OVERLAYS, 1)

    let list: PluginFloatingWindowItem[] = []
    list = upsertFloatingOrPipSlot(list, {
      slot: 'floating-window',
      pluginId: 'p1',
      entry: 'a.html',
      title: 'P1',
      openedAt: 1,
    })
    list = upsertFloatingOrPipSlot(list, {
      slot: 'pip',
      pluginId: 'p2',
      entry: 'b.html',
      title: 'P2',
      openedAt: 2,
    })
    assert.equal(list.length, 2)

    // Opening a 3rd window evicts the oldest (p1)
    list = upsertFloatingOrPipSlot(list, {
      slot: 'floating-window',
      pluginId: 'p3',
      entry: 'c.html',
      title: 'P3',
      openedAt: 3,
    })
    assert.equal(list.length, 2)
    assert.deepEqual(
      list.map((i) => i.pluginId),
      ['p2', 'p3'],
    )

    // Re-opening existing slot updates rather than consuming extra quota
    list = upsertFloatingOrPipSlot(list, {
      slot: 'pip',
      pluginId: 'p2',
      entry: 'b.html',
      title: 'P2 Updated',
      openedAt: 4,
    })
    assert.equal(list.length, 2)
    assert.equal(list[1]?.title, 'P2 Updated')

    // Esc pops topmost window
    const popped = popTopFloatingOrPipSlot(list)
    assert.equal(popped.closed?.pluginId, 'p2')
    assert.equal(popped.nextList.length, 1)

    // Remove by plugin
    assert.equal(removeFloatingOrPipByPlugin(popped.nextList, 'p3').length, 0)
  })

  it('clamps floating-window and pip geometry within viewport', () => {
    const vp = { width: 1200, height: 800 }
    const f = initialSlotGeometry('floating-window', vp)
    assert.ok(f.x >= 12 && f.y >= 60)
    assert.ok(f.x + f.width <= vp.width - 12)

    const pip = initialSlotGeometry('pip', vp)
    assert.equal(pip.width, 320)
    assert.equal(pip.height, 220)

    const clamped = clampSlotGeometry({ x: 9999, y: 9999, width: 9999, height: 9999 }, vp, 'pip')
    assert.ok(clamped.x >= 12 && clamped.y >= 12)
    assert.ok(clamped.x + clamped.width <= vp.width - 12)
    assert.ok(clamped.y + clamped.height <= vp.height - 12)
  })

  it('verifies PluginFloatingHost, PluginFullscreenOverlay, and CSS invariants', () => {
    const floatSrc = readFileSync(new URL('./PluginFloatingHost.tsx', import.meta.url), 'utf8')
    const fullSrc = readFileSync(new URL('./PluginFullscreenOverlay.tsx', import.meta.url), 'utf8')
    const cssSrc = readFileSync(new URL('./plugin-floating.css', import.meta.url), 'utf8')

    assert.match(floatSrc, /startsWindowGesture\(kind, event\.target\)/)
    assert.match(floatSrc, /begin\('move', event\)/)
    assert.match(floatSrc, /begin\('resize', event\)/)
    assert.match(floatSrc, /is-gesturing/)
    assert.match(floatSrc, /closesSideAskOnKey/)
    assert.match(floatSrc, /onEscape=\{onClose\}/)
    assert.match(fullSrc, /closesSideAskOnKey/)
    assert.match(fullSrc, /onEscape=\{onClose\}/)
    assert.match(cssSrc, /is-gesturing\s+\.plugin-floating-body\s*\{\s*pointer-events:\s*none/)
    assert.match(cssSrc, /-webkit-app-region:\s*no-drag/)
  })
})
