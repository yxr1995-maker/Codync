(function (root) {
  'use strict';

  var M = (typeof window !== 'undefined' && window.BlackboardModel) || (typeof require === 'function' ? require('./board.js') : null);
  var BOARD_REL_PATH = '.codync/blackboard.json';
  var POLL_INTERVAL_MS = 5000;

  function unwrapBotsList(res) {
    if (Array.isArray(res)) return res;
    if (res && Array.isArray(res.bots)) return res.bots;
    return [];
  }

  function unwrapWorkspacesList(res) {
    if (Array.isArray(res)) return res;
    if (res && Array.isArray(res.workspaces)) return res.workspaces;
    return [];
  }

  function unwrapStorageGet(res) {
    if (res === null || res === undefined) return null;
    if (
      typeof res === 'object' &&
      typeof res.found === 'boolean' &&
      !('schemaVersion' in res) &&
      !('cards' in res)
    ) {
      return res.found ? (res.value !== undefined ? res.value : null) : null;
    }
    return res;
  }

  function unwrapPluginCall(res) {
    if (
      res &&
      typeof res === 'object' &&
      'result' in res &&
      typeof res.html !== 'string' &&
      !('ok' in res)
    ) {
      return res.result;
    }
    return res;
  }

  function indexWorkspaces(wsList) {
    var wsMap = Object.create(null);
    for (var i = 0; i < wsList.length; i++) {
      var ws = wsList[i];
      if (ws && ws.botId) {
        wsMap[ws.botId] = ws;
      }
    }
    return wsMap;
  }

  function hasBoundProjectInMap(workspacesById, groupId) {
    if (!groupId || !workspacesById) return false;
    var ws = workspacesById[groupId];
    return Boolean(ws && ws.hasProject);
  }

  function pickDefaultGroupIdFromData(bots, workspacesById, activeBotId) {
    if (activeBotId) {
      for (var k = 0; k < bots.length; k++) {
        if (bots[k] && bots[k].id === activeBotId) return activeBotId;
      }
      if (workspacesById && workspacesById[activeBotId]) return activeBotId;
    }
    for (var i = 0; i < bots.length; i++) {
      if (bots[i] && bots[i].kind === 'group') return bots[i].id;
    }
    for (var j = 0; j < bots.length; j++) {
      if (bots[j] && hasBoundProjectInMap(workspacesById, bots[j].id)) return bots[j].id;
    }
    if (bots.length > 0 && bots[0]) return bots[0].id;
    var wsKeys = workspacesById ? Object.keys(workspacesById) : [];
    return wsKeys.length > 0 ? wsKeys[0] : 'default';
  }

  async function fetchRosterWithApi(api, isInitial) {
    if (!api) {
      return { bots: [], workspacesById: Object.create(null), activeBotId: null };
    }
    var botsPromise = api.host && typeof api.host.getBots === 'function'
      ? api.host.getBots().catch(function () { return []; })
      : Promise.resolve([]);
    var wsPromise = api.workspaces && typeof api.workspaces.list === 'function'
      ? api.workspaces.list().catch(function () { return []; })
      : Promise.resolve([]);
    var ctxPromise = isInitial && api.host && typeof api.host.getActiveContext === 'function'
      ? api.host.getActiveContext().catch(function () { return { activeBotId: null }; })
      : Promise.resolve(null);

    var results = await Promise.all([botsPromise, wsPromise, ctxPromise]);
    var bots = unwrapBotsList(results[0]);
    var wsList = unwrapWorkspacesList(results[1]);
    var workspacesById = indexWorkspaces(wsList);
    var activeBotId = results[2] && results[2].activeBotId ? results[2].activeBotId : null;
    return {
      bots: bots,
      workspacesById: workspacesById,
      activeBotId: activeBotId,
    };
  }

  async function loadBoardWithApi(api, workspacesById, groupId) {
    if (!groupId) {
      return { storageKind: 'kv', board: M.emptyBoard('default') };
    }
    if (api && hasBoundProjectInMap(workspacesById, groupId) && api.workspace && typeof api.workspace.readText === 'function') {
      try {
        var res = await api.workspace.readText({ botId: groupId, relativePath: BOARD_REL_PATH });
        var parsed = res && typeof res.content === 'string' && res.content.trim() ? JSON.parse(res.content) : null;
        return { storageKind: 'workspace', board: M.normalizeBoard(parsed, groupId) };
      } catch (err) {
        if (err && (err.status === 404 || String(err.message || '').toLowerCase().indexOf('not found') >= 0)) {
          return { storageKind: 'workspace', board: M.emptyBoard(groupId) };
        }
        throw err;
      }
    }
    if (api && api.storage && typeof api.storage.get === 'function') {
      var kvKey = M.kvKeyForGroup(groupId);
      var kvRes = await api.storage.get(kvKey);
      var stored = unwrapStorageGet(kvRes);
      var board = stored && typeof stored === 'object' ? M.normalizeBoard(stored, groupId) : M.emptyBoard(groupId);
      return { storageKind: 'kv', board: board };
    }
    return { storageKind: 'kv', board: M.emptyBoard(groupId) };
  }

  async function persistBoardWithApi(api, workspacesById, groupId, nextBoard, updatedBy) {
    var targetGroupId = groupId || nextBoard.groupId || 'default';
    var toSave = Object.assign({}, nextBoard, {
      schemaVersion: 1,
      groupId: targetGroupId,
      updatedAt: Date.now(),
      updatedBy: updatedBy || 'user',
    });

    var storageKind = 'kv';
    if (api && hasBoundProjectInMap(workspacesById, targetGroupId) && api.workspace && typeof api.workspace.writeText === 'function') {
      storageKind = 'workspace';
      var content = JSON.stringify(toSave, null, 2) + '\n';
      await api.workspace.writeText({
        botId: targetGroupId,
        relativePath: BOARD_REL_PATH,
        content: content,
      });
    } else if (api && api.storage && typeof api.storage.set === 'function') {
      storageKind = 'kv';
      await api.storage.set(M.kvKeyForGroup(targetGroupId), toSave);
    }

    return {
      storageKind: storageKind,
      board: M.normalizeBoard(toSave, targetGroupId),
    };
  }

  async function exportBoardHtmlWithApi(api, groupId, board) {
    var res = await api.plugin.call('board.exportHtml', {
      groupId: groupId,
      board: board,
    });
    var payload = unwrapPluginCall(res);
    return payload && typeof payload.html === 'string' ? payload.html : '';
  }

  var dataLayer = {
    BOARD_REL_PATH: BOARD_REL_PATH,
    unwrapBotsList: unwrapBotsList,
    unwrapWorkspacesList: unwrapWorkspacesList,
    unwrapStorageGet: unwrapStorageGet,
    unwrapPluginCall: unwrapPluginCall,
    indexWorkspaces: indexWorkspaces,
    hasBoundProjectInMap: hasBoundProjectInMap,
    pickDefaultGroupIdFromData: pickDefaultGroupIdFromData,
    fetchRosterWithApi: fetchRosterWithApi,
    loadBoardWithApi: loadBoardWithApi,
    persistBoardWithApi: persistBoardWithApi,
    exportBoardHtmlWithApi: exportBoardHtmlWithApi,
  };

  if (typeof module !== 'undefined' && module.exports) {
    module.exports = dataLayer;
  }
  if (root) {
    root.BlackboardBridge = dataLayer;
  }

  if (typeof document === 'undefined' || (root && root.__BLACKBOARD_NO_AUTOBOOT__)) {
    return;
  }

  var state = {
    bots: [],
    workspacesById: Object.create(null),
    selectedGroupId: null,
    board: M.emptyBoard('default'),
    storageKind: 'kv',
    filters: {
      query: '',
      owner: '',
      blockedOnly: false,
    },
    editingCardId: null,
    draggingCardId: null,
    editingGoal: false,
    loading: false,
    toastTimer: null,
    pollTimer: null,
  };

  var els = {
    groupSelect: document.getElementById('group-select'),
    storagePill: document.getElementById('storage-pill'),
    storageLabel: document.getElementById('storage-label'),
    updatedMeta: document.getElementById('updated-meta'),
    btnExportHtml: document.getElementById('btn-export-html'),
    btnRefresh: document.getElementById('btn-refresh'),
    btnNewCard: document.getElementById('btn-new-card'),
    goalView: document.getElementById('goal-view'),
    goalText: document.getElementById('goal-text'),
    btnEditGoal: document.getElementById('btn-edit-goal'),
    goalForm: document.getElementById('goal-form'),
    goalInput: document.getElementById('goal-input'),
    btnCancelGoal: document.getElementById('btn-cancel-goal'),
    filterSearch: document.getElementById('filter-search'),
    filterOwner: document.getElementById('filter-owner'),
    btnBlockedOnly: document.getElementById('btn-blocked-only'),
    blockedCount: document.getElementById('blocked-count'),
    board: document.getElementById('board'),
    cardModalBackdrop: document.getElementById('card-modal-backdrop'),
    cardModalTitle: document.getElementById('card-modal-title'),
    btnCloseCardModal: document.getElementById('btn-close-card-modal'),
    btnCancelCardModal: document.getElementById('btn-cancel-card-modal'),
    cardForm: document.getElementById('card-form'),
    cardTitleInput: document.getElementById('card-title-input'),
    cardColumnInput: document.getElementById('card-column-input'),
    cardOwnerInput: document.getElementById('card-owner-input'),
    cardSummaryInput: document.getElementById('card-summary-input'),
    cardBlockerInput: document.getElementById('card-blocker-input'),
    cardArtifactsInput: document.getElementById('card-artifacts-input'),
    btnDeleteCard: document.getElementById('btn-delete-card'),
    exportModalBackdrop: document.getElementById('export-modal-backdrop'),
    exportHtmlOutput: document.getElementById('export-html-output'),
    btnCloseExportModal: document.getElementById('btn-close-export-modal'),
    btnCloseExportFooter: document.getElementById('btn-close-export-footer'),
    btnCopyExport: document.getElementById('btn-copy-export'),
    toast: document.getElementById('toast'),
  };

  function bridge() {
    return window.codync || null;
  }

  function showToast(msg, notifyHost) {
    els.toast.textContent = msg;
    els.toast.classList.remove('hidden');
    if (state.toastTimer) clearTimeout(state.toastTimer);
    state.toastTimer = setTimeout(function () {
      els.toast.classList.add('hidden');
    }, 3200);
    var api = bridge();
    if (notifyHost && api && api.ui && typeof api.ui.notify === 'function') {
      void api.ui.notify(msg).catch(function () {});
    }
  }

  function applyTheme(resolved) {
    var theme = resolved === 'dark' ? 'dark' : 'light';
    document.documentElement.setAttribute('data-theme', theme);
  }

  function currentWorkspaceMeta(groupId) {
    if (!groupId) return null;
    return state.workspacesById[groupId] || null;
  }

  function hasBoundProject(groupId) {
    return hasBoundProjectInMap(state.workspacesById, groupId);
  }

  function findBot(botId) {
    if (!botId) return null;
    for (var i = 0; i < state.bots.length; i++) {
      if (state.bots[i].id === botId) return state.bots[i];
    }
    return null;
  }

  function resolveOwnerDisplay(card) {
    if (card.ownerBotId) {
      var bot = findBot(card.ownerBotId);
      if (bot && bot.name) return bot.name;
    }
    if (card.ownerName) return card.ownerName;
    if (card.ownerBotId) return card.ownerBotId;
    return '未认领';
  }

  function clearNode(node) {
    while (node.firstChild) {
      node.removeChild(node.firstChild);
    }
  }

  function renderGroupSelect() {
    clearNode(els.groupSelect);
    var seen = Object.create(null);
    var items = [];

    for (var i = 0; i < state.bots.length; i++) {
      var bot = state.bots[i];
      if (!bot || !bot.id || seen[bot.id]) continue;
      seen[bot.id] = true;
      items.push({
        id: bot.id,
        name: bot.name || bot.id,
        kind: bot.kind || 'bot',
        ws: state.workspacesById[bot.id] || null,
      });
    }

    var wsIds = Object.keys(state.workspacesById);
    for (var j = 0; j < wsIds.length; j++) {
      var id = wsIds[j];
      if (seen[id]) continue;
      seen[id] = true;
      var ws = state.workspacesById[id];
      items.push({
        id: id,
        name: ws.name || id,
        kind: ws.kind || 'bot',
        ws: ws,
      });
    }

    if (items.length === 0) {
      var fallbackOpt = document.createElement('option');
      fallbackOpt.value = state.selectedGroupId || 'default';
      fallbackOpt.textContent = '默认项目黑板';
      els.groupSelect.appendChild(fallbackOpt);
      return;
    }

    items.sort(function (a, b) {
      var ag = a.kind === 'group' ? 0 : 1;
      var bg = b.kind === 'group' ? 0 : 1;
      if (ag !== bg) return ag - bg;
      return String(a.name).localeCompare(String(b.name));
    });

    for (var k = 0; k < items.length; k++) {
      var it = items[k];
      var opt = document.createElement('option');
      opt.value = it.id;
      var prefix = it.kind === 'group' ? '群 · ' : '';
      var tag = it.ws && it.ws.hasProject ? ' [工作区]' : ' [本地]';
      opt.textContent = prefix + it.name + tag;
      els.groupSelect.appendChild(opt);
    }

    if (state.selectedGroupId && seen[state.selectedGroupId]) {
      els.groupSelect.value = state.selectedGroupId;
    }
  }

  function renderOwnerSelects() {
    var prevFilter = els.filterOwner.value;
    clearNode(els.filterOwner);
    var allOpt = document.createElement('option');
    allOpt.value = '';
    allOpt.textContent = '全部负责人';
    els.filterOwner.appendChild(allOpt);

    clearNode(els.cardOwnerInput);
    var noneOpt = document.createElement('option');
    noneOpt.value = '';
    noneOpt.textContent = '未指定';
    els.cardOwnerInput.appendChild(noneOpt);

    var seen = Object.create(null);
    for (var i = 0; i < state.bots.length; i++) {
      var bot = state.bots[i];
      if (!bot || !bot.id || bot.kind === 'group' || seen[bot.id]) continue;
      seen[bot.id] = true;

      var opt1 = document.createElement('option');
      opt1.value = bot.id;
      opt1.textContent = bot.name || bot.id;
      els.filterOwner.appendChild(opt1);

      var opt2 = document.createElement('option');
      opt2.value = bot.id;
      opt2.textContent = bot.name || bot.id;
      els.cardOwnerInput.appendChild(opt2);
    }

    var cards = state.board.cards || [];
    for (var j = 0; j < cards.length; j++) {
      var ownerKey = cards[j].ownerBotId || cards[j].ownerName;
      if (!ownerKey || seen[ownerKey]) continue;
      seen[ownerKey] = true;
      var optExtra = document.createElement('option');
      optExtra.value = ownerKey;
      optExtra.textContent = cards[j].ownerName || ownerKey;
      els.filterOwner.appendChild(optExtra);
    }

    els.filterOwner.value = seen[prevFilter] ? prevFilter : '';
    state.filters.owner = els.filterOwner.value;
  }

  function renderHeaderMeta() {
    var ws = currentWorkspaceMeta(state.selectedGroupId);
    if (state.storageKind === 'workspace' && ws && ws.hasProject) {
      els.storagePill.className = 'storage-pill is-workspace';
      var proj = ws.projectLabel ? ' · ' + ws.projectLabel : '';
      els.storageLabel.textContent = '群工作区 SSOT' + proj;
    } else {
      els.storagePill.className = 'storage-pill is-kv';
      els.storageLabel.textContent = '本地隔离存储 (KV)';
    }

    var ts = M.formatTime(state.board.updatedAt);
    var by = state.board.updatedBy ? ' · ' + state.board.updatedBy : '';
    els.updatedMeta.textContent = ts ? '更新于 ' + ts + by : '';
  }

  function renderGoal() {
    var goal = (state.board.goal || '').trim();
    if (goal) {
      els.goalText.textContent = goal;
      els.goalText.classList.remove('goal-empty');
    } else {
      els.goalText.textContent = '点击「编辑目标」设定团队当前一阶段总目标…';
      els.goalText.classList.add('goal-empty');
    }

    if (state.editingGoal) {
      els.goalView.classList.add('hidden');
      els.goalForm.classList.remove('hidden');
    } else {
      els.goalView.classList.remove('hidden');
      els.goalForm.classList.add('hidden');
    }
  }

  function buildCardElement(card) {
    var el = document.createElement('article');
    el.className = 'card' + (card.column === 'blocked_waiting_user' ? ' card-blocked' : '');
    el.draggable = true;
    el.dataset.cardId = card.id;

    el.addEventListener('dragstart', function (ev) {
      state.draggingCardId = card.id;
      el.classList.add('dragging');
      if (ev.dataTransfer) {
        ev.dataTransfer.effectAllowed = 'move';
        ev.dataTransfer.setData('text/plain', card.id);
      }
    });

    el.addEventListener('dragend', function () {
      state.draggingCardId = null;
      el.classList.remove('dragging');
      clearColumnDragHighlights();
    });

    var top = document.createElement('div');
    top.className = 'card-top';

    var titleEl = document.createElement('h3');
    titleEl.className = 'card-title';
    titleEl.textContent = card.title;

    var editBtn = document.createElement('button');
    editBtn.type = 'button';
    editBtn.className = 'card-edit-btn';
    editBtn.textContent = '编辑';
    editBtn.addEventListener('click', function () {
      openCardModal(card);
    });

    top.appendChild(titleEl);
    top.appendChild(editBtn);
    el.appendChild(top);

    var meta = document.createElement('div');
    meta.className = 'card-meta';

    var ownerBadge = document.createElement('span');
    ownerBadge.className = 'owner-badge';
    var ownerDot = document.createElement('span');
    ownerDot.className = 'owner-dot';
    var ownerText = document.createElement('span');
    ownerText.textContent = resolveOwnerDisplay(card);
    ownerBadge.appendChild(ownerDot);
    ownerBadge.appendChild(ownerText);

    var timeEl = document.createElement('span');
    timeEl.textContent = M.formatTime(card.updatedAt);

    meta.appendChild(ownerBadge);
    meta.appendChild(timeEl);
    el.appendChild(meta);

    if (card.summary) {
      var summary = document.createElement('p');
      summary.className = 'card-summary';
      summary.textContent = card.summary;
      el.appendChild(summary);
    }

    if (card.blocker) {
      var blocker = document.createElement('div');
      blocker.className = 'blocker-box';
      var bLabel = document.createElement('span');
      bLabel.className = 'blocker-label';
      bLabel.textContent = '待拍板:';
      var bText = document.createElement('span');
      bText.textContent = card.blocker;
      blocker.appendChild(bLabel);
      blocker.appendChild(bText);
      el.appendChild(blocker);
    }

    if (card.artifacts && card.artifacts.length > 0) {
      var artWrap = document.createElement('div');
      artWrap.className = 'artifact-list';
      for (var i = 0; i < card.artifacts.length; i++) {
        (function (relPath) {
          var chip = document.createElement('button');
          chip.type = 'button';
          chip.className = 'artifact-chip';
          chip.textContent = relPath;
          chip.title = '预览工作区文件: ' + relPath;
          chip.addEventListener('click', function () {
            void previewArtifact(relPath);
          });
          artWrap.appendChild(chip);
        })(card.artifacts[i]);
      }
      el.appendChild(artWrap);
    }

    if (card.column === 'blocked_waiting_user') {
      var bActions = document.createElement('div');
      bActions.className = 'blocked-actions';

      var approveBtn = document.createElement('button');
      approveBtn.type = 'button';
      approveBtn.className = 'btn btn-warning btn-xs';
      approveBtn.textContent = '一键批准推进';
      approveBtn.addEventListener('click', function () {
        void handleApproveCard(card);
      });

      var draftBtn = document.createElement('button');
      draftBtn.type = 'button';
      draftBtn.className = 'btn btn-subtle btn-xs';
      draftBtn.textContent = '带入群聊回复';
      draftBtn.addEventListener('click', function () {
        void handleDraftReply(card);
      });

      bActions.appendChild(approveBtn);
      bActions.appendChild(draftBtn);
      el.appendChild(bActions);
    }

    var footer = document.createElement('div');
    footer.className = 'card-footer';

    var idSpan = document.createElement('span');
    idSpan.className = 'card-id';
    idSpan.textContent = card.id;

    var moveSelect = document.createElement('select');
    moveSelect.className = 'card-move-select';
    moveSelect.setAttribute('aria-label', '切换卡片列');
    for (var c = 0; c < M.COLUMNS.length; c++) {
      var colId = M.COLUMNS[c];
      var opt = document.createElement('option');
      opt.value = colId;
      opt.textContent = M.COLUMN_LABELS[colId];
      moveSelect.appendChild(opt);
    }
    moveSelect.value = card.column;
    moveSelect.addEventListener('change', function () {
      var nextCol = moveSelect.value;
      if (nextCol !== card.column) {
        void moveCardToColumn(card.id, nextCol);
      }
    });

    footer.appendChild(idSpan);
    footer.appendChild(moveSelect);
    el.appendChild(footer);

    return el;
  }

  function renderColumns() {
    var allCards = state.board.cards || [];
    var filtered = M.filterCards(allCards, state.filters);

    var totalBlocked = 0;
    for (var b = 0; b < allCards.length; b++) {
      if (allCards[b].column === 'blocked_waiting_user') totalBlocked++;
    }
    els.blockedCount.textContent = String(totalBlocked);
    els.btnBlockedOnly.classList.toggle('active', state.filters.blockedOnly);
    els.btnBlockedOnly.setAttribute('aria-pressed', state.filters.blockedOnly ? 'true' : 'false');

    for (var i = 0; i < M.COLUMNS.length; i++) {
      var col = M.COLUMNS[i];
      var colCards = filtered.filter(function (c) { return c.column === col; });
      var countEl = document.querySelector('[data-count-for="' + col + '"]');
      if (countEl) countEl.textContent = String(colCards.length);

      var dropzone = document.querySelector('[data-dropzone="' + col + '"]');
      if (!dropzone) continue;
      clearNode(dropzone);

      if (colCards.length === 0) {
        var empty = document.createElement('div');
        empty.className = 'column-empty';
        empty.textContent =
          col === 'blocked_waiting_user'
            ? '当前没有等你拍板的阻塞卡片'
            : '拖拽卡片到此处，或点击右上角新建';
        dropzone.appendChild(empty);
      } else {
        for (var j = 0; j < colCards.length; j++) {
          dropzone.appendChild(buildCardElement(colCards[j]));
        }
      }
    }
  }

  function render() {
    renderHeaderMeta();
    renderGoal();
    renderOwnerSelects();
    renderColumns();
  }

  function clearColumnDragHighlights() {
    var cols = document.querySelectorAll('.column.drag-over');
    for (var i = 0; i < cols.length; i++) {
      cols[i].classList.remove('drag-over');
    }
  }

  function setupDragAndDrop() {
    var colEls = document.querySelectorAll('.column[data-column]');
    for (var i = 0; i < colEls.length; i++) {
      (function (colEl) {
        var targetCol = colEl.dataset.column;
        colEl.addEventListener('dragover', function (ev) {
          ev.preventDefault();
          if (ev.dataTransfer) ev.dataTransfer.dropEffect = 'move';
          colEl.classList.add('drag-over');
        });
        colEl.addEventListener('dragleave', function (ev) {
          if (!colEl.contains(ev.relatedTarget)) {
            colEl.classList.remove('drag-over');
          }
        });
        colEl.addEventListener('drop', function (ev) {
          ev.preventDefault();
          colEl.classList.remove('drag-over');
          var draggedId = state.draggingCardId || (ev.dataTransfer ? ev.dataTransfer.getData('text/plain') : '');
          if (draggedId) {
            void moveCardToColumn(draggedId, targetCol);
          }
        });
      })(colEls[i]);
    }
  }

  async function loadBoardForGroup(groupId) {
    var api = bridge();
    if (!groupId) return;
    state.loading = true;
    try {
      var loaded = await loadBoardWithApi(api, state.workspacesById, groupId);
      state.storageKind = loaded.storageKind;
      state.board = loaded.board;
      render();
    } catch (err) {
      showToast('读取黑板失败: ' + (err && err.message ? err.message : '未知错误'));
    } finally {
      state.loading = false;
    }
  }

  async function persistBoard(nextBoard) {
    var api = bridge();
    var saved = await persistBoardWithApi(api, state.workspacesById, state.selectedGroupId, nextBoard, 'user');
    state.storageKind = saved.storageKind;
    state.board = saved.board;
    render();
  }

  async function moveCardToColumn(cardId, nextCol, opts) {
    if (M.COLUMNS.indexOf(nextCol) < 0) return;
    var cards = state.board.cards.slice();
    var idx = -1;
    for (var i = 0; i < cards.length; i++) {
      if (cards[i].id === cardId) {
        idx = i;
        break;
      }
    }
    if (idx < 0) return;

    var prev = cards[idx];
    if (prev.column === nextCol && !(opts && opts.force)) return;

    var updated = Object.assign({}, prev, {
      column: nextCol,
      updatedAt: Date.now(),
    });
    if (nextCol !== 'blocked_waiting_user' && !(opts && opts.keepBlocker)) {
      updated.blocker = null;
    }
    cards[idx] = updated;

    var nextBoard = Object.assign({}, state.board, { cards: cards });
    try {
      await persistBoard(nextBoard);
      showToast('已移至「' + M.COLUMN_LABELS[nextCol] + '」');
    } catch (err) {
      showToast('移动卡片失败: ' + (err && err.message ? err.message : '未知错误'));
      await loadBoardForGroup(state.selectedGroupId);
    }
  }

  async function previewArtifact(relativePath) {
    var api = bridge();
    if (!api || !api.ui || typeof api.ui.openWorkspaceFile !== 'function') {
      showToast('当前环境不支持打开工作区文件');
      return;
    }
    if (!hasBoundProject(state.selectedGroupId)) {
      showToast('当前群未绑定工作区，无法预览文件');
      return;
    }
    try {
      await api.ui.openWorkspaceFile({
        botId: state.selectedGroupId,
        relativePath: relativePath,
      });
    } catch (err) {
      showToast('无法预览产物: ' + (err && err.message ? err.message : '路径无效或文件不存在'));
    }
  }

  async function handleApproveCard(card) {
    var api = bridge();
    if (!api || !api.ui) return;
    var targetId = state.selectedGroupId;
    if (!targetId) {
      showToast('请先选择群聊或 Bot');
      return;
    }
    var ownerBot = findBot(card.ownerBotId);
    var ownerName = (ownerBot && ownerBot.name) || card.ownerName || '';
    var text = M.buildApproveMessage(card, ownerName);

    try {
      var res = await api.ui.sendMessage({ botId: targetId, text: text });
      if (res && res.sent) {
        await moveCardToColumn(card.id, 'in_progress', { force: true });
        showToast('已发送批准并推进至进行中', true);
      } else {
        showToast('已取消发送批准');
      }
    } catch (err) {
      showToast('发送批准失败: ' + (err && err.message ? err.message : '未知错误'));
    }
  }

  async function handleDraftReply(card) {
    var api = bridge();
    if (!api || !api.ui) return;
    var targetId = state.selectedGroupId;
    if (!targetId) {
      showToast('请先选择群聊或 Bot');
      return;
    }
    var ownerBot = findBot(card.ownerBotId);
    var ownerName = (ownerBot && ownerBot.name) || card.ownerName || '';
    var text = M.buildDraftMessage(card, ownerName);
    try {
      await api.ui.draftMessage({ botId: targetId, text: text });
    } catch (err) {
      showToast('预填回复失败: ' + (err && err.message ? err.message : '未知错误'));
    }
  }

  function openCardModal(card) {
    state.editingCardId = card ? card.id : null;
    els.cardModalTitle.textContent = card ? '编辑卡片 · ' + card.id : '新建任务卡片';
    els.cardTitleInput.value = card ? card.title : '';
    els.cardColumnInput.value = card ? card.column : 'todo';
    els.cardOwnerInput.value = card && card.ownerBotId ? card.ownerBotId : '';
    els.cardSummaryInput.value = card ? card.summary || '' : '';
    els.cardBlockerInput.value = card && card.blocker ? card.blocker : '';
    els.cardArtifactsInput.value = card && card.artifacts ? card.artifacts.join('\n') : '';
    els.btnDeleteCard.classList.toggle('hidden', !card);
    els.cardModalBackdrop.classList.remove('hidden');
    els.cardTitleInput.focus();
  }

  function closeCardModal() {
    els.cardModalBackdrop.classList.add('hidden');
    state.editingCardId = null;
  }

  async function handleSaveCardForm(ev) {
    ev.preventDefault();
    var title = els.cardTitleInput.value.trim();
    if (!title) {
      showToast('请填写卡片标题');
      return;
    }
    var column = els.cardColumnInput.value;
    var ownerBotId = els.cardOwnerInput.value || null;
    var ownerBot = findBot(ownerBotId);
    var summary = els.cardSummaryInput.value.trim();
    var blocker = els.cardBlockerInput.value.trim() || null;
    var artifacts = M.parseArtifactsInput(els.cardArtifactsInput.value);

    var cards = state.board.cards.slice();
    var ts = Date.now();
    if (state.editingCardId) {
      for (var i = 0; i < cards.length; i++) {
        if (cards[i].id === state.editingCardId) {
          cards[i] = {
            id: cards[i].id,
            title: title,
            column: column,
            ownerBotId: ownerBotId,
            ownerName: ownerBot ? ownerBot.name : cards[i].ownerName,
            summary: summary,
            blocker: blocker,
            artifacts: artifacts,
            updatedAt: ts,
          };
          break;
        }
      }
    } else {
      cards.push({
        id: M.generateCardId(cards),
        title: title,
        column: column,
        ownerBotId: ownerBotId,
        ownerName: ownerBot ? ownerBot.name : null,
        summary: summary,
        blocker: blocker,
        artifacts: artifacts,
        updatedAt: ts,
      });
    }

    try {
      await persistBoard(Object.assign({}, state.board, { cards: cards }));
      closeCardModal();
      showToast(state.editingCardId ? '卡片已更新' : '卡片已创建');
    } catch (err) {
      showToast('保存卡片失败: ' + (err && err.message ? err.message : '未知错误'));
    }
  }

  async function handleDeleteCard() {
    if (!state.editingCardId) return;
    var targetId = state.editingCardId;
    var nextCards = state.board.cards.filter(function (c) {
      return c.id !== targetId;
    });
    try {
      await persistBoard(Object.assign({}, state.board, { cards: nextCards }));
      closeCardModal();
      showToast('已删除卡片 ' + targetId);
    } catch (err) {
      showToast('删除失败: ' + (err && err.message ? err.message : '未知错误'));
    }
  }

  async function handleExportHtml() {
    var api = bridge();
    if (!api || !api.plugin || typeof api.plugin.call !== 'function') {
      showToast('当前环境不支持插件 RPC 导出');
      return;
    }
    try {
      var htmlStr = await exportBoardHtmlWithApi(api, state.selectedGroupId, state.board);
      if (!htmlStr) throw new Error('未返回 HTML 内容');
      els.exportHtmlOutput.value = htmlStr;
      els.exportModalBackdrop.classList.remove('hidden');
    } catch (err) {
      showToast('生成摘要失败: ' + (err && err.message ? err.message : '未知错误'));
    }
  }

  async function syncRosterAndContext(isInitial) {
    var api = bridge();
    if (!api) {
      render();
      return;
    }
    var roster = await fetchRosterWithApi(api, isInitial);
    state.bots = roster.bots;
    state.workspacesById = roster.workspacesById;

    if (isInitial || !state.selectedGroupId) {
      state.selectedGroupId = pickDefaultGroupIdFromData(
        state.bots,
        state.workspacesById,
        roster.activeBotId
      );
    }

    renderGroupSelect();
    await loadBoardForGroup(state.selectedGroupId);
  }

  function bindEvents() {
    els.groupSelect.addEventListener('change', function () {
      state.selectedGroupId = els.groupSelect.value;
      state.editingGoal = false;
      void loadBoardForGroup(state.selectedGroupId);
    });

    els.btnRefresh.addEventListener('click', function () {
      void syncRosterAndContext(false).then(function () {
        showToast('黑板已同步最新状态');
      });
    });

    els.btnExportHtml.addEventListener('click', function () {
      void handleExportHtml();
    });

    els.btnNewCard.addEventListener('click', function () {
      openCardModal(null);
    });

    els.btnEditGoal.addEventListener('click', function () {
      state.editingGoal = true;
      els.goalInput.value = state.board.goal || '';
      renderGoal();
      els.goalInput.focus();
    });

    els.btnCancelGoal.addEventListener('click', function () {
      state.editingGoal = false;
      renderGoal();
    });

    els.goalForm.addEventListener('submit', function (ev) {
      ev.preventDefault();
      var nextGoal = els.goalInput.value.trim();
      state.editingGoal = false;
      void persistBoard(Object.assign({}, state.board, { goal: nextGoal }))
        .then(function () {
          showToast('总目标已更新');
        })
        .catch(function (err) {
          showToast('更新总目标失败: ' + (err && err.message ? err.message : '未知错误'));
        });
    });

    els.filterSearch.addEventListener('input', function () {
      state.filters.query = els.filterSearch.value;
      renderColumns();
    });

    els.filterOwner.addEventListener('change', function () {
      state.filters.owner = els.filterOwner.value;
      renderColumns();
    });

    els.btnBlockedOnly.addEventListener('click', function () {
      state.filters.blockedOnly = !state.filters.blockedOnly;
      renderColumns();
    });

    els.btnCloseCardModal.addEventListener('click', closeCardModal);
    els.btnCancelCardModal.addEventListener('click', closeCardModal);
    els.cardModalBackdrop.addEventListener('click', function (ev) {
      if (ev.target === els.cardModalBackdrop) closeCardModal();
    });
    els.cardForm.addEventListener('submit', function (ev) {
      void handleSaveCardForm(ev);
    });
    els.btnDeleteCard.addEventListener('click', function () {
      void handleDeleteCard();
    });

    function closeExportModal() {
      els.exportModalBackdrop.classList.add('hidden');
    }
    els.btnCloseExportModal.addEventListener('click', closeExportModal);
    els.btnCloseExportFooter.addEventListener('click', closeExportModal);
    els.exportModalBackdrop.addEventListener('click', function (ev) {
      if (ev.target === els.exportModalBackdrop) closeExportModal();
    });
    els.btnCopyExport.addEventListener('click', function () {
      els.exportHtmlOutput.select();
      if (navigator.clipboard && navigator.clipboard.writeText) {
        void navigator.clipboard.writeText(els.exportHtmlOutput.value).then(
          function () { showToast('HTML 摘要已复制'); },
          function () { showToast('请手动复制文本框内容'); }
        );
      } else {
        showToast('已全选，请按 Ctrl/Cmd+C 复制');
      }
    });

    window.addEventListener('keydown', function (ev) {
      if (ev.key === 'Escape') {
        if (!els.cardModalBackdrop.classList.contains('hidden')) closeCardModal();
        if (!els.exportModalBackdrop.classList.contains('hidden')) els.exportModalBackdrop.classList.add('hidden');
        if (state.editingGoal) {
          state.editingGoal = false;
          renderGoal();
        }
      }
    });
  }

  async function boot() {
    setupDragAndDrop();
    bindEvents();

    var api = bridge();
    if (api) {
      try {
        var theme = await api.ui.getTheme();
        applyTheme(theme && theme.resolved);
      } catch (_err) {
        applyTheme('light');
      }
      api.host.watch('theme', function (payload) {
        applyTheme(payload && payload.resolved);
      });
      api.host.watch('bots', function () {
        if (!state.editingGoal && els.cardModalBackdrop.classList.contains('hidden')) {
          void syncRosterAndContext(false);
        }
      });
    }

    await syncRosterAndContext(true);

    state.pollTimer = setInterval(function () {
      if (document.hidden || state.loading || state.editingGoal || state.draggingCardId) return;
      if (!els.cardModalBackdrop.classList.contains('hidden')) return;
      void loadBoardForGroup(state.selectedGroupId);
    }, POLL_INTERVAL_MS);
  }

  void boot();
})(typeof window !== 'undefined' ? window : globalThis);
