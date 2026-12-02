(function (root) {
  'use strict';

  var COLUMNS = ['todo', 'in_progress', 'blocked_waiting_user', 'done'];
  var COLUMN_LABELS = {
    todo: '待办 To Do',
    in_progress: '进行中 In Progress',
    blocked_waiting_user: '等你拍板 Blocked',
    done: '已交付 Done',
  };

  function emptyBoard(groupId) {
    return {
      schemaVersion: 1,
      groupId: groupId || 'default',
      goal: '',
      updatedAt: Date.now(),
      updatedBy: 'user',
      cards: [],
    };
  }

  function normalizeCard(raw) {
    if (!raw || typeof raw !== 'object') return null;
    var id = typeof raw.id === 'string' ? raw.id.trim() : '';
    if (!id) return null;
    var col = COLUMNS.indexOf(raw.column) >= 0 ? raw.column : 'todo';
    var artifacts = Array.isArray(raw.artifacts)
      ? raw.artifacts
          .filter(function (a) { return typeof a === 'string' && a.trim().length > 0; })
          .map(function (a) { return a.trim(); })
      : [];
    return {
      id: id,
      title: typeof raw.title === 'string' && raw.title.trim() ? raw.title.trim() : id,
      column: col,
      ownerBotId: typeof raw.ownerBotId === 'string' && raw.ownerBotId.trim() ? raw.ownerBotId.trim() : null,
      ownerName: typeof raw.ownerName === 'string' && raw.ownerName.trim() ? raw.ownerName.trim() : null,
      summary: typeof raw.summary === 'string' ? raw.summary : '',
      blocker: typeof raw.blocker === 'string' && raw.blocker.trim() ? raw.blocker.trim() : null,
      artifacts: artifacts,
      updatedAt: typeof raw.updatedAt === 'number' && isFinite(raw.updatedAt) ? raw.updatedAt : Date.now(),
    };
  }

  function normalizeBoard(raw, groupId) {
    if (!raw || typeof raw !== 'object') return emptyBoard(groupId);
    var cards = [];
    var seen = Object.create(null);
    var list = Array.isArray(raw.cards) ? raw.cards : [];
    for (var i = 0; i < list.length; i++) {
      var c = normalizeCard(list[i]);
      if (c && !seen[c.id]) {
        seen[c.id] = true;
        cards.push(c);
      }
    }
    return {
      schemaVersion: 1,
      groupId: typeof raw.groupId === 'string' && raw.groupId.trim() ? raw.groupId.trim() : (groupId || 'default'),
      goal: typeof raw.goal === 'string' ? raw.goal : '',
      updatedAt: typeof raw.updatedAt === 'number' && isFinite(raw.updatedAt) ? raw.updatedAt : Date.now(),
      updatedBy: typeof raw.updatedBy === 'string' && raw.updatedBy.trim() ? raw.updatedBy.trim() : 'system',
      cards: cards,
    };
  }

  function kvKeyForGroup(groupId) {
    var candidate = 'board.' + String(groupId || 'default').replace(/[^a-zA-Z0-9._-]/g, '_');
    if (candidate.length <= 64 && candidate.indexOf('..') === -1) {
      return candidate;
    }
    // Deterministic 32-bit FNV-1a fallback when groupId exceeds 58 chars
    var hash = 0x811c9dc5;
    var s = String(groupId || 'default');
    for (var i = 0; i < s.length; i++) {
      hash ^= s.charCodeAt(i);
      hash = Math.imul(hash, 0x01000193);
    }
    return 'board.' + (hash >>> 0).toString(16);
  }

  function parseArtifactsInput(text) {
    if (typeof text !== 'string' || !text.trim()) return [];
    var parts = text.split(/[\n,]+/);
    var out = [];
    var seen = Object.create(null);
    for (var i = 0; i < parts.length; i++) {
      var item = parts[i].trim();
      if (!item || seen[item]) continue;
      seen[item] = true;
      out.push(item);
    }
    return out;
  }

  function filterCards(cards, filters) {
    var list = Array.isArray(cards) ? cards : [];
    var query = filters && typeof filters.query === 'string' ? filters.query.trim().toLowerCase() : '';
    var owner = filters && typeof filters.owner === 'string' ? filters.owner.trim() : '';
    var blockedOnly = Boolean(filters && filters.blockedOnly);

    return list.filter(function (card) {
      if (blockedOnly && card.column !== 'blocked_waiting_user') return false;
      if (owner) {
        var matchesOwner = card.ownerBotId === owner || card.ownerName === owner;
        if (!matchesOwner) return false;
      }
      if (query) {
        var haystack = [
          card.id,
          card.title,
          card.summary,
          card.blocker || '',
          card.ownerName || '',
          card.ownerBotId || '',
          (card.artifacts || []).join(' '),
        ]
          .join(' ')
          .toLowerCase();
        if (haystack.indexOf(query) === -1) return false;
      }
      return true;
    });
  }

  function formatTime(ms) {
    if (!ms || !isFinite(ms)) return '';
    try {
      var d = new Date(ms);
      var pad = function (n) { return n < 10 ? '0' + n : String(n); };
      return pad(d.getHours()) + ':' + pad(d.getMinutes()) + ':' + pad(d.getSeconds());
    } catch (_err) {
      return '';
    }
  }

  function buildApproveMessage(card, ownerName) {
    var mention = ownerName ? ' @' + ownerName : '';
    return '批准通过卡片 [' + card.title + ']' + mention + '，请继续推进。';
  }

  function buildDraftMessage(card, ownerName) {
    var mention = ownerName ? '@' + ownerName + ' ' : '';
    var blockerNote = card.blocker ? '（关于阻塞：' + card.blocker + '）' : '';
    return mention + '针对卡片 [' + card.title + ']' + blockerNote + '，我的意见是：';
  }

  function generateCardId(existingCards) {
    var used = Object.create(null);
    var list = Array.isArray(existingCards) ? existingCards : [];
    for (var i = 0; i < list.length; i++) used[list[i].id] = true;
    for (var n = list.length + 1; n < list.length + 1000; n++) {
      var candidate = 'card-' + (n < 10 ? '0' + n : String(n));
      if (!used[candidate]) return candidate;
    }
    return 'card-' + Date.now().toString(36);
  }

  var api = {
    COLUMNS: COLUMNS,
    COLUMN_LABELS: COLUMN_LABELS,
    emptyBoard: emptyBoard,
    normalizeCard: normalizeCard,
    normalizeBoard: normalizeBoard,
    kvKeyForGroup: kvKeyForGroup,
    parseArtifactsInput: parseArtifactsInput,
    filterCards: filterCards,
    formatTime: formatTime,
    buildApproveMessage: buildApproveMessage,
    buildDraftMessage: buildDraftMessage,
    generateCardId: generateCardId,
  };

  if (typeof module !== 'undefined' && module.exports) {
    module.exports = api;
  }
  if (root) {
    root.BlackboardModel = api;
  }
})(typeof window !== 'undefined' ? window : globalThis);
