(function () {
  'use strict'

  var graph = window.OrgChartGraph
  var LAYOUT_KEY = 'layout.v1'
  var SAVE_DEBOUNCE_MS = 320
  var AVATAR_PALETTE = ['#d97706', '#0f766e', '#2563eb', '#9333ea', '#e11d48', '#4f46e5', '#059669']

  var els = {
    viewport: document.getElementById('viewport'),
    world: document.getElementById('world'),
    edgesLayer: document.getElementById('edges-layer'),
    edgePreview: document.getElementById('edge-preview'),
    nodesLayer: document.getElementById('nodes-layer'),
    emptyState: document.getElementById('empty-state'),
    summaryPill: document.getElementById('summary-pill'),
    zoomLabel: document.getElementById('zoom-label'),
    edgeChip: document.getElementById('edge-chip'),
    edgeChipLabel: document.getElementById('edge-chip-label'),
    btnDeleteEdge: document.getElementById('btn-delete-edge'),
    btnFit: document.getElementById('btn-fit'),
    btnResetLayout: document.getElementById('btn-reset-layout'),
    btnZoomIn: document.getElementById('btn-zoom-in'),
    btnZoomOut: document.getElementById('btn-zoom-out'),
    statusToast: document.getElementById('status-toast'),
    drawer: document.getElementById('drawer'),
    drawerAvatar: document.getElementById('drawer-avatar'),
    drawerName: document.getElementById('drawer-name'),
    drawerLeadBadge: document.getElementById('drawer-lead-badge'),
    drawerMeta: document.getElementById('drawer-meta'),
    drawerStatusPill: document.getElementById('drawer-status-pill'),
    drawerActivity: document.getElementById('drawer-activity'),
    drawerDescription: document.getElementById('drawer-description'),
    drawerLinks: document.getElementById('drawer-links'),
    drawerRoutines: document.getElementById('drawer-routines'),
    btnOpenChat: document.getElementById('btn-open-chat'),
    btnCloseDrawer: document.getElementById('btn-close-drawer'),
  }

  var state = {
    bots: [],
    layout: { version: 1, positions: {}, edges: [], viewport: { x: 0, y: 0, zoom: 1 } },
    selectedBotId: null,
    selectedEdgeId: null,
    routinesByBot: new Map(),
    routinesLoading: false,
    dirty: false,
    saveTimer: null,
    toastTimer: null,
    drag: null,
    unwatchBots: null,
    unwatchTheme: null,
  }

  function avatarColor(bot) {
    if (bot.avatarColor && typeof bot.avatarColor === 'string') return bot.avatarColor
    var hash = 0
    for (var i = 0; i < bot.id.length; i++) {
      hash = (hash * 31 + bot.id.charCodeAt(i)) | 0
    }
    return AVATAR_PALETTE[Math.abs(hash) % AVATAR_PALETTE.length]
  }

  function initialLetter(bot) {
    var src = (bot.name || bot.id || 'B').trim()
    return src ? src.charAt(0).toUpperCase() : 'B'
  }

  function statusClass(status) {
    var s = String(status || 'idle').toLowerCase()
    if (s === 'working' || s === 'running' || s === 'active') return 'working'
    if (s === 'waiting' || s === 'attention') return 'waiting'
    return ''
  }

  function showToast(msg, notifyHost) {
    els.statusToast.textContent = msg
    els.statusToast.classList.remove('hidden')
    if (state.toastTimer) clearTimeout(state.toastTimer)
    state.toastTimer = setTimeout(function () {
      els.statusToast.classList.add('hidden')
    }, 3200)
    if (notifyHost && window.codync && window.codync.ui) {
      void window.codync.ui.notify(msg).catch(function () {})
    }
  }

  function saveLayoutNow() {
    if (!window.codync || !window.codync.storage) return Promise.resolve()
    state.dirty = false
    if (state.saveTimer) {
      clearTimeout(state.saveTimer)
      state.saveTimer = null
    }
    return window.codync.storage.set(LAYOUT_KEY, state.layout).catch(function (err) {
      showToast('Failed to save layout: ' + (err && err.message ? err.message : 'unknown error'))
    })
  }

  function scheduleSaveLayout() {
    state.dirty = true
    if (state.saveTimer) clearTimeout(state.saveTimer)
    state.saveTimer = setTimeout(function () {
      void saveLayoutNow()
    }, SAVE_DEBOUNCE_MS)
  }

  function applyViewport() {
    var vp = state.layout.viewport
    els.world.style.transform = 'translate(' + vp.x + 'px, ' + vp.y + 'px) scale(' + vp.zoom + ')'
    els.zoomLabel.textContent = Math.round(vp.zoom * 100) + '%'
    els.viewport.style.backgroundPosition = vp.x + 'px ' + vp.y + 'px'
    var gridSize = Math.max(10, Math.round(22 * vp.zoom))
    els.viewport.style.backgroundSize = gridSize + 'px ' + gridSize + 'px'
  }

  function screenToWorld(clientX, clientY) {
    var rect = els.viewport.getBoundingClientRect()
    var vp = state.layout.viewport
    return {
      x: (clientX - rect.left - vp.x) / vp.zoom,
      y: (clientY - rect.top - vp.y) / vp.zoom,
    }
  }

  function fitToView() {
    if (state.bots.length === 0) {
      state.layout.viewport = { x: 0, y: 0, zoom: 1 }
      applyViewport()
      return
    }
    var minX = Infinity
    var minY = Infinity
    var maxX = -Infinity
    var maxY = -Infinity
    for (var i = 0; i < state.bots.length; i++) {
      var p = state.layout.positions[state.bots[i].id]
      if (!p) continue
      if (p.x < minX) minX = p.x
      if (p.y < minY) minY = p.y
      if (p.x + graph.CARD_WIDTH > maxX) maxX = p.x + graph.CARD_WIDTH
      if (p.y + graph.CARD_HEIGHT > maxY) maxY = p.y + graph.CARD_HEIGHT
    }
    if (!isFinite(minX)) return
    var rect = els.viewport.getBoundingClientRect()
    var padX = 80
    var padTop = 92
    var padBottom = 56
    var contentW = Math.max(1, maxX - minX)
    var contentH = Math.max(1, maxY - minY)
    var availW = Math.max(240, rect.width - padX * 2)
    var availH = Math.max(200, rect.height - padTop - padBottom)
    var zoom = Math.min(1.15, Math.max(0.45, Math.min(availW / contentW, availH / contentH)))
    var cx = (minX + maxX) / 2
    var cy = (minY + maxY) / 2
    state.layout.viewport = {
      x: Math.round(rect.width / 2 - cx * zoom),
      y: Math.round((rect.height + padTop - padBottom) / 2 - cy * zoom),
      zoom: Number(zoom.toFixed(3)),
    }
    applyViewport()
  }

  function setZoom(nextZoom, anchorClientX, anchorClientY) {
    var clamped = Math.min(2.2, Math.max(0.35, Number(nextZoom.toFixed(3))))
    var rect = els.viewport.getBoundingClientRect()
    var ax = typeof anchorClientX === 'number' ? anchorClientX - rect.left : rect.width / 2
    var ay = typeof anchorClientY === 'number' ? anchorClientY - rect.top : rect.height / 2
    var vp = state.layout.viewport
    var worldX = (ax - vp.x) / vp.zoom
    var worldY = (ay - vp.y) / vp.zoom
    state.layout.viewport = {
      x: Math.round(ax - worldX * clamped),
      y: Math.round(ay - worldY * clamped),
      zoom: clamped,
    }
    applyViewport()
    scheduleSaveLayout()
  }

  function hierarchyCurvePath(fromPos, toPos) {
    var x1 = fromPos.x + graph.CARD_WIDTH / 2
    var y1 = fromPos.y + graph.CARD_HEIGHT
    var x2 = toPos.x + graph.CARD_WIDTH / 2
    var y2 = toPos.y
    var dy = Math.max(42, Math.abs(y2 - y1) * 0.5)
    return 'M ' + x1 + ' ' + y1 + ' C ' + x1 + ' ' + (y1 + dy) + ', ' + x2 + ' ' + (y2 - dy) + ', ' + x2 + ' ' + y2
  }

  function collabCurvePath(fromPos, toPos) {
    var leftToRight = fromPos.x <= toPos.x
    var x1 = leftToRight ? fromPos.x + graph.CARD_WIDTH : fromPos.x
    var y1 = fromPos.y + graph.CARD_HEIGHT / 2
    var x2 = leftToRight ? toPos.x : toPos.x + graph.CARD_WIDTH
    var y2 = toPos.y + graph.CARD_HEIGHT / 2
    var dx = Math.max(46, Math.abs(x2 - x1) * 0.45)
    var c1x = leftToRight ? x1 + dx : x1 - dx
    var c2x = leftToRight ? x2 - dx : x2 + dx
    return 'M ' + x1 + ' ' + y1 + ' C ' + c1x + ' ' + y1 + ', ' + c2x + ' ' + y2 + ', ' + x2 + ' ' + y2
  }

  function renderEdges() {
    while (els.edgesLayer.firstChild) {
      els.edgesLayer.removeChild(els.edgesLayer.firstChild)
    }
    var positions = state.layout.positions
    var edges = state.layout.edges
    for (var i = 0; i < edges.length; i++) {
      var edge = edges[i]
      var fromPos = positions[edge.from]
      var toPos = positions[edge.to]
      if (!fromPos || !toPos) continue

      var d = edge.type === 'hierarchy' ? hierarchyCurvePath(fromPos, toPos) : collabCurvePath(fromPos, toPos)
      var isSelected = edge.id === state.selectedEdgeId

      var hit = document.createElementNS('http://www.w3.org/2000/svg', 'path')
      hit.setAttribute('d', d)
      hit.setAttribute('class', 'edge-hit')
      hit.dataset.edgeId = edge.id
      hit.addEventListener('click', (function (edgeObj) {
        return function (ev) {
          ev.stopPropagation()
          state.selectedEdgeId = edgeObj.id
          state.selectedBotId = null
          render()
        }
      })(edge))

      var vis = document.createElementNS('http://www.w3.org/2000/svg', 'path')
      vis.setAttribute('d', d)
      if (edge.type === 'hierarchy') {
        vis.setAttribute('class', 'edge-path-hierarchy' + (isSelected ? ' selected' : ''))
        vis.setAttribute('marker-end', isSelected ? 'url(#hierarchy-arrow-selected)' : 'url(#hierarchy-arrow)')
      } else {
        vis.setAttribute('class', 'edge-path-collab' + (isSelected ? ' selected' : ''))
      }

      els.edgesLayer.appendChild(hit)
      els.edgesLayer.appendChild(vis)
    }

    var selectedEdge = state.layout.edges.find(function (e) {
      return e.id === state.selectedEdgeId
    })
    if (selectedEdge) {
      var fromBot = state.bots.find(function (b) { return b.id === selectedEdge.from })
      var toBot = state.bots.find(function (b) { return b.id === selectedEdge.to })
      var connector = selectedEdge.type === 'hierarchy' ? ' → ' : ' ↔ '
      els.edgeChipLabel.textContent = (fromBot ? fromBot.name : selectedEdge.from) + connector + (toBot ? toBot.name : selectedEdge.to)
      els.edgeChip.classList.remove('hidden')
    } else {
      els.edgeChip.classList.add('hidden')
    }
  }

  function countRelations(botId) {
    var count = 0
    var edges = state.layout.edges
    for (var i = 0; i < edges.length; i++) {
      if (edges[i].from === botId || edges[i].to === botId) count++
    }
    return count
  }

  function renderNodes() {
    while (els.nodesLayer.firstChild) {
      els.nodesLayer.removeChild(els.nodesLayer.firstChild)
    }

    for (var i = 0; i < state.bots.length; i++) {
      var bot = state.bots[i]
      var pos = state.layout.positions[bot.id] || { x: 0, y: 0 }
      var card = document.createElement('div')
      card.className = 'bot-card'
      if (bot.isLeadRoot) card.classList.add('lead-root')
      if (bot.id === state.selectedBotId) card.classList.add('selected')
      card.dataset.botId = bot.id
      card.dataset.leadRoot = bot.isLeadRoot ? 'true' : 'false'
      card.style.left = pos.x + 'px'
      card.style.top = pos.y + 'px'

      var top = document.createElement('div')
      top.className = 'card-top'

      var avatar = document.createElement('div')
      avatar.className = 'card-avatar'
      avatar.style.background = avatarColor(bot)
      avatar.textContent = initialLetter(bot)

      var ident = document.createElement('div')
      ident.className = 'card-identity'

      var nameRow = document.createElement('div')
      nameRow.className = 'card-name-row'

      var nameEl = document.createElement('div')
      nameEl.className = 'card-name'
      nameEl.textContent = bot.name || bot.id
      nameRow.appendChild(nameEl)

      if (bot.isLeadRoot) {
        var badge = document.createElement('span')
        badge.className = 'lead-badge'
        badge.textContent = 'LEAD'
        nameRow.appendChild(badge)
      }

      var sub = document.createElement('div')
      sub.className = 'card-sub'
      sub.textContent = [bot.backend, bot.model].filter(Boolean).join(' · ') || 'Agent'

      ident.appendChild(nameRow)
      ident.appendChild(sub)
      top.appendChild(avatar)
      top.appendChild(ident)

      var bottom = document.createElement('div')
      bottom.className = 'card-bottom'

      var statusEl = document.createElement('span')
      var cls = statusClass(bot.status)
      statusEl.className = 'status-pill' + (cls ? ' ' + cls : '')
      statusEl.textContent = bot.status || 'idle'

      var relCount = countRelations(bot.id)
      var relEl = document.createElement('span')
      relEl.className = 'card-relations-count'
      relEl.textContent = relCount > 0 ? relCount + (relCount === 1 ? ' link' : ' links') : ''

      bottom.appendChild(statusEl)
      bottom.appendChild(relEl)

      var handleHierarchy = document.createElement('div')
      handleHierarchy.className = 'card-handle card-handle-hierarchy'
      handleHierarchy.title = 'Drag to assign a reporting bot'
      handleHierarchy.textContent = '↓'
      handleHierarchy.addEventListener('pointerdown', (function (sourceBot) {
        return function (ev) {
          ev.stopPropagation()
          startEdgeDrag(ev, sourceBot.id, 'hierarchy')
        }
      })(bot))

      var handleCollab = document.createElement('div')
      handleCollab.className = 'card-handle card-handle-collab'
      handleCollab.title = 'Drag to connect a collaborator'
      handleCollab.textContent = '↔'
      handleCollab.addEventListener('pointerdown', (function (sourceBot) {
        return function (ev) {
          ev.stopPropagation()
          startEdgeDrag(ev, sourceBot.id, 'collab')
        }
      })(bot))

      card.appendChild(top)
      card.appendChild(bottom)
      card.appendChild(handleHierarchy)
      card.appendChild(handleCollab)

      card.addEventListener('pointerdown', (function (targetBot, cardEl) {
        return function (ev) {
          if (ev.button !== 0) return
          ev.stopPropagation()
          startCardDrag(ev, targetBot.id, cardEl)
        }
      })(bot, card))

      els.nodesLayer.appendChild(card)
    }
  }

  function renderDrawer() {
    var bot = state.bots.find(function (b) { return b.id === state.selectedBotId })
    if (!bot) {
      els.drawer.classList.add('hidden')
      return
    }
    els.drawer.classList.remove('hidden')
    els.drawerAvatar.style.background = avatarColor(bot)
    els.drawerAvatar.textContent = initialLetter(bot)
    els.drawerName.textContent = bot.name || bot.id
    els.drawerLeadBadge.classList.toggle('hidden', !bot.isLeadRoot)
    els.drawerMeta.textContent = [bot.backend, bot.model].filter(Boolean).join(' · ') || bot.id

    var cls = statusClass(bot.status)
    els.drawerStatusPill.className = 'status-pill' + (cls ? ' ' + cls : '')
    els.drawerStatusPill.textContent = bot.status || 'idle'
    els.drawerActivity.textContent = bot.activity || ''
    els.drawerDescription.textContent = bot.description || 'No description provided.'

    // Render topology links
    while (els.drawerLinks.firstChild) els.drawerLinks.removeChild(els.drawerLinks.firstChild)
    var related = state.layout.edges.filter(function (e) {
      return e.from === bot.id || e.to === bot.id
    })
    if (related.length === 0) {
      var noneLinks = document.createElement('div')
      noneLinks.className = 'drawer-empty'
      noneLinks.textContent = 'No hierarchy or collaboration links yet.'
      els.drawerLinks.appendChild(noneLinks)
    } else {
      for (var i = 0; i < related.length; i++) {
        var edge = related[i]
        var otherId = edge.from === bot.id ? edge.to : edge.from
        var other = state.bots.find(function (b) { return b.id === otherId })
        var otherName = other ? other.name : otherId
        var labelText =
          edge.type === 'collab'
            ? 'Collaborates with ' + otherName
            : edge.from === bot.id
              ? 'Manages ' + otherName
              : 'Reports to ' + otherName

        var item = document.createElement('div')
        item.className = 'link-item'
        var span = document.createElement('span')
        span.textContent = labelText
        var rm = document.createElement('button')
        rm.type = 'button'
        rm.className = 'link-remove'
        rm.title = 'Remove link'
        rm.textContent = '×'
        rm.addEventListener('click', (function (edgeId) {
          return function () {
            state.layout.edges = graph.removeEdge(state.layout.edges, edgeId)
            if (state.selectedEdgeId === edgeId) state.selectedEdgeId = null
            render()
            scheduleSaveLayout()
          }
        })(edge.id))
        item.appendChild(span)
        item.appendChild(rm)
        els.drawerLinks.appendChild(item)
      }
    }

    // Render routines
    while (els.drawerRoutines.firstChild) els.drawerRoutines.removeChild(els.drawerRoutines.firstChild)
    if (state.routinesLoading && !state.routinesByBot.has(bot.id)) {
      var loading = document.createElement('div')
      loading.className = 'drawer-empty'
      loading.textContent = 'Loading routines…'
      els.drawerRoutines.appendChild(loading)
    } else {
      var routines = state.routinesByBot.get(bot.id) || []
      if (routines.length === 0) {
        var noneR = document.createElement('div')
        noneR.className = 'drawer-empty'
        noneR.textContent = 'No scheduled routines for this bot.'
        els.drawerRoutines.appendChild(noneR)
      } else {
        for (var r = 0; r < routines.length; r++) {
          var routine = routines[r]
          var rCard = document.createElement('div')
          rCard.className = 'routine-item'
          var rTop = document.createElement('div')
          rTop.className = 'routine-top'
          var rName = document.createElement('span')
          rName.className = 'routine-name'
          rName.textContent = routine.name || 'Untitled routine'
          var rState = document.createElement('span')
          rState.className = 'routine-state'
          rState.textContent = routine.enabled ? 'Enabled' : 'Paused'
          rTop.appendChild(rName)
          rTop.appendChild(rState)
          rCard.appendChild(rTop)

          var trigText = Array.isArray(routine.triggerDescriptions) && routine.triggerDescriptions.length > 0
            ? routine.triggerDescriptions.join(' · ')
            : routine.instruction || ''
          if (trigText) {
            var rTrig = document.createElement('div')
            rTrig.className = 'routine-trigger'
            rTrig.textContent = trigText
            rCard.appendChild(rTrig)
          }
          els.drawerRoutines.appendChild(rCard)
        }
      }
    }
  }

  function render() {
    els.summaryPill.textContent =
      state.bots.length + (state.bots.length === 1 ? ' bot' : ' bots') +
      ' · ' +
      state.layout.edges.length + (state.layout.edges.length === 1 ? ' link' : ' links')
    els.emptyState.classList.toggle('hidden', state.bots.length > 0)
    applyViewport()
    renderEdges()
    renderNodes()
    renderDrawer()
  }

  function selectBot(botId) {
    state.selectedBotId = botId
    state.selectedEdgeId = null
    render()
    if (botId && window.codync && window.codync.host) {
      state.routinesLoading = true
      renderDrawer()
      window.codync.host
        .getRoutines(botId)
        .then(function (list) {
          state.routinesByBot.set(botId, Array.isArray(list) ? list : [])
        })
        .catch(function (err) {
          showToast('Could not load routines: ' + (err && err.message ? err.message : 'error'))
        })
        .finally(function () {
          state.routinesLoading = false
          if (state.selectedBotId === botId) renderDrawer()
        })
    }
  }

  function startCardDrag(ev, botId, cardEl) {
    var startPos = state.layout.positions[botId] || { x: 0, y: 0 }
    state.drag = {
      kind: 'card',
      botId: botId,
      cardEl: cardEl,
      startClientX: ev.clientX,
      startClientY: ev.clientY,
      origX: startPos.x,
      origY: startPos.y,
      moved: false,
    }
  }

  function startEdgeDrag(ev, sourceBotId, edgeType) {
    var srcPos = state.layout.positions[sourceBotId]
    if (!srcPos) return
    var startWorld =
      edgeType === 'hierarchy'
        ? { x: srcPos.x + graph.CARD_WIDTH / 2, y: srcPos.y + graph.CARD_HEIGHT }
        : { x: srcPos.x + graph.CARD_WIDTH, y: srcPos.y + graph.CARD_HEIGHT / 2 }
    state.drag = {
      kind: 'edge',
      edgeType: edgeType,
      sourceBotId: sourceBotId,
      startWorld: startWorld,
      hoverBotId: null,
    }
    els.edgePreview.classList.remove('hidden')
    els.edgePreview.classList.toggle('collab', edgeType === 'collab')
    if (edgeType === 'hierarchy') {
      els.edgePreview.setAttribute('marker-end', 'url(#preview-arrow)')
    } else {
      els.edgePreview.removeAttribute('marker-end')
    }
    updateEdgePreview(startWorld)
  }

  function updateEdgePreview(curWorld) {
    if (!state.drag || state.drag.kind !== 'edge') return
    var s = state.drag.startWorld
    var dx = curWorld.x - s.x
    var dy = curWorld.y - s.y
    var d =
      state.drag.edgeType === 'hierarchy'
        ? 'M ' + s.x + ' ' + s.y + ' C ' + s.x + ' ' + (s.y + Math.max(40, Math.abs(dy) * 0.45)) + ', ' + curWorld.x + ' ' + (curWorld.y - Math.max(40, Math.abs(dy) * 0.45)) + ', ' + curWorld.x + ' ' + curWorld.y
        : 'M ' + s.x + ' ' + s.y + ' C ' + (s.x + dx * 0.5) + ' ' + s.y + ', ' + (curWorld.x - dx * 0.5) + ' ' + curWorld.y + ', ' + curWorld.x + ' ' + curWorld.y
    els.edgePreview.setAttribute('d', d)
  }

  function findCardAtClientPoint(clientX, clientY) {
    var el = document.elementFromPoint(clientX, clientY)
    while (el && el !== document.body) {
      if (el.classList && el.classList.contains('bot-card') && el.dataset.botId) {
        return el.dataset.botId
      }
      el = el.parentElement
    }
    return null
  }

  function clearDropHighlights() {
    var cards = els.nodesLayer.querySelectorAll('.bot-card')
    for (var i = 0; i < cards.length; i++) {
      cards[i].classList.remove('drop-target')
      cards[i].classList.remove('drop-target-collab')
    }
  }

  window.addEventListener('pointermove', function (ev) {
    if (!state.drag) return
    if (state.drag.kind === 'pan') {
      var dx = ev.clientX - state.drag.startClientX
      var dy = ev.clientY - state.drag.startClientY
      if (Math.abs(dx) > 3 || Math.abs(dy) > 3) state.drag.moved = true
      state.layout.viewport.x = Math.round(state.drag.origX + dx)
      state.layout.viewport.y = Math.round(state.drag.origY + dy)
      applyViewport()
      return
    }
    if (state.drag.kind === 'card') {
      var zoom = state.layout.viewport.zoom
      var cdx = ev.clientX - state.drag.startClientX
      var cdy = ev.clientY - state.drag.startClientY
      if (!state.drag.moved && Math.hypot(cdx, cdy) > 4) {
        state.drag.moved = true
        state.drag.cardEl.classList.add('dragging')
      }
      if (!state.drag.moved) return
      var nx = Math.round(state.drag.origX + cdx / zoom)
      var ny = Math.round(state.drag.origY + cdy / zoom)
      state.layout.positions[state.drag.botId] = { x: nx, y: ny }
      state.drag.cardEl.style.left = nx + 'px'
      state.drag.cardEl.style.top = ny + 'px'
      renderEdges()
      return
    }
    if (state.drag.kind === 'edge') {
      var worldPt = screenToWorld(ev.clientX, ev.clientY)
      updateEdgePreview(worldPt)
      var hoverId = findCardAtClientPoint(ev.clientX, ev.clientY)
      if (hoverId !== state.drag.hoverBotId) {
        clearDropHighlights()
        state.drag.hoverBotId = hoverId
        if (hoverId && hoverId !== state.drag.sourceBotId) {
          var targetCard = els.nodesLayer.querySelector('.bot-card[data-bot-id="' + CSS.escape(hoverId) + '"]')
          if (targetCard) {
            targetCard.classList.add(state.drag.edgeType === 'collab' ? 'drop-target-collab' : 'drop-target')
          }
        }
      }
    }
  })

  window.addEventListener('pointerup', function (ev) {
    if (!state.drag) return
    var d = state.drag
    state.drag = null

    if (d.kind === 'pan') {
      els.viewport.classList.remove('panning')
      if (d.moved) {
        scheduleSaveLayout()
      } else {
        state.selectedBotId = null
        state.selectedEdgeId = null
        render()
      }
      return
    }

    if (d.kind === 'card') {
      d.cardEl.classList.remove('dragging')
      if (d.moved) {
        scheduleSaveLayout()
      } else {
        selectBot(d.botId)
      }
      return
    }

    if (d.kind === 'edge') {
      els.edgePreview.classList.add('hidden')
      clearDropHighlights()
      var targetId = findCardAtClientPoint(ev.clientX, ev.clientY)
      if (!targetId) return
      var result =
        d.edgeType === 'hierarchy'
          ? graph.addHierarchyEdge(state.layout.edges, d.sourceBotId, targetId)
          : graph.addCollabEdge(state.layout.edges, d.sourceBotId, targetId)

      if (!result.ok) {
        showToast(result.message, result.reason === 'cycle' || result.reason === 'self-loop')
        return
      }
      state.layout.edges = result.edges
      render()
      scheduleSaveLayout()
    }
  })

  els.viewport.addEventListener('pointerdown', function (ev) {
    if (ev.button !== 0) return
    els.viewport.classList.add('panning')
    state.drag = {
      kind: 'pan',
      startClientX: ev.clientX,
      startClientY: ev.clientY,
      origX: state.layout.viewport.x,
      origY: state.layout.viewport.y,
      moved: false,
    }
  })

  els.viewport.addEventListener(
    'wheel',
    function (ev) {
      ev.preventDefault()
      var factor = ev.deltaY < 0 ? 1.08 : 0.92
      setZoom(state.layout.viewport.zoom * factor, ev.clientX, ev.clientY)
    },
    { passive: false },
  )

  els.btnZoomIn.addEventListener('click', function () {
    setZoom(state.layout.viewport.zoom + 0.15)
  })

  els.btnZoomOut.addEventListener('click', function () {
    setZoom(state.layout.viewport.zoom - 0.15)
  })

  els.btnFit.addEventListener('click', function () {
    fitToView()
    scheduleSaveLayout()
  })

  els.btnResetLayout.addEventListener('click', function () {
    state.layout = graph.mergeLayoutWithBots(state.bots, state.layout, { reset: true })
    fitToView()
    render()
    scheduleSaveLayout()
    showToast('Layout auto-arranged.')
  })

  els.btnDeleteEdge.addEventListener('click', function () {
    if (!state.selectedEdgeId) return
    state.layout.edges = graph.removeEdge(state.layout.edges, state.selectedEdgeId)
    state.selectedEdgeId = null
    render()
    scheduleSaveLayout()
  })

  els.btnCloseDrawer.addEventListener('click', function () {
    state.selectedBotId = null
    render()
  })

  els.btnOpenChat.addEventListener('click', function () {
    if (!state.selectedBotId || !window.codync || !window.codync.ui) return
    void window.codync.ui.openBot(state.selectedBotId).catch(function (err) {
      showToast('Could not open bot: ' + (err && err.message ? err.message : 'error'))
    })
  })

  window.addEventListener('keydown', function (ev) {
    if (ev.key === 'Escape') {
      state.selectedBotId = null
      state.selectedEdgeId = null
      render()
    } else if ((ev.key === 'Backspace' || ev.key === 'Delete') && state.selectedEdgeId) {
      state.layout.edges = graph.removeEdge(state.layout.edges, state.selectedEdgeId)
      state.selectedEdgeId = null
      render()
      scheduleSaveLayout()
    }
  })

  window.addEventListener('pagehide', function () {
    if (state.dirty) void saveLayoutNow()
  })

  function refreshFromHost(isInitial) {
    if (!window.codync || !window.codync.host || !window.codync.storage) return Promise.resolve()
    return Promise.all([
      window.codync.host.getBots(),
      isInitial ? window.codync.storage.get(LAYOUT_KEY) : Promise.resolve(state.layout),
    ])
      .then(function (pair) {
        var rawBots = pair[0]
        var savedLayout = pair[1]
        state.bots = graph.filterAndDedupeBots(rawBots)
        state.layout = graph.mergeLayoutWithBots(state.bots, savedLayout)
        if (isInitial && !savedLayout) {
          fitToView()
        }
        render()
      })
      .catch(function (err) {
        showToast('Sync error: ' + (err && err.message ? err.message : 'unknown'))
      })
  }

  function bootstrap() {
    if (!window.codync) {
      showToast('Codync bridge SDK unavailable.')
      return
    }
    void window.codync.ui.getTheme().catch(function () {})
    state.unwatchBots = window.codync.host.watch('bots', function () {
      void refreshFromHost(false)
    })
    state.unwatchTheme = window.codync.host.watch('theme', function () {})
    void refreshFromHost(true)
  }

  bootstrap()
})()
