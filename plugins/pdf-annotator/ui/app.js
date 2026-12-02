(function (root) {
  'use strict';

  var M = (typeof window !== 'undefined' && window.PdfAnnotatorModel) ||
    (typeof require === 'function' ? require('./annotator.js') : null);
  var POLL_INTERVAL_MS = 5000;

  function indexWorkspaces(wsList) {
    var map = Object.create(null);
    for (var i = 0; i < (wsList || []).length; i++) {
      var ws = wsList[i];
      if (ws && ws.botId) map[ws.botId] = ws;
    }
    return map;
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
      if (bots[i] && hasBoundProjectInMap(workspacesById, bots[i].id)) return bots[i].id;
    }
    for (var j = 0; j < bots.length; j++) {
      if (bots[j] && bots[j].kind === 'group') return bots[j].id;
    }
    if (bots.length > 0 && bots[0]) return bots[0].id;
    var keys = workspacesById ? Object.keys(workspacesById) : [];
    return keys.length > 0 ? keys[0] : 'default';
  }

  async function fetchRosterWithApi(api, isInitial) {
    if (!api) {
      return { bots: [], workspacesById: Object.create(null), activeBotId: null };
    }
    var botsP = api.host && typeof api.host.getBots === 'function'
      ? api.host.getBots().catch(function () { return []; })
      : Promise.resolve([]);
    var wsP = api.workspaces && typeof api.workspaces.list === 'function'
      ? api.workspaces.list().catch(function () { return []; })
      : Promise.resolve([]);
    var ctxP = isInitial && api.host && typeof api.host.getActiveContext === 'function'
      ? api.host.getActiveContext().catch(function () { return { activeBotId: null }; })
      : Promise.resolve(null);

    var res = await Promise.all([botsP, wsP, ctxP]);
    var bots = M.unwrapBotsList(res[0]);
    var workspacesById = indexWorkspaces(M.unwrapWorkspacesList(res[1]));
    var activeBotId = res[2] && res[2].activeBotId ? res[2].activeBotId : null;
    return { bots: bots, workspacesById: workspacesById, activeBotId: activeBotId };
  }

  function isNotFoundErr(err) {
    return M.classifyBridgeError(err).code === 'not_found';
  }

  async function scanWorkspacePdfsWithApi(api, workspacesById, groupId) {
    if (!api || !hasBoundProjectInMap(workspacesById, groupId) || !api.workspace || typeof api.workspace.listFiles !== 'function') {
      return [];
    }
    try {
      var res = await api.workspace.listFiles({ botId: groupId, extensions: ['pdf'], maxDepth: 5 });
      var files = res && Array.isArray(res.files) ? res.files : [];
      return files.filter(function (f) {
        return f && typeof f.relativePath === 'string' && /\.pdf$/i.test(f.relativePath);
      }).map(function (f) {
        var size = typeof f.size === 'number' ? f.size : 0;
        return {
          relativePath: f.relativePath,
          size: size,
          tooLargeForBridge: size > M.MAX_BRIDGE_BINARY_BYTES,
        };
      });
    } catch (err) {
      if (isNotFoundErr(err)) return [];
      throw err;
    }
  }

  async function scanWorkspaceSidecarsWithApi(api, workspacesById, groupId) {
    if (!api || !hasBoundProjectInMap(workspacesById, groupId) || !api.workspace || typeof api.workspace.listFiles !== 'function') {
      return [];
    }
    try {
      var res = await api.workspace.listFiles({
        botId: groupId,
        prefix: '.codync/pdf-annotations',
        extensions: ['json'],
        maxDepth: 2,
      });
      var files = res && Array.isArray(res.files) ? res.files : [];
      return files.filter(function (f) {
        return f && typeof f.relativePath === 'string' && /\.annotations\.json$/i.test(f.relativePath);
      });
    } catch (err) {
      if (isNotFoundErr(err)) return [];
      throw err;
    }
  }

  async function loadPdfBinaryWithApi(api, groupId, relativePath) {
    var normPath = M.validatePdfRelPath(relativePath);
    if (!api || !api.workspace || typeof api.workspace.readBinary !== 'function') {
      throw new Error('workspace.readBinary bridge method is unavailable');
    }
    var raw = await api.workspace.readBinary({ botId: groupId, relativePath: normPath });
    return M.unwrapReadBinary(raw);
  }

  async function loadSidecarWithApi(api, workspacesById, groupId, relativePath) {
    var normPath = M.validatePdfRelPath(relativePath);
    var sidecarPath = M.computeSidecarPath(normPath);
    if (api && hasBoundProjectInMap(workspacesById, groupId) && api.workspace && typeof api.workspace.readText === 'function') {
      try {
        var res = await api.workspace.readText({ botId: groupId, relativePath: sidecarPath });
        var parsed = res && typeof res.content === 'string' && res.content.trim() ? JSON.parse(res.content) : null;
        return { storageKind: 'workspace', sidecar: M.normalizeSidecar(parsed, groupId, normPath) };
      } catch (err) {
        if (isNotFoundErr(err)) {
          return { storageKind: 'workspace', sidecar: M.emptySidecar(groupId, normPath) };
        }
        throw err;
      }
    }
    if (api && api.storage && typeof api.storage.get === 'function') {
      var kvKey = M.computeKvKey(groupId, normPath);
      var kvRaw = M.unwrapStorageGet(await api.storage.get(kvKey));
      return { storageKind: 'kv', sidecar: M.normalizeSidecar(kvRaw, groupId, normPath) };
    }
    return { storageKind: 'kv', sidecar: M.emptySidecar(groupId, normPath) };
  }

  async function saveSidecarWithApi(api, workspacesById, groupId, sidecar) {
    var norm = M.normalizeSidecar(sidecar, groupId, sidecar.relativePath);
    if (api && hasBoundProjectInMap(workspacesById, groupId) && api.workspace && typeof api.workspace.writeText === 'function') {
      await api.workspace.writeText({
        botId: groupId,
        relativePath: norm.sidecarPath,
        content: JSON.stringify(norm, null, 2) + '\n',
      });
      return { storageKind: 'workspace', sidecar: norm };
    }
    if (api && api.storage && typeof api.storage.set === 'function') {
      await api.storage.set(M.computeKvKey(groupId, norm.relativePath), norm);
      return { storageKind: 'kv', sidecar: norm };
    }
    throw new Error('No writable storage bridge available');
  }

  async function addAnnotationWithApi(api, workspacesById, groupId, relativePath, input) {
    var loaded = await loadSidecarWithApi(api, workspacesById, groupId, relativePath);
    var sidecar = loaded.sidecar;
    var ts = Date.now();
    var ann = M.normalizeAnnotation({
      page: input.page,
      kind: input.kind || 'note',
      rects: input.rects,
      quote: input.quote || '',
      comment: input.comment || '',
      color: input.color || 'amber',
      author: input.author || 'user',
      status: 'open',
      createdAt: ts,
      updatedAt: ts,
      replies: [],
    });
    if (Number.isInteger(input.pageCount) && input.pageCount >= 1) {
      sidecar.pageCount = input.pageCount;
    }
    sidecar.annotations.push(ann);
    sidecar.updatedAt = ts;
    sidecar.updatedBy = ann.author;
    var saved = await saveSidecarWithApi(api, workspacesById, groupId, sidecar);
    return { storageKind: saved.storageKind, annotation: ann, sidecar: saved.sidecar };
  }

  async function resolveAnnotationWithApi(api, workspacesById, groupId, relativePath, params) {
    var loaded = await loadSidecarWithApi(api, workspacesById, groupId, relativePath);
    var sidecar = loaded.sidecar;
    var ts = Date.now();
    var target = null;
    for (var i = 0; i < sidecar.annotations.length; i++) {
      if (sidecar.annotations[i].id === params.id) {
        target = sidecar.annotations[i];
        break;
      }
    }
    if (!target) {
      var err = new Error('annotation not found: ' + String(params.id));
      err.status = 404;
      throw err;
    }
    if (params.status === 'open' || params.status === 'resolved') {
      target.status = params.status;
    }
    target.updatedAt = ts;
    var replyText = typeof params.reply === 'string' ? params.reply.trim() : '';
    if (replyText) {
      target.replies.push({
        id: 'rep-' + Math.random().toString(16).slice(2, 10),
        author: params.author || 'user',
        text: replyText,
        createdAt: ts,
      });
    }
    sidecar.updatedAt = ts;
    sidecar.updatedBy = params.author || 'user';
    var saved = await saveSidecarWithApi(api, workspacesById, groupId, sidecar);
    return { storageKind: saved.storageKind, annotation: target, sidecar: saved.sidecar };
  }

  async function deleteAnnotationWithApi(api, workspacesById, groupId, relativePath, id) {
    var loaded = await loadSidecarWithApi(api, workspacesById, groupId, relativePath);
    var sidecar = loaded.sidecar;
    sidecar.annotations = sidecar.annotations.filter(function (a) { return a.id !== id; });
    sidecar.updatedAt = Date.now();
    sidecar.updatedBy = 'user';
    return await saveSidecarWithApi(api, workspacesById, groupId, sidecar);
  }

  async function exportReportWithApi(api, workspacesById, groupId, sidecar, format) {
    var fmt = format === 'html' ? 'html' : 'markdown';
    var paths = M.computeReportPaths(sidecar.relativePath);
    var relPath = fmt === 'html' ? paths.html : paths.markdown;
    var content = null;

    if (api && api.plugin && typeof api.plugin.call === 'function') {
      try {
        var rpcMethod = fmt === 'html' ? 'pdf.exportHtml' : 'pdf.exportMarkdown';
        var rpcRes = M.unwrapPluginCall(await api.plugin.call(rpcMethod, { groupId: groupId, sidecar: sidecar }));
        if (rpcRes && typeof rpcRes.content === 'string') {
          content = rpcRes.content;
        }
      } catch (_err) {
        content = null;
      }
    }
    if (!content) {
      content = fmt === 'html' ? M.buildHtmlReport(sidecar) : M.buildMarkdownReport(sidecar);
    }

    var written = false;
    if (api && hasBoundProjectInMap(workspacesById, groupId) && api.workspace && typeof api.workspace.writeText === 'function') {
      await api.workspace.writeText({ botId: groupId, relativePath: relPath, content: content });
      written = true;
      if (api.ui && typeof api.ui.openWorkspaceFile === 'function') {
        await api.ui.openWorkspaceFile({ botId: groupId, relativePath: relPath }).catch(function () {});
      }
    }
    return { ok: true, format: fmt, relativePath: relPath, content: content, written: written };
  }

  async function sendExcerptToChatWithApi(api, groupId, sidecar, annotationsToSend, mode, directSend) {
    var text = M.buildChatExcerptMessage(sidecar, annotationsToSend, mode);
    if (!api || !api.ui) throw new Error('UI bridge is unavailable');
    if (directSend && typeof api.ui.sendMessage === 'function') {
      return await api.ui.sendMessage({ botId: groupId, text: text });
    }
    if (typeof api.ui.draftMessage === 'function') {
      return await api.ui.draftMessage({ botId: groupId, text: text });
    }
    throw new Error('ui.draftMessage bridge method is unavailable');
  }

  // ---- Browser UI Controller ----
  if (typeof document !== 'undefined') {
    var state = {
      api: typeof window !== 'undefined' ? window.codync : null,
      pdfjsLib: null,
      bots: [],
      workspacesById: Object.create(null),
      groupId: 'default',
      pdfFiles: [],
      activePdfPath: null,
      sidecar: null,
      storageKind: 'workspace',
      pdfDoc: null,
      pdfLoadTask: null,
      renderTask: null,
      textLayer: null,
      pageNum: 1,
      pageCount: 0,
      scaleMode: 'fit',
      toolMode: 'select',
      activeColor: 'amber',
      statusFilter: 'all',
      pageOnly: false,
      searchQuery: '',
      selectedAnnId: null,
      pendingSelection: null,
      dragStart: null,
      theme: 'light',
      pollTimer: null,
    };

    function qs(id) { return document.getElementById(id); }

    function setBanner(kind, text) {
      var el = qs('statusBanner');
      if (!el) return;
      if (!text) {
        el.hidden = true;
        el.textContent = '';
        el.className = 'banner';
        return;
      }
      el.hidden = false;
      el.textContent = text;
      el.className = 'banner banner-' + (kind || 'info');
    }

    function applyTheme(theme) {
      var resolved = theme === 'dark' ? 'dark' : 'light';
      state.theme = resolved;
      document.documentElement.setAttribute('data-theme', resolved);
      var btn = qs('themeToggleBtn');
      if (btn) btn.textContent = resolved === 'dark' ? '浅色主题' : '深色主题';
    }

    async function destroyPdfResources() {
      if (state.textLayer && typeof state.textLayer.cancel === 'function') {
        try { state.textLayer.cancel(); } catch (_e) {}
      }
      state.textLayer = null;
      if (state.renderTask && typeof state.renderTask.cancel === 'function') {
        try { state.renderTask.cancel(); } catch (_e) {}
      }
      state.renderTask = null;
      if (state.pdfDoc && typeof state.pdfDoc.destroy === 'function') {
        try { await state.pdfDoc.destroy(); } catch (_e) {}
      }
      state.pdfDoc = null;
      if (state.pdfLoadTask && typeof state.pdfLoadTask.destroy === 'function') {
        try { await state.pdfLoadTask.destroy(); } catch (_e) {}
      }
      state.pdfLoadTask = null;
      var canvas = qs('pdfCanvas');
      if (canvas) {
        canvas.width = 0;
        canvas.height = 0;
      }
      var tl = qs('textLayer');
      if (tl) tl.innerHTML = '';
      var ov = qs('annotationOverlay');
      if (ov) ov.innerHTML = '';
    }

    async function ensurePdfJsLoaded() {
      if (state.pdfjsLib) return state.pdfjsLib;
      var mod = await import('./vendor/pdf.min.mjs');
      mod.GlobalWorkerOptions.workerSrc = './vendor/pdf.worker.min.mjs';
      state.pdfjsLib = mod;
      return mod;
    }

    function renderGroupSelector() {
      var sel = qs('groupSelect');
      if (!sel) return;
      sel.innerHTML = '';
      var list = state.bots.length > 0 ? state.bots : [{ id: state.groupId, name: state.groupId, kind: 'group' }];
      for (var i = 0; i < list.length; i++) {
        var b = list[i];
        var opt = document.createElement('option');
        opt.value = b.id;
        var bound = hasBoundProjectInMap(state.workspacesById, b.id) ? ' [工作区]' : ' [KV]';
        opt.textContent = (b.name || b.id) + bound;
        if (b.id === state.groupId) opt.selected = true;
        sel.appendChild(opt);
      }
    }

    function renderPdfList() {
      var sel = qs('pdfSelect');
      if (!sel) return;
      sel.innerHTML = '';
      if (state.pdfFiles.length === 0) {
        var emptyOpt = document.createElement('option');
        emptyOpt.value = '';
        emptyOpt.textContent = hasBoundProjectInMap(state.workspacesById, state.groupId)
          ? '工作区暂无 .pdf 文件'
          : '当前 Bot 未绑定工作区';
        sel.appendChild(emptyOpt);
        return;
      }
      for (var i = 0; i < state.pdfFiles.length; i++) {
        var f = state.pdfFiles[i];
        var opt = document.createElement('option');
        opt.value = f.relativePath;
        var kb = Math.max(1, Math.round(f.size / 1024));
        var sizeLabel = f.size >= 1024 * 1024 ? (f.size / (1024 * 1024)).toFixed(1) + ' MiB' : kb + ' KiB';
        opt.textContent = f.relativePath + ' (' + sizeLabel + (f.tooLargeForBridge ? ' · >16MiB受限' : '') + ')';
        if (f.relativePath === state.activePdfPath) opt.selected = true;
        sel.appendChild(opt);
      }
    }

    function renderOverlayAnnotations() {
      var ov = qs('annotationOverlay');
      if (!ov) return;
      ov.innerHTML = '';
      if (!state.sidecar) return;
      var pageAnns = M.filterAnnotations(state.sidecar.annotations, {
        status: 'all',
        pageOnly: true,
        currentPage: state.pageNum,
      });
      for (var i = 0; i < pageAnns.length; i++) {
        var ann = pageAnns[i];
        for (var rIdx = 0; rIdx < ann.rects.length; rIdx++) {
          var rect = ann.rects[rIdx];
          var box = document.createElement('button');
          box.type = 'button';
          box.className = 'ann-box kind-' + ann.kind + ' color-' + ann.color +
            (ann.status === 'resolved' ? ' is-resolved' : '') +
            (ann.id === state.selectedAnnId ? ' is-selected' : '');
          box.style.left = (rect[0] * 100) + '%';
          box.style.top = (rect[1] * 100) + '%';
          box.style.width = (rect[2] * 100) + '%';
          box.style.height = (rect[3] * 100) + '%';
          box.title = ann.comment || ann.quote || ann.id;
          box.setAttribute('data-ann-id', ann.id);
          if (ann.kind === 'note' && rIdx === 0) {
            box.textContent = '📌';
          }
          (function (aid) {
            box.addEventListener('click', function (ev) {
              ev.stopPropagation();
              state.selectedAnnId = aid;
              renderOverlayAnnotations();
              renderSidebarAnnotations();
            });
          }(ann.id));
          ov.appendChild(box);
        }
      }
    }

    function renderSidebarAnnotations() {
      var listEl = qs('annotationsList');
      var countsEl = qs('countsSummary');
      if (!listEl) return;
      if (!state.sidecar) {
        if (countsEl) countsEl.textContent = '未加载 PDF';
        listEl.innerHTML = '<div class="empty-state">请选择工作区 PDF 开始阅读与批注。</div>';
        return;
      }
      var counts = M.computeCounts(state.sidecar);
      if (countsEl) {
        countsEl.textContent = '共 ' + counts.total + ' 条 · 未解决 ' + counts.openCount + ' · 已解决 ' + counts.resolvedCount + ' · 存储: ' + state.storageKind;
      }
      var filtered = M.filterAnnotations(state.sidecar.annotations, {
        status: state.statusFilter,
        pageOnly: state.pageOnly,
        currentPage: state.pageNum,
        query: state.searchQuery,
      });
      listEl.innerHTML = '';
      if (filtered.length === 0) {
        listEl.innerHTML = '<div class="empty-state">当前筛选条件下暂无批注。</div>';
        return;
      }
      for (var i = 0; i < filtered.length; i++) {
        var ann = filtered[i];
        var card = document.createElement('article');
        card.className = 'ann-card status-' + ann.status + ' color-' + ann.color + (ann.id === state.selectedAnnId ? ' is-selected' : '');

        var head = document.createElement('div');
        head.className = 'ann-card-head';
        var pageBtn = document.createElement('button');
        pageBtn.type = 'button';
        pageBtn.className = 'pill page-jump';
        pageBtn.textContent = 'p.' + ann.page;
        (function (annRef) {
          pageBtn.addEventListener('click', function () {
            state.selectedAnnId = annRef.id;
            if (state.pageNum !== annRef.page) {
              state.pageNum = annRef.page;
              renderCurrentPage();
            } else {
              renderOverlayAnnotations();
              renderSidebarAnnotations();
            }
          });
        }(ann));

        var kindSpan = document.createElement('span');
        kindSpan.className = 'pill';
        kindSpan.textContent = ann.kind;

        var statusSpan = document.createElement('span');
        statusSpan.className = 'pill status-pill-' + ann.status;
        statusSpan.textContent = ann.status === 'resolved' ? '已解决' : '未解决';

        var idSpan = document.createElement('code');
        idSpan.className = 'ann-id';
        idSpan.textContent = ann.id;

        head.appendChild(pageBtn);
        head.appendChild(kindSpan);
        head.appendChild(statusSpan);
        head.appendChild(idSpan);
        card.appendChild(head);

        if (ann.quote) {
          var bq = document.createElement('blockquote');
          bq.className = 'ann-quote';
          bq.textContent = ann.quote;
          card.appendChild(bq);
        }
        var commentEl = document.createElement('p');
        commentEl.className = 'ann-comment';
        commentEl.textContent = ann.comment;
        card.appendChild(commentEl);

        if (ann.replies && ann.replies.length > 0) {
          var repList = document.createElement('ul');
          repList.className = 'ann-replies';
          for (var j = 0; j < ann.replies.length; j++) {
            var li = document.createElement('li');
            li.textContent = ann.replies[j].author + ': ' + ann.replies[j].text;
            repList.appendChild(li);
          }
          card.appendChild(repList);
        }

        var actions = document.createElement('div');
        actions.className = 'ann-card-actions';

        var toggleBtn = document.createElement('button');
        toggleBtn.type = 'button';
        toggleBtn.className = 'btn-xs';
        toggleBtn.textContent = ann.status === 'resolved' ? '重新打开' : '标记已解决';
        (function (annRef) {
          toggleBtn.addEventListener('click', async function () {
            var nextStatus = annRef.status === 'resolved' ? 'open' : 'resolved';
            var res = await resolveAnnotationWithApi(state.api, state.workspacesById, state.groupId, state.activePdfPath, {
              id: annRef.id,
              status: nextStatus,
            });
            state.sidecar = res.sidecar;
            renderOverlayAnnotations();
            renderSidebarAnnotations();
          });
        }(ann));

        var replyBtn = document.createElement('button');
        replyBtn.type = 'button';
        replyBtn.className = 'btn-xs';
        replyBtn.textContent = '回复';
        (function (annRef, cardRef) {
          replyBtn.addEventListener('click', function () {
            var existing = cardRef.querySelector('.reply-inline');
            if (existing) { existing.remove(); return; }
            var box = document.createElement('div');
            box.className = 'reply-inline';
            var inp = document.createElement('input');
            inp.type = 'text';
            inp.placeholder = '输入回复并保存...';
            var sendB = document.createElement('button');
            sendB.type = 'button';
            sendB.className = 'btn-xs btn-primary';
            sendB.textContent = '提交';
            sendB.addEventListener('click', async function () {
              if (!inp.value.trim()) return;
              var res = await resolveAnnotationWithApi(state.api, state.workspacesById, state.groupId, state.activePdfPath, {
                id: annRef.id,
                status: annRef.status,
                reply: inp.value.trim(),
              });
              state.sidecar = res.sidecar;
              renderSidebarAnnotations();
            });
            box.appendChild(inp);
            box.appendChild(sendB);
            cardRef.appendChild(box);
            inp.focus();
          });
        }(ann, card));

        var chatBtn = document.createElement('button');
        chatBtn.type = 'button';
        chatBtn.className = 'btn-xs';
        chatBtn.textContent = '发到群聊';
        (function (annRef) {
          chatBtn.addEventListener('click', async function () {
            await sendExcerptToChatWithApi(state.api, state.groupId, state.sidecar, [annRef], 'single', false);
            setBanner('info', '已将批注 ' + annRef.id + ' 填入群聊输入框。');
          });
        }(ann));

        var delBtn = document.createElement('button');
        delBtn.type = 'button';
        delBtn.className = 'btn-xs btn-danger';
        delBtn.textContent = '删除';
        (function (annRef) {
          delBtn.addEventListener('click', async function () {
            var res = await deleteAnnotationWithApi(state.api, state.workspacesById, state.groupId, state.activePdfPath, annRef.id);
            state.sidecar = res.sidecar;
            if (state.selectedAnnId === annRef.id) state.selectedAnnId = null;
            renderOverlayAnnotations();
            renderSidebarAnnotations();
          });
        }(ann));

        actions.appendChild(toggleBtn);
        actions.appendChild(replyBtn);
        actions.appendChild(chatBtn);
        actions.appendChild(delBtn);
        card.appendChild(actions);

        (function (annRef) {
          card.addEventListener('click', function (ev) {
            if (ev.target && ev.target.tagName === 'BUTTON' || ev.target.tagName === 'INPUT') return;
            state.selectedAnnId = annRef.id;
            if (state.pageNum !== annRef.page) {
              state.pageNum = annRef.page;
              renderCurrentPage();
            } else {
              renderOverlayAnnotations();
              renderSidebarAnnotations();
            }
          });
        }(ann));

        listEl.appendChild(card);
      }
    }

    async function renderCurrentPage() {
      var indicator = qs('pageIndicator');
      if (!state.pdfDoc) {
        if (indicator) indicator.textContent = '0 / 0';
        return;
      }
      if (state.pageNum < 1) state.pageNum = 1;
      if (state.pageNum > state.pageCount) state.pageNum = state.pageCount;
      if (indicator) indicator.textContent = state.pageNum + ' / ' + state.pageCount;
      var pageInput = qs('pageJumpInput');
      if (pageInput) pageInput.value = String(state.pageNum);

      if (state.textLayer && typeof state.textLayer.cancel === 'function') {
        try { state.textLayer.cancel(); } catch (_e) {}
      }
      if (state.renderTask && typeof state.renderTask.cancel === 'function') {
        try { state.renderTask.cancel(); } catch (_e) {}
      }

      var page = await state.pdfDoc.getPage(state.pageNum);
      var baseViewport = page.getViewport({ scale: 1 });
      var stage = qs('viewerStage');
      var targetScale = 1.25;
      if (state.scaleMode === 'fit' && stage) {
        var availW = Math.max(320, stage.clientWidth - 40);
        targetScale = Math.max(0.5, Math.min(2.5, availW / baseViewport.width));
      } else {
        var parsed = parseFloat(state.scaleMode);
        if (Number.isFinite(parsed) && parsed > 0) targetScale = parsed;
      }

      var viewport = page.getViewport({ scale: targetScale });
      var dpr = Math.min(window.devicePixelRatio || 1, 2);
      var canvas = qs('pdfCanvas');
      var pageWrap = qs('pageContainer');
      var textLayerDiv = qs('textLayer');
      var overlayDiv = qs('annotationOverlay');
      if (!canvas || !pageWrap || !textLayerDiv || !overlayDiv) return;

      pageWrap.style.width = Math.round(viewport.width) + 'px';
      pageWrap.style.height = Math.round(viewport.height) + 'px';
      canvas.width = Math.floor(viewport.width * dpr);
      canvas.height = Math.floor(viewport.height * dpr);
      canvas.style.width = Math.round(viewport.width) + 'px';
      canvas.style.height = Math.round(viewport.height) + 'px';

      var ctx = canvas.getContext('2d');
      var transform = dpr !== 1 ? [dpr, 0, 0, dpr, 0, 0] : null;
      state.renderTask = page.render({ canvasContext: ctx, viewport: viewport, transform: transform });
      await state.renderTask.promise;

      textLayerDiv.innerHTML = '';
      textLayerDiv.style.setProperty('--scale-factor', String(viewport.scale));
      var tl = new state.pdfjsLib.TextLayer({
        textContentSource: page.streamTextContent(),
        container: textLayerDiv,
        viewport: viewport,
      });
      state.textLayer = tl;
      await tl.render();

      renderOverlayAnnotations();
      renderSidebarAnnotations();
    }

    function openPendingComposer(kind, rects, quote) {
      state.pendingSelection = { kind: kind, rects: rects, quote: quote || '' };
      var panel = qs('composerPanel');
      var qPreview = qs('composerQuote');
      var input = qs('composerComment');
      if (!panel || !input) return;
      if (qPreview) {
        qPreview.textContent = quote ? ('摘录：' + quote) : ('模式：' + kind + ' · 第 ' + state.pageNum + ' 页');
      }
      input.value = '';
      panel.hidden = false;
      input.focus();
    }

    async function loadSelectedPdf(relativePath) {
      await destroyPdfResources();
      state.activePdfPath = relativePath;
      state.selectedAnnId = null;
      state.pendingSelection = null;
      var composer = qs('composerPanel');
      if (composer) composer.hidden = true;

      if (!relativePath) {
        state.sidecar = null;
        renderSidebarAnnotations();
        await renderCurrentPage();
        return;
      }

      setBanner('info', '正在从工作区加载 ' + relativePath + ' ...');
      try {
        var binP = loadPdfBinaryWithApi(state.api, state.groupId, relativePath);
        var sidecarP = loadSidecarWithApi(state.api, state.workspacesById, state.groupId, relativePath);
        var pdfjsP = ensurePdfJsLoaded();
        var results = await Promise.all([binP, sidecarP, pdfjsP]);
        var bin = results[0];
        var scRes = results[1];
        var pdfjsLib = results[2];

        state.storageKind = scRes.storageKind;
        state.sidecar = scRes.sidecar;

        var task = pdfjsLib.getDocument({
          data: bin.bytes,
          cMapUrl: './vendor/cmaps/',
          cMapPacked: true,
          standardFontDataUrl: './vendor/standard_fonts/',
        });
        state.pdfLoadTask = task;
        var doc = await task.promise;
        state.pdfDoc = doc;
        state.pageCount = doc.numPages;
        state.pageNum = 1;
        state.sidecar.pageCount = doc.numPages;
        setBanner('', '');
        await renderCurrentPage();
      } catch (err) {
        var info = M.classifyBridgeError(err);
        setBanner('error', '加载 PDF 失败（' + info.status + '）：' + info.message);
      }
    }

    async function refreshGroupWorkspace() {
      state.pdfFiles = await scanWorkspacePdfsWithApi(state.api, state.workspacesById, state.groupId);
      renderPdfList();
      var nextPdf = state.pdfFiles.length > 0 ? state.pdfFiles[0].relativePath : null;
      await loadSelectedPdf(nextPdf);
    }

    function bindUiEvents() {
      qs('groupSelect').addEventListener('change', async function (ev) {
        state.groupId = ev.target.value;
        await refreshGroupWorkspace();
      });
      qs('pdfSelect').addEventListener('change', async function (ev) {
        await loadSelectedPdf(ev.target.value || null);
      });
      qs('refreshBtn').addEventListener('click', async function () {
        var roster = await fetchRosterWithApi(state.api, false);
        state.bots = roster.bots;
        state.workspacesById = roster.workspacesById;
        renderGroupSelector();
        if (state.activePdfPath) {
          var sc = await loadSidecarWithApi(state.api, state.workspacesById, state.groupId, state.activePdfPath);
          state.sidecar = sc.sidecar;
          renderOverlayAnnotations();
          renderSidebarAnnotations();
        } else {
          await refreshGroupWorkspace();
        }
      });
      qs('prevPageBtn').addEventListener('click', function () {
        if (state.pageNum > 1) { state.pageNum--; renderCurrentPage(); }
      });
      qs('nextPageBtn').addEventListener('click', function () {
        if (state.pageNum < state.pageCount) { state.pageNum++; renderCurrentPage(); }
      });
      qs('pageJumpInput').addEventListener('change', function (ev) {
        var n = parseInt(ev.target.value, 10);
        if (Number.isInteger(n) && n >= 1 && n <= state.pageCount) {
          state.pageNum = n;
          renderCurrentPage();
        }
      });
      qs('scaleSelect').addEventListener('change', function (ev) {
        state.scaleMode = ev.target.value;
        renderCurrentPage();
      });
      qs('themeToggleBtn').addEventListener('click', function () {
        applyTheme(state.theme === 'dark' ? 'light' : 'dark');
      });

      var toolBtns = document.querySelectorAll('[data-tool]');
      for (var i = 0; i < toolBtns.length; i++) {
        toolBtns[i].addEventListener('click', function (ev) {
          state.toolMode = ev.currentTarget.getAttribute('data-tool');
          for (var j = 0; j < toolBtns.length; j++) {
            toolBtns[j].classList.toggle('is-active', toolBtns[j].getAttribute('data-tool') === state.toolMode);
          }
          var stage = qs('pageContainer');
          if (stage) stage.setAttribute('data-tool', state.toolMode);
        });
      }

      qs('highlightSelectionBtn').addEventListener('click', function () {
        if (!state.pdfDoc) return;
        var sel = window.getSelection ? window.getSelection() : null;
        if (!sel || sel.rangeCount === 0 || sel.isCollapsed) {
          setBanner('warn', '请先在 PDF 页面中拖动选中文字，再点击「高亮批注」。');
          return;
        }
        var quote = sel.toString().trim();
        var range = sel.getRangeAt(0);
        var pageWrap = qs('pageContainer');
        if (!pageWrap) return;
        var rects = M.clientRectsToNormalized(range.getClientRects(), pageWrap.getBoundingClientRect());
        if (rects.length === 0) {
          rects = [[0.1, 0.1, 0.3, 0.04]];
        }
        openPendingComposer('highlight', rects, quote);
      });

      var pageWrap = qs('pageContainer');
      var dragBox = qs('dragPreviewBox');
      if (pageWrap && dragBox) {
        pageWrap.addEventListener('pointerdown', function (ev) {
          if (!state.pdfDoc) return;
          if (state.toolMode === 'select') return;
          if (ev.target && ev.target.classList && ev.target.classList.contains('ann-box')) return;
          var box = pageWrap.getBoundingClientRect();
          if (state.toolMode === 'note') {
            var nx = Math.max(0, Math.min(0.97, (ev.clientX - box.left) / box.width));
            var ny = Math.max(0, Math.min(0.97, (ev.clientY - box.top) / box.height));
            openPendingComposer('note', [[nx, ny, 0.025, 0.025]], '');
            return;
          }
          if (state.toolMode === 'area') {
            state.dragStart = { x: ev.clientX - box.left, y: ev.clientY - box.top, box: box };
            dragBox.hidden = false;
            dragBox.style.left = state.dragStart.x + 'px';
            dragBox.style.top = state.dragStart.y + 'px';
            dragBox.style.width = '0px';
            dragBox.style.height = '0px';
          }
        });
        pageWrap.addEventListener('pointermove', function (ev) {
          if (!state.dragStart) return;
          var curX = Math.max(0, Math.min(state.dragStart.box.width, ev.clientX - state.dragStart.box.left));
          var curY = Math.max(0, Math.min(state.dragStart.box.height, ev.clientY - state.dragStart.box.top));
          var left = Math.min(state.dragStart.x, curX);
          var top = Math.min(state.dragStart.y, curY);
          var w = Math.abs(curX - state.dragStart.x);
          var h = Math.abs(curY - state.dragStart.y);
          dragBox.style.left = left + 'px';
          dragBox.style.top = top + 'px';
          dragBox.style.width = w + 'px';
          dragBox.style.height = h + 'px';
        });
        pageWrap.addEventListener('pointerup', function (ev) {
          if (!state.dragStart) return;
          var ds = state.dragStart;
          state.dragStart = null;
          dragBox.hidden = true;
          var curX = Math.max(0, Math.min(ds.box.width, ev.clientX - ds.box.left));
          var curY = Math.max(0, Math.min(ds.box.height, ev.clientY - ds.box.top));
          var w = Math.abs(curX - ds.x);
          var h = Math.abs(curY - ds.y);
          if (w < 8 || h < 8) return;
          var rect = M.clampNormalizedRect([
            Math.min(ds.x, curX) / ds.box.width,
            Math.min(ds.y, curY) / ds.box.height,
            w / ds.box.width,
            h / ds.box.height,
          ]);
          openPendingComposer('area', [rect], '');
        });
      }

      qs('composerCancelBtn').addEventListener('click', function () {
        state.pendingSelection = null;
        qs('composerPanel').hidden = true;
      });
      qs('composerSaveBtn').addEventListener('click', async function () {
        if (!state.pendingSelection || !state.activePdfPath) return;
        var comment = qs('composerComment').value.trim();
        if (!comment) {
          setBanner('warn', '请输入批注内容后再保存。');
          return;
        }
        var color = qs('composerColor').value || 'amber';
        var res = await addAnnotationWithApi(state.api, state.workspacesById, state.groupId, state.activePdfPath, {
          page: state.pageNum,
          pageCount: state.pageCount,
          kind: state.pendingSelection.kind,
          rects: state.pendingSelection.rects,
          quote: state.pendingSelection.quote,
          comment: comment,
          color: color,
        });
        state.sidecar = res.sidecar;
        state.selectedAnnId = res.annotation.id;
        state.pendingSelection = null;
        qs('composerPanel').hidden = true;
        if (window.getSelection) {
          try { window.getSelection().removeAllRanges(); } catch (_e) {}
        }
        setBanner('', '');
        renderOverlayAnnotations();
        renderSidebarAnnotations();
      });

      qs('filterStatus').addEventListener('change', function (ev) {
        state.statusFilter = ev.target.value;
        renderSidebarAnnotations();
      });
      qs('filterPageOnly').addEventListener('change', function (ev) {
        state.pageOnly = ev.target.checked;
        renderSidebarAnnotations();
      });
      qs('filterQuery').addEventListener('input', function (ev) {
        state.searchQuery = ev.target.value;
        renderSidebarAnnotations();
      });

      qs('draftOpenToChatBtn').addEventListener('click', async function () {
        if (!state.sidecar) return;
        var openAnns = M.filterAnnotations(state.sidecar.annotations, { status: 'open' });
        await sendExcerptToChatWithApi(state.api, state.groupId, state.sidecar, openAnns, 'summary', false);
        setBanner('info', '已将 ' + openAnns.length + ' 条未解决批注填入群聊草稿。');
      });
      qs('sendOpenToChatBtn').addEventListener('click', async function () {
        if (!state.sidecar) return;
        var openAnns = M.filterAnnotations(state.sidecar.annotations, { status: 'open' });
        await sendExcerptToChatWithApi(state.api, state.groupId, state.sidecar, openAnns, 'summary', true);
        setBanner('info', '已请求发送到群聊（请在宿主弹窗确认）。');
      });
      qs('exportMdBtn').addEventListener('click', async function () {
        if (!state.sidecar) return;
        var res = await exportReportWithApi(state.api, state.workspacesById, state.groupId, state.sidecar, 'markdown');
        setBanner('info', res.written ? ('已导出 Markdown 报告：' + res.relativePath) : '未绑定工作区，已生成 Markdown 审阅内容。');
      });
      qs('exportHtmlBtn').addEventListener('click', async function () {
        if (!state.sidecar) return;
        var res = await exportReportWithApi(state.api, state.workspacesById, state.groupId, state.sidecar, 'html');
        setBanner('info', res.written ? ('已导出离线 HTML 报告：' + res.relativePath) : '未绑定工作区，已生成 HTML 审阅内容。');
      });

      window.addEventListener('beforeunload', function () {
        if (state.pollTimer) clearInterval(state.pollTimer);
        void destroyPdfResources();
      });
    }

    async function bootBrowserApp() {
      bindUiEvents();
      if (state.api && state.api.ui && typeof state.api.ui.getTheme === 'function') {
        var t = await state.api.ui.getTheme().catch(function () { return { resolved: 'light' }; });
        applyTheme(t && t.resolved ? t.resolved : 'light');
      }
      if (state.api && state.api.host && typeof state.api.host.watch === 'function') {
        state.api.host.watch('theme', function (payload) {
          if (payload && payload.resolved) applyTheme(payload.resolved);
        });
      }
      var roster = await fetchRosterWithApi(state.api, true);
      state.bots = roster.bots;
      state.workspacesById = roster.workspacesById;
      state.groupId = pickDefaultGroupIdFromData(roster.bots, roster.workspacesById, roster.activeBotId);
      renderGroupSelector();
      await refreshGroupWorkspace();

      state.pollTimer = setInterval(async function () {
        if (!state.activePdfPath || !state.api) return;
        try {
          var latest = await loadSidecarWithApi(state.api, state.workspacesById, state.groupId, state.activePdfPath);
          if (state.sidecar && latest.sidecar.updatedAt === state.sidecar.updatedAt && latest.sidecar.annotations.length === state.sidecar.annotations.length) {
            return;
          }
          state.sidecar = latest.sidecar;
          renderOverlayAnnotations();
          renderSidebarAnnotations();
        } catch (_err) {
          // ignore transient poll error
        }
      }, POLL_INTERVAL_MS);
    }

    if (document.readyState === 'loading') {
      document.addEventListener('DOMContentLoaded', function () { void bootBrowserApp(); });
    } else {
      void bootBrowserApp();
    }
  }

  var exported = {
    POLL_INTERVAL_MS: POLL_INTERVAL_MS,
    indexWorkspaces: indexWorkspaces,
    hasBoundProjectInMap: hasBoundProjectInMap,
    pickDefaultGroupIdFromData: pickDefaultGroupIdFromData,
    fetchRosterWithApi: fetchRosterWithApi,
    scanWorkspacePdfsWithApi: scanWorkspacePdfsWithApi,
    scanWorkspaceSidecarsWithApi: scanWorkspaceSidecarsWithApi,
    loadPdfBinaryWithApi: loadPdfBinaryWithApi,
    loadSidecarWithApi: loadSidecarWithApi,
    saveSidecarWithApi: saveSidecarWithApi,
    addAnnotationWithApi: addAnnotationWithApi,
    resolveAnnotationWithApi: resolveAnnotationWithApi,
    deleteAnnotationWithApi: deleteAnnotationWithApi,
    exportReportWithApi: exportReportWithApi,
    sendExcerptToChatWithApi: sendExcerptToChatWithApi,
  };

  if (typeof module === 'object' && module.exports) {
    module.exports = exported;
  } else {
    root.PdfAnnotatorApp = exported;
  }
}(typeof self !== 'undefined' ? self : this));
