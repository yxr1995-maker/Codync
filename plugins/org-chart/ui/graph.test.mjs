import assert from 'node:assert/strict'
import { createRequire } from 'node:module'
import { test } from 'node:test'

const require = createRequire(import.meta.url)
const graph = require('./graph.js')

test('filterAndDedupeBots excludes group/plain bots, dedupes by rev, and pins a single lead root', () => {
  const raw = [
    { id: 'worker-a', kind: 'bot', name: 'Worker A', createdAt: 20, rev: 1 },
    { id: 'grp-1', kind: 'group', name: 'All Hands', createdAt: 5, rev: 3 },
    { id: 'plain-1', kind: 'plain', name: 'Scratch', createdAt: 6, rev: 1 },
    { id: 'plain-flag', kind: 'bot', plain: true, name: 'Plain Flag', createdAt: 7, rev: 1 },
    { id: 'lead-1', kind: 'bot', lead: true, name: 'Chief', createdAt: 10, rev: 1 },
    { id: 'lead-1', kind: 'bot', lead: true, name: 'Chief Updated', createdAt: 10, rev: 4 },
    { id: 'lead-2', kind: 'bot', lead: true, name: 'Deputy', createdAt: 30, rev: 2 },
  ]

  const result = graph.filterAndDedupeBots(raw)
  assert.deepEqual(
    result.map((b) => [b.id, b.name, b.isLeadRoot]),
    [
      ['lead-1', 'Chief Updated', true],
      ['lead-2', 'Deputy', false],
      ['worker-a', 'Worker A', false],
    ],
  )
})

test('addHierarchyEdge prevents self-loops, duplicates, and directed cycles', () => {
  let edges = []
  assert.equal(graph.addHierarchyEdge(edges, 'a', 'a').reason, 'self-loop')

  const r1 = graph.addHierarchyEdge(edges, 'lead', 'b1')
  assert.equal(r1.ok, true)
  edges = r1.edges

  const r2 = graph.addHierarchyEdge(edges, 'b1', 'b2')
  assert.equal(r2.ok, true)
  edges = r2.edges

  assert.equal(graph.addHierarchyEdge(edges, 'lead', 'b1').reason, 'duplicate')
  assert.equal(graph.addHierarchyEdge(edges, 'b2', 'lead').reason, 'cycle')
  assert.equal(graph.addHierarchyEdge(edges, 'b1', 'lead').reason, 'cycle')

  const r3 = graph.addHierarchyEdge(edges, 'lead', 'b2')
  assert.equal(r3.ok, true)
})

test('addCollabEdge normalizes undirected pairs and rejects duplicates and self-loops', () => {
  let edges = []
  assert.equal(graph.addCollabEdge(edges, 'a', 'a').reason, 'self-loop')

  const r1 = graph.addCollabEdge(edges, 'b2', 'b1')
  assert.equal(r1.ok, true)
  edges = r1.edges

  assert.equal(graph.addCollabEdge(edges, 'b1', 'b2').reason, 'duplicate')
  assert.equal(edges[0].from, 'b1')
  assert.equal(edges[0].to, 'b2')

  const pruned = graph.removeEdge(edges, edges[0].id)
  assert.equal(pruned.length, 0)
})

test('mergeLayoutWithBots preserves saved positions, assigns defaults to new bots, and prunes stale edges', () => {
  const bots = [
    { id: 'lead', kind: 'bot', lead: true, name: 'Chief', createdAt: 1 },
    { id: 'b1', kind: 'bot', name: 'One', createdAt: 2 },
    { id: 'b2', kind: 'bot', name: 'Two', createdAt: 3 },
  ]
  const saved = {
    version: 1,
    positions: {
      b1: { x: 120, y: 340 },
      removed: { x: 999, y: 999 },
    },
    edges: [
      { id: 'h:lead->b1', type: 'hierarchy', from: 'lead', to: 'b1' },
      { id: 'h:b1->removed', type: 'hierarchy', from: 'b1', to: 'removed' },
    ],
    viewport: { x: 24, y: -12, zoom: 1.1 },
  }

  const merged = graph.mergeLayoutWithBots(bots, saved)
  assert.deepEqual(merged.positions.b1, { x: 120, y: 340 })
  assert.ok(merged.positions.lead.y < merged.positions.b2.y)
  assert.equal(merged.positions.removed, undefined)
  assert.equal(merged.edges.length, 1)
  assert.equal(merged.edges[0].to, 'b1')
  assert.deepEqual(merged.viewport, { x: 24, y: -12, zoom: 1.1 })
})
