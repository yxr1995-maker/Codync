(function (root, factory) {
  if (typeof module === 'object' && module.exports) {
    module.exports = factory();
  } else {
    root.PdfAnnotatorModel = factory();
  }
}(typeof self !== 'undefined' ? self : this, function () {
  'use strict';

  var SCHEMA_VERSION = 1;
  var MAX_BRIDGE_BINARY_BYTES = 16 * 1024 * 1024;
  var KINDS = ['highlight', 'note', 'area'];
  var COLORS = ['amber', 'rose', 'sky', 'emerald'];
  var STATUSES = ['open', 'resolved'];
  var MAX_QUOTE_LEN = 2000;
  var MAX_COMMENT_LEN = 4000;
  var MAX_REPLY_LEN = 2000;
  var MAX_ANNOTATIONS = 1000;

  // Synchronous pure-JS SHA-256 over UTF-8 bytes so sidecar & KV hashes match Python 1:1.
  var SHA256_K = [
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
    0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
    0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
    0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
    0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
    0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
    0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
    0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
  ];

  function utf8Bytes(str) {
    if (typeof TextEncoder !== 'undefined') {
      return new TextEncoder().encode(String(str));
    }
    var unescaped = unescape(encodeURIComponent(String(str)));
    var arr = new Uint8Array(unescaped.length);
    for (var i = 0; i < unescaped.length; i++) {
      arr[i] = unescaped.charCodeAt(i);
    }
    return arr;
  }

  function rotr(n, x) {
    return (x >>> n) | (x << (32 - n));
  }

  function sha256Hex(str) {
    var msg = utf8Bytes(str);
    var bitLen = msg.length * 8;
    var paddedLen = Math.ceil((msg.length + 9) / 64) * 64;
    var buf = new Uint8Array(paddedLen);
    buf.set(msg, 0);
    buf[msg.length] = 0x80;
    var view = new DataView(buf.buffer);
    view.setUint32(paddedLen - 8, Math.floor(bitLen / 0x100000000), false);
    view.setUint32(paddedLen - 4, bitLen >>> 0, false);

    var h0 = 0x6a09e667;
    var h1 = 0xbb67ae85;
    var h2 = 0x3c6ef372;
    var h3 = 0xa54ff53a;
    var h4 = 0x510e527f;
    var h5 = 0x9b05688c;
    var h6 = 0x1f83d9ab;
    var h7 = 0x5be0cd19;

    var w = new Int32Array(64);
    for (var offset = 0; offset < paddedLen; offset += 64) {
      for (var i = 0; i < 16; i++) {
        w[i] = view.getInt32(offset + i * 4, false);
      }
      for (var j = 16; j < 64; j++) {
        var s0 = rotr(7, w[j - 15]) ^ rotr(18, w[j - 15]) ^ (w[j - 15] >>> 3);
        var s1 = rotr(17, w[j - 2]) ^ rotr(19, w[j - 2]) ^ (w[j - 2] >>> 10);
        w[j] = (w[j - 16] + s0 + w[j - 7] + s1) | 0;
      }
      var a = h0, b = h1, c = h2, d = h3, e = h4, f = h5, g = h6, h = h7;
      for (var t = 0; t < 64; t++) {
        var S1 = rotr(6, e) ^ rotr(11, e) ^ rotr(25, e);
        var ch = (e & f) ^ ((~e) & g);
        var temp1 = (h + S1 + ch + SHA256_K[t] + w[t]) | 0;
        var S0 = rotr(2, a) ^ rotr(13, a) ^ rotr(22, a);
        var maj = (a & b) ^ (a & c) ^ (b & c);
        var temp2 = (S0 + maj) | 0;
        h = g; g = f; f = e; e = (d + temp1) | 0;
        d = c; c = b; b = a; a = (temp1 + temp2) | 0;
      }
      h0 = (h0 + a) | 0;
      h1 = (h1 + b) | 0;
      h2 = (h2 + c) | 0;
      h3 = (h3 + d) | 0;
      h4 = (h4 + e) | 0;
      h5 = (h5 + f) | 0;
      h6 = (h6 + g) | 0;
      h7 = (h7 + h) | 0;
    }

    var words = [h0, h1, h2, h3, h4, h5, h6, h7];
    var hex = '';
    for (var k = 0; k < words.length; k++) {
      hex += (words[k] >>> 0).toString(16).padStart(8, '0');
    }
    return hex;
  }

  function isSensitiveSegment(seg) {
    var lower = String(seg || '').toLowerCase();
    if (
      lower === '.env' ||
      lower.indexOf('.env.') === 0 ||
      lower === '.ssh' ||
      lower === '.gnupg' ||
      lower === '.aws' ||
      lower.indexOf('id_rsa') === 0 ||
      lower.indexOf('id_ed25519') === 0
    ) {
      return true;
    }
    return /\.(pem|key|p12|pfx)$/.test(lower);
  }

  function validatePdfRelPath(raw) {
    if (typeof raw !== 'string') {
      throw new Error('relativePath must be a non-empty string');
    }
    var trimmed = raw.trim();
    if (!trimmed) throw new Error('relativePath must not be empty');
    if (trimmed.indexOf('\0') >= 0) throw new Error('relativePath contains NUL byte');
    if (trimmed.indexOf('\\') >= 0) throw new Error('relativePath must use "/" separators');
    if (trimmed.charAt(0) === '/') throw new Error('relativePath must be relative');
    if (/^[A-Za-z]:/.test(trimmed)) throw new Error('relativePath must not have drive prefix');

    var segs = trimmed.split('/');
    var parts = [];
    for (var i = 0; i < segs.length; i++) {
      var seg = segs[i];
      if (!seg || seg === '.') continue;
      if (seg === '..') throw new Error('relativePath escapes workspace root');
      if (seg === '.git' || isSensitiveSegment(seg)) {
        throw new Error('relativePath references forbidden entry: ' + seg);
      }
      parts.push(seg);
    }
    if (parts.length === 0) throw new Error('relativePath must point to a .pdf file');
    var normalized = parts.join('/');
    if (!/\.pdf$/i.test(normalized)) {
      throw new Error('relativePath must end with .pdf');
    }
    return normalized;
  }

  function safePdfStem(relPath) {
    var norm = validatePdfRelPath(relPath);
    var base = norm.split('/').pop() || 'doc.pdf';
    var rawStem = base.replace(/\.pdf$/i, '');
    var cleaned = rawStem.replace(/[^a-zA-Z0-9._-]+/g, '-').replace(/^[._-]+|[._-]+$/g, '');
    return (cleaned || 'doc').slice(0, 48);
  }

  function computeSidecarPath(relPath) {
    var norm = validatePdfRelPath(relPath);
    var stem = safePdfStem(norm);
    var digest12 = sha256Hex(norm).slice(0, 12);
    return '.codync/pdf-annotations/' + stem + '-' + digest12 + '.annotations.json';
  }

  function computeReportPaths(relPath) {
    var norm = validatePdfRelPath(relPath);
    var stem = safePdfStem(norm);
    return {
      markdown: '.codync/pdf-annotations/' + stem + '-review.md',
      html: '.codync/pdf-annotations/' + stem + '-review.html',
    };
  }

  function computeKvKey(groupId, relPath) {
    var norm = validatePdfRelPath(relPath);
    var gid = String(groupId || 'default').trim() || 'default';
    return 'pdfann.' + sha256Hex(gid + '\0' + norm).slice(0, 24);
  }

  function clamp01(n) {
    if (typeof n !== 'number' || !Number.isFinite(n)) return 0;
    if (n < 0) return 0;
    if (n > 1) return 1;
    return n;
  }

  function clampNormalizedRect(rect) {
    if (!Array.isArray(rect) || rect.length !== 4) {
      throw new Error('rect must be [x, y, w, h]');
    }
    var x = clamp01(Number(rect[0]));
    var y = clamp01(Number(rect[1]));
    var w = Number(rect[2]);
    var h = Number(rect[3]);
    if (!Number.isFinite(w) || !Number.isFinite(h) || w <= 0 || h <= 0) {
      throw new Error('rect width and height must be > 0');
    }
    if (x >= 1) x = 0.99;
    if (y >= 1) y = 0.99;
    w = Math.min(w, Math.max(0.0001, 1 - x));
    h = Math.min(h, Math.max(0.0001, 1 - y));
    return [
      Math.round(x * 1e6) / 1e6,
      Math.round(y * 1e6) / 1e6,
      Math.round(w * 1e6) / 1e6,
      Math.round(h * 1e6) / 1e6,
    ];
  }

  function normalizeRects(rects) {
    if (!Array.isArray(rects) || rects.length === 0) {
      return [[0.08, 0.08, 0.02, 0.02]];
    }
    var out = [];
    for (var i = 0; i < rects.length && i < 128; i++) {
      out.push(clampNormalizedRect(rects[i]));
    }
    return out;
  }

  function clientRectsToNormalized(clientRects, pageBox) {
    if (!pageBox || !Number.isFinite(pageBox.width) || !Number.isFinite(pageBox.height) || pageBox.width <= 0 || pageBox.height <= 0) {
      return [];
    }
    var list = [];
    for (var i = 0; i < clientRects.length; i++) {
      var r = clientRects[i];
      if (!r || r.width < 1 || r.height < 1) continue;
      var nx = (r.left - pageBox.left) / pageBox.width;
      var ny = (r.top - pageBox.top) / pageBox.height;
      var nw = r.width / pageBox.width;
      var nh = r.height / pageBox.height;
      if (nx + nw <= 0 || ny + nh <= 0 || nx >= 1 || ny >= 1) continue;
      var x = clamp01(nx);
      var y = clamp01(ny);
      var right = clamp01(nx + nw);
      var bottom = clamp01(ny + nh);
      var w = right - x;
      var h = bottom - y;
      if (w >= 0.001 && h >= 0.001) {
        list.push(clampNormalizedRect([x, y, w, h]));
      }
    }
    return list;
  }

  function randomHexId(prefix) {
    if (typeof crypto !== 'undefined' && typeof crypto.getRandomValues === 'function') {
      var bytes = new Uint8Array(4);
      crypto.getRandomValues(bytes);
      var hex = '';
      for (var i = 0; i < bytes.length; i++) {
        hex += bytes[i].toString(16).padStart(2, '0');
      }
      return prefix + '-' + hex;
    }
    return prefix + '-' + Math.floor(Math.random() * 0xffffffff).toString(16).padStart(8, '0');
  }

  function normalizeReply(raw) {
    if (!raw || typeof raw !== 'object') return null;
    var text = typeof raw.text === 'string' ? raw.text.trim() : '';
    if (!text) return null;
    return {
      id: typeof raw.id === 'string' && raw.id.trim() ? raw.id.trim().slice(0, 64) : randomHexId('rep'),
      author: typeof raw.author === 'string' && raw.author.trim() ? raw.author.trim().slice(0, 128) : 'bot',
      text: text.slice(0, MAX_REPLY_LEN),
      createdAt: typeof raw.createdAt === 'number' && raw.createdAt >= 0 ? raw.createdAt : Date.now(),
    };
  }

  function normalizeAnnotation(raw) {
    if (!raw || typeof raw !== 'object') {
      throw new Error('annotation must be an object');
    }
    var page = Number.isInteger(raw.page) && raw.page >= 1 ? raw.page : 1;
    var kind = KINDS.indexOf(raw.kind) >= 0 ? raw.kind : 'note';
    var color = COLORS.indexOf(raw.color) >= 0 ? raw.color : 'amber';
    var status = STATUSES.indexOf(raw.status) >= 0 ? raw.status : 'open';
    var rects = normalizeRects(raw.rects);
    var quote = typeof raw.quote === 'string' ? raw.quote.trim().slice(0, MAX_QUOTE_LEN) : '';
    var comment = typeof raw.comment === 'string' ? raw.comment.trim().slice(0, MAX_COMMENT_LEN) : '';
    var author = typeof raw.author === 'string' && raw.author.trim() ? raw.author.trim().slice(0, 128) : 'user';
    var createdAt = typeof raw.createdAt === 'number' && raw.createdAt >= 0 ? raw.createdAt : Date.now();
    var updatedAt = typeof raw.updatedAt === 'number' && raw.updatedAt >= 0 ? raw.updatedAt : createdAt;
    var replies = [];
    if (Array.isArray(raw.replies)) {
      for (var i = 0; i < raw.replies.length && i < 200; i++) {
        var r = normalizeReply(raw.replies[i]);
        if (r) replies.push(r);
      }
    }
    return {
      id: typeof raw.id === 'string' && raw.id.trim() ? raw.id.trim().slice(0, 64) : randomHexId('ann'),
      page: page,
      kind: kind,
      rects: rects,
      quote: quote,
      comment: comment,
      color: color,
      author: author,
      status: status,
      createdAt: createdAt,
      updatedAt: updatedAt,
      replies: replies,
    };
  }

  function emptySidecar(groupId, relPath, opts) {
    var norm = validatePdfRelPath(relPath);
    var options = opts || {};
    return {
      schemaVersion: SCHEMA_VERSION,
      groupId: String(groupId || 'default'),
      relativePath: norm,
      sidecarPath: computeSidecarPath(norm),
      pdfSha256: typeof options.pdfSha256 === 'string' ? options.pdfSha256 : null,
      pageCount: Number.isInteger(options.pageCount) && options.pageCount >= 1 ? options.pageCount : null,
      updatedAt: Date.now(),
      updatedBy: 'system',
      annotations: [],
    };
  }

  function normalizeSidecar(raw, groupId, relPath) {
    var norm = validatePdfRelPath(relPath);
    if (!raw || typeof raw !== 'object') {
      return emptySidecar(groupId, norm);
    }
    var anns = [];
    var seen = Object.create(null);
    var list = Array.isArray(raw.annotations) ? raw.annotations : [];
    for (var i = 0; i < list.length && anns.length < MAX_ANNOTATIONS; i++) {
      try {
        var ann = normalizeAnnotation(list[i]);
        if (!seen[ann.id]) {
          seen[ann.id] = true;
          anns.push(ann);
        }
      } catch (_err) {
        // skip invalid annotation record
      }
    }
    var pdfSha = typeof raw.pdfSha256 === 'string' && /^[0-9a-f]{64}$/.test(raw.pdfSha256) ? raw.pdfSha256 : null;
    var pageCount = Number.isInteger(raw.pageCount) && raw.pageCount >= 1 ? raw.pageCount : null;
    return {
      schemaVersion: SCHEMA_VERSION,
      groupId: typeof raw.groupId === 'string' && raw.groupId.trim() ? raw.groupId.trim() : String(groupId || 'default'),
      relativePath: norm,
      sidecarPath: computeSidecarPath(norm),
      pdfSha256: pdfSha,
      pageCount: pageCount,
      updatedAt: typeof raw.updatedAt === 'number' && raw.updatedAt >= 0 ? raw.updatedAt : Date.now(),
      updatedBy: typeof raw.updatedBy === 'string' && raw.updatedBy.trim() ? raw.updatedBy.trim() : 'system',
      annotations: anns,
    };
  }

  function computeCounts(sidecar) {
    var anns = (sidecar && Array.isArray(sidecar.annotations)) ? sidecar.annotations : [];
    var openCount = 0;
    var resolvedCount = 0;
    for (var i = 0; i < anns.length; i++) {
      if (anns[i].status === 'resolved') resolvedCount++;
      else openCount++;
    }
    return {
      total: anns.length,
      openCount: openCount,
      resolvedCount: resolvedCount,
    };
  }

  function filterAnnotations(annotations, opts) {
    var options = opts || {};
    var status = options.status || 'all';
    var pageOnly = Boolean(options.pageOnly);
    var currentPage = Number.isInteger(options.currentPage) ? options.currentPage : null;
    var query = typeof options.query === 'string' ? options.query.trim().toLowerCase() : '';

    var out = [];
    for (var i = 0; i < (annotations || []).length; i++) {
      var a = annotations[i];
      if (!a) continue;
      if (status !== 'all' && a.status !== status) continue;
      if (pageOnly && currentPage !== null && a.page !== currentPage) continue;
      if (query) {
        var hay = ((a.quote || '') + '\n' + (a.comment || '') + '\n' + (a.id || '') + '\n' + (a.author || '')).toLowerCase();
        if (hay.indexOf(query) < 0) continue;
      }
      out.push(a);
    }
    out.sort(function (x, y) {
      if (x.page !== y.page) return x.page - y.page;
      if (x.createdAt !== y.createdAt) return x.createdAt - y.createdAt;
      return String(x.id).localeCompare(String(y.id));
    });
    return out;
  }

  function buildChatExcerptMessage(sidecar, annotationsToSend, mode) {
    var relPath = (sidecar && sidecar.relativePath) || 'document.pdf';
    var scPath = (sidecar && sidecar.sidecarPath) || computeSidecarPath(relPath);
    var list = Array.isArray(annotationsToSend) ? annotationsToSend : [];
    if (list.length === 0) {
      return '【PDF 批注同步】`' + relPath + '` 暂无待处理批注（Sidecar: `' + scPath + '`）。';
    }
    var header = mode === 'single'
      ? '【PDF 批注】`' + relPath + '`（Sidecar: `' + scPath + '`）'
      : '【PDF 批注汇总 · ' + list.length + ' 条】`' + relPath + '`（Sidecar: `' + scPath + '`）';
    var lines = [header, ''];
    for (var i = 0; i < list.length; i++) {
      var ann = list[i];
      var statusLabel = ann.status === 'resolved' ? '已解决' : '未解决';
      lines.push('- **p.' + ann.page + '** · `' + ann.id + '` · [' + statusLabel + '/' + ann.kind + ']');
      if (ann.quote) {
        lines.push('  > ' + String(ann.quote).replace(/\s+/g, ' ').trim());
      }
      if (ann.comment) {
        lines.push('  批注：' + String(ann.comment).trim());
      }
    }
    return lines.join('\n');
  }

  function escapeHtml(str) {
    return String(str || '')
      .replace(/&/g, '&amp;')
      .replace(/</g, '&lt;')
      .replace(/>/g, '&gt;')
      .replace(/"/g, '&quot;')
      .replace(/'/g, '&#39;');
  }

  function buildMarkdownReport(sidecar) {
    var counts = computeCounts(sidecar);
    var lines = [
      '# PDF 批注审阅报告 — ' + sidecar.relativePath,
      '',
      '- **群组/Bot**: `' + sidecar.groupId + '`',
      '- **Sidecar**: `' + sidecar.sidecarPath + '`',
      '- **总批注数**: ' + counts.total + '（未解决: ' + counts.openCount + ' / 已解决: ' + counts.resolvedCount + '）',
    ];
    if (sidecar.pageCount) lines.push('- **总页数**: ' + sidecar.pageCount);
    if (sidecar.pdfSha256) lines.push('- **原 PDF SHA-256**: `' + sidecar.pdfSha256 + '`');
    lines.push('');
    var sorted = filterAnnotations(sidecar.annotations, { status: 'all' });
    if (sorted.length === 0) {
      lines.push('_暂无批注记录。_', '');
      return lines.join('\n');
    }
    for (var i = 0; i < sorted.length; i++) {
      var ann = sorted[i];
      var badge = ann.status === 'resolved' ? '🟢 已解决' : '🟡 未解决';
      lines.push('## 第 ' + ann.page + ' 页 · `' + ann.id + '` · ' + badge + ' (' + ann.kind + ')');
      lines.push('');
      lines.push('- **作者**: `' + ann.author + '` · **颜色**: `' + ann.color + '`');
      if (ann.quote) {
        lines.push('', '> ' + ann.quote.replace(/\n/g, ' '));
      }
      if (ann.comment) {
        lines.push('', ann.comment);
      }
      if (Array.isArray(ann.replies) && ann.replies.length > 0) {
        lines.push('', '**回复线程：**');
        for (var j = 0; j < ann.replies.length; j++) {
          lines.push('- `' + ann.replies[j].author + '`: ' + ann.replies[j].text);
        }
      }
      lines.push('');
    }
    return lines.join('\n');
  }

  function buildHtmlReport(sidecar) {
    var counts = computeCounts(sidecar);
    var relEsc = escapeHtml(sidecar.relativePath);
    var groupEsc = escapeHtml(sidecar.groupId);
    var scEsc = escapeHtml(sidecar.sidecarPath);
    var shaEsc = escapeHtml(sidecar.pdfSha256 || '未计算');
    var sorted = filterAnnotations(sidecar.annotations, { status: 'all' });
    var cards = [];
    for (var i = 0; i < sorted.length; i++) {
      var ann = sorted[i];
      var stCls = ann.status === 'resolved' ? 'resolved' : 'open';
      var stTxt = ann.status === 'resolved' ? '已解决' : '未解决';
      var qHtml = ann.quote ? '<blockquote>' + escapeHtml(ann.quote) + '</blockquote>' : '';
      var repHtml = '';
      if (Array.isArray(ann.replies) && ann.replies.length > 0) {
        var rLis = [];
        for (var j = 0; j < ann.replies.length; j++) {
          rLis.push('<li><strong>' + escapeHtml(ann.replies[j].author) + '</strong>: ' + escapeHtml(ann.replies[j].text) + '</li>');
        }
        repHtml = '<ul class="replies">' + rLis.join('') + '</ul>';
      }
      cards.push(
        '<article class="card status-' + stCls + '">' +
        '<header class="card-head">' +
        '<span class="page-pill">第 ' + ann.page + ' 页</span>' +
        '<span class="kind-pill">' + escapeHtml(ann.kind) + '</span>' +
        '<span class="status-pill ' + stCls + '">' + stTxt + '</span>' +
        '<code>' + escapeHtml(ann.id) + '</code>' +
        '<span class="author">作者: ' + escapeHtml(ann.author) + '</span>' +
        '</header>' +
        qHtml +
        '<p class="comment">' + escapeHtml(ann.comment) + '</p>' +
        repHtml +
        '</article>'
      );
    }
    var bodyHtml = cards.length > 0 ? cards.join('\n') : '<p class="empty">暂无批注记录。</p>';
    return '<!DOCTYPE html>\n<html lang="zh-CN">\n<head>\n<meta charset="utf-8" />\n<meta name="viewport" content="width=device-width, initial-scale=1" />\n<title>PDF 批注审阅报告 — ' + relEsc + '</title>\n<style>\n:root{color-scheme:light dark;--bg:#f8fafc;--fg:#0f172a;--card:#fff;--border:#e2e8f0;--muted:#475569;--open:#b45309;--open-bg:#fef3c7;--res:#047857;--res-bg:#d1fae5}@media(prefers-color-scheme:dark){:root{--bg:#0b1120;--fg:#e2e8f0;--card:#111827;--border:#1f2937;--muted:#94a3b8;--open:#fbbf24;--open-bg:#451a03;--res:#34d399;--res-bg:#064e3b}}*{box-sizing:border-box}body{margin:0;padding:24px;font-family:-apple-system,BlinkMacSystemFont,"Segoe UI",Roboto,sans-serif;background:var(--bg);color:var(--fg);line-height:1.55}.wrap{max-width:920px;margin:0 auto}.summary,.card{background:var(--card);border:1px solid var(--border);border-radius:10px;padding:16px;margin-bottom:14px}.summary h1{margin:0 0 8px;font-size:20px}.meta{display:flex;flex-wrap:wrap;gap:12px;font-size:13px;color:var(--muted)}.card-head{display:flex;flex-wrap:wrap;gap:8px;align-items:center;margin-bottom:8px;font-size:12px}.page-pill{background:#e0f2fe;color:#0369a1;padding:2px 8px;border-radius:999px;font-weight:600}.kind-pill{background:var(--border);padding:2px 8px;border-radius:999px}.status-pill.open{background:var(--open-bg);color:var(--open);padding:2px 8px;border-radius:999px;font-weight:600}.status-pill.resolved{background:var(--res-bg);color:var(--res);padding:2px 8px;border-radius:999px;font-weight:600}.author{margin-left:auto;color:var(--muted)}blockquote{margin:0 0 8px;padding:8px 12px;border-left:3px solid #f59e0b;background:rgba(245,158,11,.08);white-space:pre-wrap}.comment{margin:0;white-space:pre-wrap}.replies{margin:10px 0 0;padding-left:18px;font-size:13px;color:var(--muted)}\n</style>\n</head>\n<body>\n<div class="wrap">\n<section class="summary"><h1>PDF 批注审阅报告 — ' + relEsc + '</h1><div class="meta"><span>群组/Bot: <code>' + groupEsc + '</code></span><span>总批注: <strong>' + counts.total + '</strong></span><span>未解决: <strong>' + counts.openCount + '</strong></span><span>已解决: <strong>' + counts.resolvedCount + '</strong></span><span>Sidecar: <code>' + scEsc + '</code></span><span>PDF SHA-256: <code>' + shaEsc + '</code></span></div></section>\n' + bodyHtml + '\n</div>\n</body>\n</html>\n';
  }

  function decodeBase64ToBytes(b64) {
    if (typeof b64 !== 'string') {
      throw new Error('binary payload `data` must be a base64 string');
    }
    var cleaned = b64.replace(/\s+/g, '');
    if (typeof Buffer !== 'undefined' && typeof Buffer.from === 'function') {
      var buf = Buffer.from(cleaned, 'base64');
      if (buf.byteLength > MAX_BRIDGE_BINARY_BYTES) {
        var errBuf = new Error('PDF exceeds 16 MiB bridge binary limit');
        errBuf.status = 413;
        throw errBuf;
      }
      return new Uint8Array(buf.buffer, buf.byteOffset, buf.byteLength);
    }
    var bin = atob(cleaned);
    if (bin.length > MAX_BRIDGE_BINARY_BYTES) {
      var err = new Error('PDF exceeds 16 MiB bridge binary limit');
      err.status = 413;
      throw err;
    }
    var bytes = new Uint8Array(bin.length);
    for (var i = 0; i < bin.length; i++) {
      bytes[i] = bin.charCodeAt(i);
    }
    return bytes;
  }

  function unwrapReadBinary(res) {
    if (!res || typeof res !== 'object' || typeof res.data !== 'string') {
      throw new Error('workspace.readBinary response must contain base64 `data` field');
    }
    if (res.encoding && res.encoding !== 'base64') {
      throw new Error('unsupported binary encoding: ' + String(res.encoding));
    }
    if (typeof res.bytes === 'number' && res.bytes > MAX_BRIDGE_BINARY_BYTES) {
      var err = new Error('PDF file exceeds 16 MiB Desktop Bridge read limit');
      err.status = 413;
      throw err;
    }
    var bytes = decodeBase64ToBytes(res.data);
    return {
      botId: res.botId || null,
      relativePath: res.relativePath || null,
      bytes: bytes,
      byteLength: typeof res.bytes === 'number' ? res.bytes : bytes.byteLength,
    };
  }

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
    if (typeof res === 'object' && typeof res.found === 'boolean' && !('schemaVersion' in res)) {
      return res.found ? (res.value !== undefined ? res.value : null) : null;
    }
    return res;
  }

  function unwrapPluginCall(res) {
    if (res && typeof res === 'object' && 'result' in res && typeof res.html !== 'string' && !('ok' in res)) {
      return res.result;
    }
    return res;
  }

  function classifyBridgeError(err) {
    var status = err && typeof err.status === 'number' ? err.status : 0;
    var msg = err && err.message ? String(err.message) : String(err || '');
    var lower = msg.toLowerCase();
    if (status === 413 || lower.indexOf('16 mib') >= 0 || lower.indexOf('payload too large') >= 0 || lower.indexOf('binary read limit') >= 0) {
      return { code: 'too_large', status: 413, message: '文件超过 16 MiB Bridge 二进制读取上限，请压缩或拆分后预览。' };
    }
    if (status === 404 || lower.indexOf('not found') >= 0 || lower.indexOf('enoent') >= 0) {
      return { code: 'not_found', status: 404, message: '未找到目标文件或目录。' };
    }
    if (status === 403 || lower.indexOf('forbidden') >= 0 || lower.indexOf('symlink') >= 0) {
      return { code: 'forbidden', status: 403, message: msg || '路径权限受限或拒绝访问。' };
    }
    return { code: 'error', status: status || 500, message: msg || '未知错误' };
  }

  return {
    SCHEMA_VERSION: SCHEMA_VERSION,
    MAX_BRIDGE_BINARY_BYTES: MAX_BRIDGE_BINARY_BYTES,
    KINDS: KINDS,
    COLORS: COLORS,
    STATUSES: STATUSES,
    sha256Hex: sha256Hex,
    validatePdfRelPath: validatePdfRelPath,
    safePdfStem: safePdfStem,
    computeSidecarPath: computeSidecarPath,
    computeReportPaths: computeReportPaths,
    computeKvKey: computeKvKey,
    clampNormalizedRect: clampNormalizedRect,
    normalizeRects: normalizeRects,
    clientRectsToNormalized: clientRectsToNormalized,
    normalizeAnnotation: normalizeAnnotation,
    emptySidecar: emptySidecar,
    normalizeSidecar: normalizeSidecar,
    computeCounts: computeCounts,
    filterAnnotations: filterAnnotations,
    buildChatExcerptMessage: buildChatExcerptMessage,
    buildMarkdownReport: buildMarkdownReport,
    buildHtmlReport: buildHtmlReport,
    decodeBase64ToBytes: decodeBase64ToBytes,
    unwrapReadBinary: unwrapReadBinary,
    unwrapBotsList: unwrapBotsList,
    unwrapWorkspacesList: unwrapWorkspacesList,
    unwrapStorageGet: unwrapStorageGet,
    unwrapPluginCall: unwrapPluginCall,
    classifyBridgeError: classifyBridgeError,
  };
}));
