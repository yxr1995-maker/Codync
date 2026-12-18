(function (root, factory) {
  if (typeof module === 'object' && module.exports) {
    module.exports = factory()
  } else {
    root.OrgChartGraph = factory()
  }
})(typeof globalThis !== 'undefined' ? globalThis : this, function () {
  'use strict'

  var CARD_WIDTH = 228
  var CARD_HEIGHT = 104
  var ROOT_X = 460
  var ROOT_Y = 72
  var H_GAP = 56
  var V_GAP = 64

  function isExcludedBot(bot) {
    if (!bot || typeof bot !== 'object') return true
    if (typeof bot.id !== 'string' || !bot.id.trim()) return true
    if (bot.kind === 'group' || bot.kind === 'plain') return true
    if (bot.plain === true) return true
    return false
  }

  /**
   * Filters out group/plain bots, deduplicates by `id` (keeping highest `rev`),
   * and ensures at most ONE lead bot is marked `isLeadRoot: true` and pinned at index 0.
   */
  function filterAndDedupeBots(rawBots) {
    var list = Array.isArray(rawBots) ? rawBots : []
    var byId = new Map()
    for (var i = 0; i < list.length; i++) {
      var bot = list[i]
      if (isExcludedBot(bot)) continue
      var id = bot.id.trim()
      var prev = byId.get(id)
      var rev = typeof bot.rev === 'number' ? bot.rev : 0
      var prevRev = prev && typeof prev.rev === 'number' ? prev.rev : -1
      if (!prev || rev >= prevRev) {
        byId.set(id, Object.assign({}, bot, { id: id }))
      }
    }

    var deduped = Array.from(byId.values())
    deduped.sort(function (a, b) {
      var aLead = a.lead === true ? 1 : 0
      var bLead = b.lead === true ? 1 : 0
      if (aLead !== bLead) return bLead - aLead
      var aCreated = typeof a.createdAt === 'number' ? a.createdAt : 0
      var bCreated = typeof b.createdAt === 'number' ? b.createdAt : 0
      if (aCreated !== bCreated) return aCreated - bCreated
      var aName = String(a.name || a.id)
      var bName = String(b.name || b.id)
      if (aName !== bName) return aName.localeCompare(bName)
      return a.id.localeCompare(b.id)
    })

    var assignedLead = false
    return deduped.map(function (bot) {
      var isLeadRoot = false
      if (bot.lead === true && !assignedLead) {
        isLeadRoot = true
        assignedLead = true
      }
      return Object.assign({}, bot, { isLeadRoot: isLeadRoot })
    })
  }

  function wouldCreateHierarchyCycle(edges, fromId, toId) {
    if (!fromId || !toId) return true
    if (fromId === toId) return true

    var list = Array.isArray(edges) ? edges : []
    var adj = new Map()
    for (var i = 0; i < list.length; i++) {
      var e = list[i]
      if (!e || e.type !== 'hierarchy') continue
      if (!adj.has(e.from)) adj.set(e.from, [])
      adj.get(e.from).push(e.to)
    }

    // If `toId` can reach `fromId` via existing hierarchy edges, adding `fromId -> toId` creates a cycle.
    var visited = new Set([toId])
    var stack = [toId]
    while (stack.length > 0) {
      var cur = stack.pop()
      if (cur === fromId) return true
      var nexts = adj.get(cur) || []
      for (var j = 0; j < nexts.length; j++) {
        var next = nexts[j]
        if (!visited.has(next)) {
          visited.add(next)
          stack.push(next)
        }
      }
    }
    return false
  }

  function addHierarchyEdge(edges, fromId, toId) {
    var list = Array.isArray(edges) ? edges.slice() : []
    if (!fromId || !toId) {
      return { ok: false, reason: 'invalid', message: 'Both source and target bots are required.' }
    }
    if (fromId === toId) {
      return { ok: false, reason: 'self-loop', message: 'A bot cannot report to itself.' }
    }
    for (var i = 0; i < list.length; i++) {
      var e = list[i]
      if (e && e.type === 'hierarchy' && e.from === fromId && e.to === toId) {
        return { ok: false, reason: 'duplicate', message: 'Hierarchy link already exists.' }
      }
    }
    if (wouldCreateHierarchyCycle(list, fromId, toId)) {
      return { ok: false, reason: 'cycle', message: 'Rejected: hierarchy links cannot form a cycle.' }
    }
    list.push({
      id: 'h:' + fromId + '->' + toId,
      type: 'hierarchy',
      from: fromId,
      to: toId,
    })
    return { ok: true, edges: list }
  }

  function addCollabEdge(edges, aId, bId) {
    var list = Array.isArray(edges) ? edges.slice() : []
    if (!aId || !bId) {
      return { ok: false, reason: 'invalid', message: 'Both bots are required.' }
    }
    if (aId === bId) {
      return { ok: false, reason: 'self-loop', message: 'A bot cannot collaborate with itself.' }
    }
    var pair = aId < bId ? [aId, bId] : [bId, aId]
    for (var i = 0; i < list.length; i++) {
      var e = list[i]
      if (
        e &&
        e.type === 'collab' &&
        ((e.from === pair[0] && e.to === pair[1]) || (e.from === pair[1] && e.to === pair[0]))
      ) {
        return { ok: false, reason: 'duplicate', message: 'Collaboration link already exists.' }
      }
    }
    list.push({
      id: 'c:' + pair[0] + '<->' + pair[1],
      type: 'collab',
      from: pair[0],
      to: pair[1],
    })
    return { ok: true, edges: list }
  }

  function removeEdge(edges, edgeId) {
    var list = Array.isArray(edges) ? edges : []
    return list.filter(function (e) {
      return e && e.id !== edgeId
    })
  }

  function computeDefaultPositions(bots) {
    var list = Array.isArray(bots) ? bots : []
    var positions = {}
    if (list.length === 0) return positions

    var hasLeadRoot = Boolean(list[0] && list[0].isLeadRoot)
    var centerX = ROOT_X + CARD_WIDTH / 2

    if (hasLeadRoot) {
      positions[list[0].id] = { x: ROOT_X, y: ROOT_Y }
      var rest = list.slice(1)
      var cols = Math.min(4, Math.max(1, rest.length))
      for (var i = 0; i < rest.length; i++) {
        var row = Math.floor(i / cols)
        var col = i % cols
        var rowCount = Math.min(cols, rest.length - row * cols)
        var totalWidth = rowCount * CARD_WIDTH + Math.max(0, rowCount - 1) * H_GAP
        var startX = Math.round(centerX - totalWidth / 2)
        positions[rest[i].id] = {
          x: startX + col * (CARD_WIDTH + H_GAP),
          y: ROOT_Y + CARD_HEIGHT + 92 + row * (CARD_HEIGHT + V_GAP),
        }
      }
      return positions
    }

    var gridCols = Math.min(4, Math.max(1, list.length))
    for (var j = 0; j < list.length; j++) {
      var r = Math.floor(j / gridCols)
      var c = j % gridCols
      var count = Math.min(gridCols, list.length - r * gridCols)
      var rowWidth = count * CARD_WIDTH + Math.max(0, count - 1) * H_GAP
      var sx = Math.round(centerX - rowWidth / 2)
      positions[list[j].id] = {
        x: sx + c * (CARD_WIDTH + H_GAP),
        y: ROOT_Y + r * (CARD_HEIGHT + V_GAP),
      }
    }
    return positions
  }

  function normalizeViewport(vp) {
    if (!vp || typeof vp !== 'object') return { x: 0, y: 0, zoom: 1 }
    var x = typeof vp.x === 'number' && isFinite(vp.x) ? Math.round(vp.x) : 0
    var y = typeof vp.y === 'number' && isFinite(vp.y) ? Math.round(vp.y) : 0
    var zoom = typeof vp.zoom === 'number' && isFinite(vp.zoom) ? Math.min(2.2, Math.max(0.35, vp.zoom)) : 1
    return { x: x, y: y, zoom: Number(zoom.toFixed(3)) }
  }

  function normalizeLayout(raw) {
    if (!raw || typeof raw !== 'object') {
      return { version: 1, positions: {}, edges: [], viewport: { x: 0, y: 0, zoom: 1 } }
    }
    var positions = {}
    if (raw.positions && typeof raw.positions === 'object') {
      var keys = Object.keys(raw.positions)
      for (var i = 0; i < keys.length; i++) {
        var id = keys[i]
        var p = raw.positions[id]
        if (p && typeof p.x === 'number' && typeof p.y === 'number' && isFinite(p.x) && isFinite(p.y)) {
          positions[id] = { x: Math.round(p.x), y: Math.round(p.y) }
        }
      }
    }

    var edges = []
    var rawEdges = Array.isArray(raw.edges) ? raw.edges : []
    for (var j = 0; j < rawEdges.length; j++) {
      var e = rawEdges[j]
      if (!e || typeof e !== 'object') continue
      if (e.type === 'hierarchy') {
        var resH = addHierarchyEdge(edges, e.from, e.to)
        if (resH.ok) edges = resH.edges
      } else if (e.type === 'collab') {
        var resC = addCollabEdge(edges, e.from, e.to)
        if (resC.ok) edges = resC.edges
      }
    }

    return {
      version: 1,
      positions: positions,
      edges: edges,
      viewport: normalizeViewport(raw.viewport),
    }
  }

  function mergeLayoutWithBots(bots, savedLayout, options) {
    var cleanBots = filterAndDedupeBots(bots)
    var botIds = new Set(cleanBots.map(function (b) { return b.id }))
    var normalized = normalizeLayout(savedLayout)
    var defaults = computeDefaultPositions(cleanBots)
    var reset = Boolean(options && options.reset)

    var positions = {}
    for (var i = 0; i < cleanBots.length; i++) {
      var bot = cleanBots[i]
      var savedPos = !reset ? normalized.positions[bot.id] : null
      positions[bot.id] = savedPos ? { x: savedPos.x, y: savedPos.y } : defaults[bot.id]
    }

    var edges = normalized.edges.filter(function (e) {
      return botIds.has(e.from) && botIds.has(e.to)
    })

    return {
      version: 1,
      positions: positions,
      edges: edges,
      viewport: normalized.viewport,
    }
  }

  return {
    CARD_WIDTH: CARD_WIDTH,
    CARD_HEIGHT: CARD_HEIGHT,
    filterAndDedupeBots: filterAndDedupeBots,
    wouldCreateHierarchyCycle: wouldCreateHierarchyCycle,
    addHierarchyEdge: addHierarchyEdge,
    addCollabEdge: addCollabEdge,
    removeEdge: removeEdge,
    computeDefaultPositions: computeDefaultPositions,
    normalizeLayout: normalizeLayout,
    mergeLayoutWithBots: mergeLayoutWithBots,
  }
})
