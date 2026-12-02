(function (root) {
  'use strict';

  var M = (typeof window !== 'undefined' && window.DataChartsModel) || (typeof require === 'function' ? require('./charts.js') : null);
  var CHARTS_DIR = '.codync/charts';

  function indexWorkspaces(wsList) {
    var wsMap = Object.create(null);
    var list = Array.isArray(wsList) ? wsList : [];
    for (var i = 0; i < list.length; i++) {
      var ws = list[i];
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
    var bots = M.unwrapBotsList(results[0]);
    var wsList = M.unwrapWorkspacesList(results[1]);
    return {
      bots: bots,
      workspacesById: indexWorkspaces(wsList),
      activeBotId: results[2] && results[2].activeBotId ? results[2].activeBotId : null,
    };
  }

  function isNotFoundError(err) {
    if (!err) return false;
    if (err.status === 404) return true;
    var msg = String(err.message || '').toLowerCase();
    return msg.indexOf('not found') >= 0 || msg.indexOf('404') >= 0;
  }

  async function scanWorkspaceDataFilesWithApi(api, workspacesById, groupId) {
    if (!api || !hasBoundProjectInMap(workspacesById, groupId) || !api.workspace || typeof api.workspace.listFiles !== 'function') {
      return [];
    }
    try {
      var res = await api.workspace.listFiles({
        botId: groupId,
        extensions: ['csv', 'tsv', 'json'],
        maxDepth: 4,
      });
      return M.unwrapWorkspaceFiles(res).filter(function (item) {
        return item && item.relativePath && item.kind !== 'dir';
      });
    } catch (err) {
      if (isNotFoundError(err)) return [];
      throw err;
    }
  }

  async function listSavedChartsWithApi(api, workspacesById, groupId) {
    if (!api || !groupId) return { storageKind: 'kv', charts: [] };
    if (hasBoundProjectInMap(workspacesById, groupId) && api.workspace && typeof api.workspace.listFiles === 'function') {
      var chartFiles = [];
      try {
        var res = await api.workspace.listFiles({
          botId: groupId,
          prefix: CHARTS_DIR,
          extensions: ['json'],
          maxDepth: 2,
        });
        chartFiles = M.unwrapWorkspaceFiles(res).filter(function (f) {
          return f && typeof f.relativePath === 'string' && f.relativePath.endsWith('.chart.json');
        });
      } catch (err) {
        if (!isNotFoundError(err)) throw err;
        chartFiles = [];
      }

      var loadedCharts = [];
      for (var i = 0; i < chartFiles.length; i++) {
        var rel = chartFiles[i].relativePath;
        try {
          var txtRes = await api.workspace.readText({ botId: groupId, relativePath: rel });
          if (txtRes && typeof txtRes.content === 'string' && txtRes.content.trim()) {
            var spec = M.sanitizeChartSpec(JSON.parse(txtRes.content), groupId);
            loadedCharts.push({
              id: spec.id,
              title: spec.title,
              chartType: spec.chartType,
              sourceFile: spec.sourceFile,
              updatedAt: spec.updatedAt,
              relativePath: rel,
              spec: spec,
            });
          }
        } catch (_err) {
          // Ignore malformed individual chart files
        }
      }
      loadedCharts.sort(function (a, b) { return (b.updatedAt || 0) - (a.updatedAt || 0); });
      return { storageKind: 'workspace', charts: loadedCharts };
    }

    if (api.storage && typeof api.storage.get === 'function') {
      var idxRaw = M.unwrapStorageGet(await api.storage.get(M.kvIndexKeyForGroup(groupId)));
      var idxMap = idxRaw && typeof idxRaw === 'object' ? idxRaw : {};
      var keys = Object.keys(idxMap);
      var kvCharts = [];
      for (var k = 0; k < keys.length; k++) {
        var summary = idxMap[keys[k]];
        if (summary && summary.id) kvCharts.push(summary);
      }
      kvCharts.sort(function (a, b) { return (b.updatedAt || 0) - (a.updatedAt || 0); });
      return { storageKind: 'kv', charts: kvCharts };
    }
    return { storageKind: 'kv', charts: [] };
  }

  async function loadChartSpecWithApi(api, workspacesById, groupId, chartEntryOrId) {
    var chartId = typeof chartEntryOrId === 'string' ? chartEntryOrId : (chartEntryOrId && chartEntryOrId.id);
    if (chartEntryOrId && chartEntryOrId.spec) {
      return M.sanitizeChartSpec(chartEntryOrId.spec, groupId);
    }
    if (api && hasBoundProjectInMap(workspacesById, groupId) && api.workspace && typeof api.workspace.readText === 'function') {
      var relPath = (chartEntryOrId && chartEntryOrId.relativePath) || (CHARTS_DIR + '/' + M.sanitizeChartId(chartId) + '.chart.json');
      var res = await api.workspace.readText({ botId: groupId, relativePath: relPath });
      return M.sanitizeChartSpec(JSON.parse(res.content), groupId);
    }
    if (api && api.storage && typeof api.storage.get === 'function') {
      var raw = M.unwrapStorageGet(await api.storage.get(M.kvChartKey(groupId, chartId)));
      return raw ? M.sanitizeChartSpec(raw, groupId) : null;
    }
    return null;
  }

  async function saveChartSpecWithApi(api, workspacesById, groupId, rawSpec) {
    var targetGroup = groupId || (rawSpec && rawSpec.groupId) || 'default';
    var cleanSpec = M.sanitizeChartSpec(Object.assign({}, rawSpec, {
      groupId: targetGroup,
      updatedAt: Date.now(),
      updatedBy: 'user',
    }), targetGroup);

    if (api && hasBoundProjectInMap(workspacesById, targetGroup) && api.workspace && typeof api.workspace.writeText === 'function') {
      var relPath = CHARTS_DIR + '/' + cleanSpec.id + '.chart.json';
      await api.workspace.writeText({
        botId: targetGroup,
        relativePath: relPath,
        content: JSON.stringify(cleanSpec, null, 2) + '\n',
      });
      return { storageKind: 'workspace', relativePath: relPath, spec: cleanSpec };
    }

    if (api && api.storage && typeof api.storage.set === 'function') {
      await api.storage.set(M.kvChartKey(targetGroup, cleanSpec.id), cleanSpec);
      var idxKey = M.kvIndexKeyForGroup(targetGroup);
      var curIdx = M.unwrapStorageGet(await api.storage.get(idxKey));
      var nextIdx = curIdx && typeof curIdx === 'object' ? Object.assign({}, curIdx) : {};
      nextIdx[cleanSpec.id] = {
        id: cleanSpec.id,
        title: cleanSpec.title,
        chartType: cleanSpec.chartType,
        sourceFile: cleanSpec.sourceFile,
        updatedAt: cleanSpec.updatedAt,
        relativePath: 'kv:' + cleanSpec.id,
      };
      await api.storage.set(idxKey, nextIdx);
    }
    return { storageKind: 'kv', relativePath: 'kv:' + cleanSpec.id, spec: cleanSpec };
  }

  async function exportSvgWithApi(api, workspacesById, groupId, chartId, svgString) {
    var cleanId = M.sanitizeChartId(chartId);
    if (!svgString || typeof svgString !== 'string') {
      throw new Error('SVG 内容为空');
    }
    if (api && hasBoundProjectInMap(workspacesById, groupId) && api.workspace && typeof api.workspace.writeText === 'function') {
      var relPath = CHARTS_DIR + '/' + cleanId + '.svg';
      await api.workspace.writeText({
        botId: groupId,
        relativePath: relPath,
        content: svgString,
      });
      return { storageKind: 'workspace', relativePath: relPath, svg: svgString };
    }
    return { storageKind: 'kv', relativePath: null, svg: svgString };
  }

  async function exportHtmlWithApi(api, workspacesById, groupId, spec, svgString) {
    if (!api || !api.plugin || typeof api.plugin.call !== 'function') {
      throw new Error('当前环境不支持 plugin.call');
    }
    var rpcRaw = await api.plugin.call('chart.exportHtml', {
      groupId: groupId,
      chart: spec,
      svg: svgString || null,
    });
    var payload = M.unwrapPluginCall(rpcRaw);
    var html = payload && typeof payload.html === 'string' ? payload.html : '';
    if (!html) throw new Error('后端未返回离线 HTML');

    var cleanId = M.sanitizeChartId(spec.id || spec.title);
    var relPath = null;
    if (hasBoundProjectInMap(workspacesById, groupId) && api.workspace && typeof api.workspace.writeText === 'function') {
      relPath = CHARTS_DIR + '/' + cleanId + '-report.html';
      await api.workspace.writeText({
        botId: groupId,
        relativePath: relPath,
        content: html,
      });
    }
    return { html: html, relativePath: relPath };
  }

  async function savePngWithApi(api, groupId, chartId, dataUrl) {
    if (!api || !api.plugin || typeof api.plugin.call !== 'function') {
      return { ok: false, reason: 'plugin_rpc_unavailable' };
    }
    var res = await api.plugin.call('chart.savePng', {
      groupId: groupId,
      chartId: M.sanitizeChartId(chartId),
      dataUrl: dataUrl,
    });
    return M.unwrapPluginCall(res) || { ok: false, reason: 'empty_response' };
  }

  var bridgeLayer = {
    CHARTS_DIR: CHARTS_DIR,
    indexWorkspaces: indexWorkspaces,
    hasBoundProjectInMap: hasBoundProjectInMap,
    pickDefaultGroupIdFromData: pickDefaultGroupIdFromData,
    fetchRosterWithApi: fetchRosterWithApi,
    scanWorkspaceDataFilesWithApi: scanWorkspaceDataFilesWithApi,
    listSavedChartsWithApi: listSavedChartsWithApi,
    loadChartSpecWithApi: loadChartSpecWithApi,
    saveChartSpecWithApi: saveChartSpecWithApi,
    exportSvgWithApi: exportSvgWithApi,
    exportHtmlWithApi: exportHtmlWithApi,
    savePngWithApi: savePngWithApi,
  };

  if (typeof module !== 'undefined' && module.exports) {
    module.exports = bridgeLayer;
  }
  if (root) {
    root.DataChartsBridge = bridgeLayer;
  }

  if (typeof document === 'undefined' || (root && root.__DATA_CHARTS_NO_AUTOBOOT__)) {
    return;
  }

  var state = {
    bots: [],
    workspacesById: Object.create(null),
    selectedGroupId: null,
    storageKind: 'kv',
    savedCharts: [],
    dataFiles: [],
    activeSavedPath: null,
    activeSourceFile: null,
    rawDataset: null, // { columns, rows }
    currentSpec: null,
    lastSavedRelPath: null,
    lastHtmlRelPath: null,
    lastPngDataUrl: null,
    isDark: false,
    tableCollapsed: false,
    chartInstance: null,
    resizeObserver: null,
    toastTimer: null,
  };

  var els = {
    groupSelect: document.getElementById('group-select'),
    storagePill: document.getElementById('storage-pill'),
    storageLabel: document.getElementById('storage-label'),
    btnLoadSample: document.getElementById('btn-load-sample'),
    btnPasteData: document.getElementById('btn-paste-data'),
    btnRefresh: document.getElementById('btn-refresh'),
    savedCount: document.getElementById('saved-count'),
    savedChartsList: document.getElementById('saved-charts-list'),
    filesCount: document.getElementById('files-count'),
    dataFilesList: document.getElementById('data-files-list'),
    cfgTitle: document.getElementById('cfg-title'),
    cfgId: document.getElementById('cfg-id'),
    cfgType: document.getElementById('cfg-type'),
    cfgAgg: document.getElementById('cfg-agg'),
    cfgX: document.getElementById('cfg-x'),
    cfgYList: document.getElementById('cfg-y-list'),
    cfgSeries: document.getElementById('cfg-series'),
    cfgSort: document.getElementById('cfg-sort'),
    cfgTopn: document.getElementById('cfg-topn'),
    kpiStrip: document.getElementById('kpi-strip'),
    chartHeading: document.getElementById('chart-heading'),
    chartSubheading: document.getElementById('chart-subheading'),
    chartCanvas: document.getElementById('chart-canvas'),
    kpiBoard: document.getElementById('kpi-board'),
    btnSaveSpec: document.getElementById('btn-save-spec'),
    btnExportSvg: document.getElementById('btn-export-svg'),
    btnExportHtml: document.getElementById('btn-export-html'),
    btnExportPng: document.getElementById('btn-export-png'),
    btnDraftChat: document.getElementById('btn-draft-chat'),
    btnSendChat: document.getElementById('btn-send-chat'),
    btnToggleTable: document.getElementById('btn-toggle-table'),
    tableMeta: document.getElementById('table-meta'),
    dataTableWrap: document.getElementById('data-table-wrap'),
    pasteModal: document.getElementById('paste-modal'),
    pasteFormat: document.getElementById('paste-format'),
    pasteTitle: document.getElementById('paste-title'),
    pasteTextarea: document.getElementById('paste-textarea'),
    btnClosePaste: document.getElementById('btn-close-paste'),
    btnCancelPaste: document.getElementById('btn-cancel-paste'),
    btnApplyPaste: document.getElementById('btn-apply-paste'),
    pngModal: document.getElementById('png-modal'),
    pngPreviewImg: document.getElementById('png-preview-img'),
    pngStatusNote: document.getElementById('png-status-note'),
    btnClosePng: document.getElementById('btn-close-png'),
    btnCopyPng: document.getElementById('btn-copy-png'),
    btnSavePngWs: document.getElementById('btn-save-png-ws'),
    htmlModal: document.getElementById('html-modal'),
    htmlPathNote: document.getElementById('html-path-note'),
    htmlOutput: document.getElementById('html-output'),
    btnCloseHtml: document.getElementById('btn-close-html'),
    btnPreviewHtmlFile: document.getElementById('btn-preview-html-file'),
    btnCopyHtml: document.getElementById('btn-copy-html'),
    toast: document.getElementById('toast'),
  };

  function bridge() {
    return window.codync || null;
  }

  function showToast(msg, notifyHost) {
    els.toast.textContent = msg;
    els.toast.classList.remove('hidden');
    clearTimeout(state.toastTimer);
    state.toastTimer = setTimeout(function () {
      els.toast.classList.add('hidden');
    }, 3200);
    var api = bridge();
    if (notifyHost && api && api.ui && typeof api.ui.notify === 'function') {
      void api.ui.notify(msg).catch(function () {});
    }
  }

  function applyTheme(resolved) {
    state.isDark = resolved === 'dark';
    document.documentElement.setAttribute('data-theme', state.isDark ? 'dark' : 'light');
    renderChartVisual();
  }

  function renderStorageBadge() {
    var bound = hasBoundProjectInMap(state.workspacesById, state.selectedGroupId);
    state.storageKind = bound ? 'workspace' : 'kv';
    els.storagePill.className = 'pill ' + (bound ? 'pill-ws' : 'pill-kv');
    els.storageLabel.textContent = bound ? '工作区 .codync/charts/' : '插件 KV 存储';
  }

  function renderGroupSelector() {
    var select = els.groupSelect;
    select.innerHTML = '';
    var seen = Object.create(null);
    for (var i = 0; i < state.bots.length; i++) {
      var b = state.bots[i];
      if (!b || !b.id || seen[b.id]) continue;
      seen[b.id] = true;
      var opt = document.createElement('option');
      opt.value = b.id;
      opt.textContent = (b.kind === 'group' ? '[群] ' : '') + (b.name || b.id);
      select.appendChild(opt);
    }
    var wsKeys = Object.keys(state.workspacesById);
    for (var j = 0; j < wsKeys.length; j++) {
      var id = wsKeys[j];
      if (seen[id]) continue;
      seen[id] = true;
      var optWs = document.createElement('option');
      optWs.value = id;
      optWs.textContent = id;
      select.appendChild(optWs);
    }
    if (select.options.length === 0) {
      var fallback = document.createElement('option');
      fallback.value = 'default';
      fallback.textContent = '默认看板';
      select.appendChild(fallback);
    }
    if (state.selectedGroupId) select.value = state.selectedGroupId;
  }

  function renderSavedChartsList() {
    els.savedCount.textContent = String(state.savedCharts.length);
    els.savedChartsList.innerHTML = '';
    if (state.savedCharts.length === 0) {
      var empty = document.createElement('div');
      empty.className = 'meta-text';
      empty.textContent = '暂无已保存图表';
      els.savedChartsList.appendChild(empty);
      return;
    }
    state.savedCharts.forEach(function (item) {
      var btn = document.createElement('button');
      btn.type = 'button';
      btn.className = 'list-item' + (state.activeSavedPath === item.relativePath ? ' active' : '');
      var titleEl = document.createElement('div');
      titleEl.className = 'list-item-title';
      titleEl.textContent = item.title || item.id;
      var metaEl = document.createElement('div');
      metaEl.className = 'list-item-meta';
      metaEl.textContent = (M.CHART_TYPE_LABELS[item.chartType] || item.chartType || 'bar') + ' · ' + (item.relativePath || item.id);
      btn.appendChild(titleEl);
      btn.appendChild(metaEl);
      btn.addEventListener('click', function () {
        void openSavedChart(item);
      });
      els.savedChartsList.appendChild(btn);
    });
  }

  function renderDataFilesList() {
    els.filesCount.textContent = String(state.dataFiles.length);
    els.dataFilesList.innerHTML = '';
    if (state.dataFiles.length === 0) {
      var empty = document.createElement('div');
      empty.className = 'meta-text';
      empty.textContent = '未扫描到 CSV/TSV/JSON 文件';
      els.dataFilesList.appendChild(empty);
      return;
    }
    state.dataFiles.forEach(function (f) {
      var btn = document.createElement('button');
      btn.type = 'button';
      btn.className = 'list-item' + (state.activeSourceFile === f.relativePath ? ' active' : '');
      var titleEl = document.createElement('div');
      titleEl.className = 'list-item-title';
      titleEl.textContent = f.relativePath;
      var metaEl = document.createElement('div');
      metaEl.className = 'list-item-meta';
      metaEl.textContent = typeof f.size === 'number' ? Math.max(1, Math.round(f.size / 1024)) + ' KB' : '数据文件';
      btn.appendChild(titleEl);
      btn.appendChild(metaEl);
      btn.addEventListener('click', function () {
        void loadWorkspaceDataset(f.relativePath);
      });
      els.dataFilesList.appendChild(btn);
    });
  }

  function populateFieldSelectors(columns, xField, yFields, seriesField) {
    els.cfgX.innerHTML = '';
    els.cfgSeries.innerHTML = '';
    var noneOpt = document.createElement('option');
    noneOpt.value = '';
    noneOpt.textContent = '无分组';
    els.cfgSeries.appendChild(noneOpt);

    columns.forEach(function (col) {
      var ox = document.createElement('option');
      ox.value = col;
      ox.textContent = col;
      els.cfgX.appendChild(ox);

      var os = document.createElement('option');
      os.value = col;
      os.textContent = col;
      els.cfgSeries.appendChild(os);
    });
    if (xField && columns.indexOf(xField) >= 0) els.cfgX.value = xField;
    else if (columns.length > 0) els.cfgX.value = columns[0];

    els.cfgSeries.value = seriesField && columns.indexOf(seriesField) >= 0 ? seriesField : '';

    els.cfgYList.innerHTML = '';
    columns.forEach(function (col) {
      var lbl = document.createElement('label');
      lbl.className = 'chk-chip';
      var chk = document.createElement('input');
      chk.type = 'checkbox';
      chk.value = col;
      chk.checked = yFields.indexOf(col) >= 0;
      chk.addEventListener('change', rebuildSpecFromControls);
      var span = document.createElement('span');
      span.textContent = col;
      lbl.appendChild(chk);
      lbl.appendChild(span);
      els.cfgYList.appendChild(lbl);
    });
  }

  function getSelectedYFields() {
    var inputs = els.cfgYList.querySelectorAll('input[type="checkbox"]:checked');
    var list = [];
    for (var i = 0; i < inputs.length; i++) {
      list.push(inputs[i].value);
    }
    return list;
  }

  function rebuildSpecFromControls() {
    if (!state.rawDataset) {
      renderAllVisuals();
      return;
    }
    var xField = els.cfgX.value || state.rawDataset.columns[0];
    var yFields = getSelectedYFields();
    var seriesField = els.cfgSeries.value || null;
    var agg = els.cfgAgg.value || 'sum';
    var sort = els.cfgSort.value || 'desc';
    var topN = Math.min(200, Math.max(1, parseInt(els.cfgTopn.value, 10) || 30));

    var res = M.aggregateDataset({
      columns: state.rawDataset.columns,
      rows: state.rawDataset.rows,
      xField: xField,
      yFields: yFields,
      seriesField: seriesField,
      agg: agg,
      sort: sort,
      topN: topN,
    });

    var title = els.cfgTitle.value.trim() || (state.activeSourceFile ? state.activeSourceFile + ' 分析' : '交互数据图表');
    var chartId = M.sanitizeChartId(els.cfgId.value.trim() || title);
    state.currentSpec = M.sanitizeChartSpec({
      id: chartId,
      groupId: state.selectedGroupId || 'default',
      title: title,
      subtitle: (state.activeSourceFile ? '来源: ' + state.activeSourceFile + ' · ' : '') + '聚合: ' + (M.AGG_LABELS[agg] || agg),
      chartType: els.cfgType.value || 'bar',
      sourceFile: state.activeSourceFile,
      columns: res.columns,
      xField: xField,
      yFields: res.yFields,
      seriesField: seriesField,
      agg: res.agg,
      dataRows: res.rows,
      kpiCards: res.kpiCards,
      echartsThemeHints: { sort: sort, topN: topN },
    }, state.selectedGroupId || 'default');
    renderAllVisuals();
  }

  function renderKpis(kpis, container) {
    container.innerHTML = '';
    (kpis || []).forEach(function (k) {
      var card = document.createElement('div');
      card.className = 'kpi-card';
      var lbl = document.createElement('div');
      lbl.className = 'kpi-card-label';
      lbl.textContent = k.label || '';
      var val = document.createElement('div');
      val.className = 'kpi-card-val';
      val.textContent = String(k.value == null ? '' : k.value) + (k.unit ? ' ' + k.unit : '');
      card.appendChild(lbl);
      card.appendChild(val);
      if (k.delta) {
        var delta = document.createElement('div');
        delta.className = 'kpi-card-delta';
        delta.textContent = k.delta;
        card.appendChild(delta);
      }
      container.appendChild(card);
    });
  }

  function renderDataTable() {
    var spec = state.currentSpec;
    var rows = spec && Array.isArray(spec.dataRows) ? spec.dataRows : [];
    var cols = spec && Array.isArray(spec.columns) ? spec.columns : [];
    els.tableMeta.textContent = rows.length + ' 行 · ' + cols.length + ' 列';
    els.dataTableWrap.classList.toggle('hidden', state.tableCollapsed);
    els.dataTableWrap.innerHTML = '';
    if (!spec || rows.length === 0 || cols.length === 0) return;

    var table = document.createElement('table');
    var thead = document.createElement('thead');
    var hr = document.createElement('tr');
    cols.forEach(function (c) {
      var th = document.createElement('th');
      th.textContent = c;
      hr.appendChild(th);
    });
    thead.appendChild(hr);
    table.appendChild(thead);

    var tbody = document.createElement('tbody');
    rows.slice(0, 120).forEach(function (r) {
      var tr = document.createElement('tr');
      cols.forEach(function (c) {
        var td = document.createElement('td');
        var v = r[c];
        td.textContent = typeof v === 'number' ? M.formatNumber(v) : String(v == null ? '' : v);
        tr.appendChild(td);
      });
      tbody.appendChild(tr);
    });
    table.appendChild(tbody);
    els.dataTableWrap.appendChild(table);
  }

  function renderChartVisual() {
    var spec = state.currentSpec;
    if (!spec) {
      els.chartHeading.textContent = '暂无图表';
      els.chartSubheading.textContent = '选择左侧数据文件或点击右上角「示例数据」开始';
      els.chartCanvas.classList.remove('hidden');
      els.kpiBoard.classList.add('hidden');
      if (state.chartInstance) state.chartInstance.clear();
      return;
    }

    els.chartHeading.textContent = spec.title;
    els.chartSubheading.textContent = spec.subtitle || '';

    if (spec.chartType === 'kpi') {
      els.chartCanvas.classList.add('hidden');
      els.kpiBoard.classList.remove('hidden');
      renderKpis(spec.kpiCards, els.kpiBoard);
      return;
    }

    els.chartCanvas.classList.remove('hidden');
    els.kpiBoard.classList.add('hidden');

    if (typeof window.echarts === 'undefined') {
      showToast('ECharts 离线包未加载');
      return;
    }
    if (!state.chartInstance) {
      state.chartInstance = window.echarts.init(els.chartCanvas, null, { renderer: 'canvas' });
    }
    var option = M.buildEChartsOption(spec, state.isDark);
    state.chartInstance.setOption(option, true);
  }

  function renderAllVisuals() {
    var kpis = state.currentSpec ? state.currentSpec.kpiCards : [];
    renderKpis(kpis, els.kpiStrip);
    renderChartVisual();
    renderDataTable();
  }

  function loadDatasetObject(label, dataset, customTitle) {
    state.activeSourceFile = label;
    state.activeSavedPath = null;
    state.rawDataset = dataset;
    var numCols = M.detectNumericColumns(dataset.columns, dataset.rows);
    var xField = dataset.columns[0] || '';
    var yCols = numCols.filter(function (c) { return c !== xField; });
    var ySelected = yCols.length > 0 ? [yCols[0]] : (dataset.columns[1] ? [dataset.columns[1]] : []);

    els.cfgTitle.value = customTitle || (label ? label + ' 分析' : '数据探索图表');
    els.cfgId.value = M.sanitizeChartId(els.cfgTitle.value);
    populateFieldSelectors(dataset.columns, xField, ySelected, null);
    renderSavedChartsList();
    renderDataFilesList();
    rebuildSpecFromControls();
  }

  async function loadWorkspaceDataset(relativePath) {
    var api = bridge();
    if (!api || !api.workspace || typeof api.workspace.readText !== 'function') return;
    try {
      var res = await api.workspace.readText({
        botId: state.selectedGroupId,
        relativePath: relativePath,
      });
      var dataset = M.parseDatasetText(relativePath, res.content || '');
      loadDatasetObject(relativePath, dataset, relativePath.split('/').pop() + ' 图表');
    } catch (err) {
      showToast('读取数据集失败: ' + (err && err.message ? err.message : '未知错误'));
    }
  }

  async function openSavedChart(item) {
    var api = bridge();
    try {
      var spec = await loadChartSpecWithApi(api, state.workspacesById, state.selectedGroupId, item);
      if (!spec) {
        showToast('未找到图表数据');
        return;
      }
      state.activeSavedPath = item.relativePath || null;
      state.activeSourceFile = spec.sourceFile || null;
      state.lastSavedRelPath = item.relativePath || null;
      state.rawDataset = { columns: spec.columns || [], rows: spec.dataRows || [] };
      state.currentSpec = spec;

      els.cfgTitle.value = spec.title || '';
      els.cfgId.value = spec.id || '';
      els.cfgType.value = spec.chartType || 'bar';
      els.cfgAgg.value = spec.agg || 'sum';
      populateFieldSelectors(spec.columns || [], spec.xField, spec.yFields || [], spec.seriesField);
      renderSavedChartsList();
      renderDataFilesList();
      renderAllVisuals();
    } catch (err) {
      showToast('加载图表失败: ' + (err && err.message ? err.message : '未知错误'));
    }
  }

  function renderOffscreenSvgString() {
    if (!state.currentSpec || typeof window.echarts === 'undefined') return '';
    var hostDiv = document.createElement('div');
    hostDiv.style.width = '760px';
    hostDiv.style.height = '420px';
    hostDiv.style.position = 'fixed';
    hostDiv.style.left = '-9999px';
    document.body.appendChild(hostDiv);
    var tmpChart = null;
    try {
      tmpChart = window.echarts.init(hostDiv, null, { renderer: 'svg' });
      var opt = M.buildEChartsOption(state.currentSpec, false);
      opt.animation = false;
      tmpChart.setOption(opt, true);
      return tmpChart.renderToSVGString();
    } finally {
      if (tmpChart) tmpChart.dispose();
      hostDiv.remove();
    }
  }

  async function handleSaveSpec() {
    if (!state.currentSpec) return showToast('请先生成图表');
    try {
      var out = await saveChartSpecWithApi(bridge(), state.workspacesById, state.selectedGroupId, state.currentSpec);
      state.currentSpec = out.spec;
      state.lastSavedRelPath = out.relativePath;
      await refreshGroupContent();
      showToast('已保存图表：' + out.relativePath, true);
    } catch (err) {
      showToast('保存失败: ' + (err && err.message ? err.message : '未知错误'));
    }
  }

  async function handleExportSvg() {
    if (!state.currentSpec) return showToast('请先生成图表');
    try {
      var svgStr = state.currentSpec.chartType === 'kpi' ? '' : renderOffscreenSvgString();
      if (!svgStr) {
        return showToast('KPI 指标卡模式请使用「离线 HTML」导出');
      }
      var res = await exportSvgWithApi(bridge(), state.workspacesById, state.selectedGroupId, state.currentSpec.id, svgStr);
      if (res.relativePath) {
        showToast('已导出 SVG：' + res.relativePath, true);
      } else {
        await navigator.clipboard.writeText(svgStr);
        showToast('未绑定工作区，已复制 SVG 源码到剪贴板');
      }
    } catch (err) {
      showToast('导出 SVG 失败: ' + (err && err.message ? err.message : '未知错误'));
    }
  }

  async function handleExportHtml() {
    if (!state.currentSpec) return showToast('请先生成图表');
    try {
      var svgStr = state.currentSpec.chartType === 'kpi' ? '' : renderOffscreenSvgString();
      var res = await exportHtmlWithApi(bridge(), state.workspacesById, state.selectedGroupId, state.currentSpec, svgStr);
      state.lastHtmlRelPath = res.relativePath;
      els.htmlOutput.value = res.html;
      els.htmlPathNote.textContent = res.relativePath ? ('已写入工作区：' + res.relativePath) : '当前未绑定工作区，可直接复制离线 HTML';
      els.btnPreviewHtmlFile.classList.toggle('hidden', !res.relativePath);
      els.htmlModal.classList.remove('hidden');
      showToast('已生成离线 HTML 报告', true);
    } catch (err) {
      showToast('导出离线 HTML 失败: ' + (err && err.message ? err.message : '未知错误'));
    }
  }

  function handleOpenPngModal() {
    if (!state.currentSpec || !state.chartInstance || state.currentSpec.chartType === 'kpi') {
      return showToast('请先渲染可导出图像的图表');
    }
    var dataUrl = state.chartInstance.getDataURL({
      type: 'png',
      pixelRatio: 2,
      backgroundColor: state.isDark ? '#111827' : '#ffffff',
    });
    state.lastPngDataUrl = dataUrl;
    els.pngPreviewImg.src = dataUrl;
    els.pngStatusNote.textContent = '2x 高清 PNG（支持复制剪贴板，若工具已索引工作区可落盘 .codync/charts/）';
    els.pngModal.classList.remove('hidden');
  }

  async function handleCopyPng() {
    if (!state.lastPngDataUrl) return;
    try {
      var resp = await fetch(state.lastPngDataUrl);
      var blob = await resp.blob();
      if (navigator.clipboard && typeof window.ClipboardItem === 'function') {
        await navigator.clipboard.write([new window.ClipboardItem({ 'image/png': blob })]);
        showToast('已复制 PNG 到剪贴板');
      } else {
        showToast('当前环境不支持 ClipboardItem 图片写入');
      }
    } catch (err) {
      showToast('复制 PNG 失败: ' + (err && err.message ? err.message : '未知错误'));
    }
  }

  async function handleSavePngWorkspace() {
    if (!state.lastPngDataUrl || !state.currentSpec) return;
    try {
      var res = await savePngWithApi(bridge(), state.selectedGroupId, state.currentSpec.id, state.lastPngDataUrl);
      if (res && res.ok) {
        els.pngStatusNote.textContent = '已落盘：' + res.relativePath;
        showToast('已写入工作区 PNG：' + res.relativePath, true);
      } else if (res && res.reason === 'workspace_not_indexed_by_tool') {
        els.pngStatusNote.textContent = '提示：该群尚未经 chart_* MCP 工具登记工作区索引，请先复制 PNG 或导出 SVG/HTML';
        showToast('未索引工作区，建议复制 PNG 或导出 SVG/HTML');
      } else {
        showToast('落盘 PNG 失败');
      }
    } catch (err) {
      showToast('落盘 PNG 失败: ' + (err && err.message ? err.message : '未知错误'));
    }
  }

  async function handleChatAction(sendNow) {
    if (!state.currentSpec) return showToast('请先生成图表');
    var api = bridge();
    if (!api || !api.ui) return;
    var text = M.buildGroupInsightMessage(state.currentSpec, state.lastSavedRelPath);
    try {
      if (sendNow) {
        var res = await api.ui.sendMessage({ botId: state.selectedGroupId, text: text });
        if (res && res.sent) showToast('已将图表结论发往群聊', true);
        else showToast('已取消发送');
      } else {
        await api.ui.draftMessage({ botId: state.selectedGroupId, text: text });
        showToast('已填入群聊输入框');
      }
    } catch (err) {
      showToast('群聊操作失败: ' + (err && err.message ? err.message : '未知错误'));
    }
  }

  async function refreshGroupContent() {
    var api = bridge();
    renderStorageBadge();
    try {
      var results = await Promise.all([
        listSavedChartsWithApi(api, state.workspacesById, state.selectedGroupId),
        scanWorkspaceDataFilesWithApi(api, state.workspacesById, state.selectedGroupId),
      ]);
      state.savedCharts = results[0].charts;
      state.dataFiles = results[1];
      renderSavedChartsList();
      renderDataFilesList();
      if (!state.currentSpec && state.savedCharts.length > 0) {
        await openSavedChart(state.savedCharts[0]);
      } else if (!state.currentSpec && state.dataFiles.length > 0) {
        await loadWorkspaceDataset(state.dataFiles[0].relativePath);
      } else if (!state.currentSpec) {
        loadDatasetObject(null, M.parseDatasetText('.csv', M.SAMPLE_CSV), '示例销售数据看板');
      }
    } catch (err) {
      showToast('刷新工作区失败: ' + (err && err.message ? err.message : '未知错误'));
    }
  }

  async function syncRosterAndContext(isInitial) {
    var roster = await fetchRosterWithApi(bridge(), isInitial);
    state.bots = roster.bots;
    state.workspacesById = roster.workspacesById;
    if (isInitial || !state.selectedGroupId) {
      state.selectedGroupId = pickDefaultGroupIdFromData(state.bots, state.workspacesById, roster.activeBotId);
    }
    renderGroupSelector();
    await refreshGroupContent();
  }

  function wireDomEvents() {
    els.groupSelect.addEventListener('change', function () {
      state.selectedGroupId = els.groupSelect.value;
      state.currentSpec = null;
      state.rawDataset = null;
      state.activeSavedPath = null;
      state.activeSourceFile = null;
      void refreshGroupContent();
    });

    els.btnLoadSample.addEventListener('click', function () {
      loadDatasetObject(null, M.parseDatasetText('.csv', M.SAMPLE_CSV), '示例销售数据看板');
    });

    els.btnRefresh.addEventListener('click', function () {
      void syncRosterAndContext(false);
    });

    [els.cfgTitle, els.cfgId, els.cfgType, els.cfgAgg, els.cfgX, els.cfgSeries, els.cfgSort, els.cfgTopn].forEach(function (el) {
      el.addEventListener('change', rebuildSpecFromControls);
    });

    els.btnSaveSpec.addEventListener('click', function () { void handleSaveSpec(); });
    els.btnExportSvg.addEventListener('click', function () { void handleExportSvg(); });
    els.btnExportHtml.addEventListener('click', function () { void handleExportHtml(); });
    els.btnExportPng.addEventListener('click', handleOpenPngModal);
    els.btnCopyPng.addEventListener('click', function () { void handleCopyPng(); });
    els.btnSavePngWs.addEventListener('click', function () { void handleSavePngWorkspace(); });
    els.btnDraftChat.addEventListener('click', function () { void handleChatAction(false); });
    els.btnSendChat.addEventListener('click', function () { void handleChatAction(true); });

    els.btnToggleTable.addEventListener('click', function () {
      state.tableCollapsed = !state.tableCollapsed;
      renderDataTable();
    });

    els.btnPasteData.addEventListener('click', function () {
      els.pasteModal.classList.remove('hidden');
    });
    els.btnClosePaste.addEventListener('click', function () { els.pasteModal.classList.add('hidden'); });
    els.btnCancelPaste.addEventListener('click', function () { els.pasteModal.classList.add('hidden'); });
    els.btnApplyPaste.addEventListener('click', function () {
      try {
        var fmt = els.pasteFormat.value || '.csv';
        var ds = M.parseDatasetText(fmt, els.pasteTextarea.value);
        if (!ds.columns.length || !ds.rows.length) {
          return showToast('未解析到有效数据行');
        }
        els.pasteModal.classList.add('hidden');
        loadDatasetObject(null, ds, els.pasteTitle.value.trim() || '粘贴数据图表');
      } catch (err) {
        showToast('解析失败: ' + (err && err.message ? err.message : '格式错误'));
      }
    });

    els.btnClosePng.addEventListener('click', function () { els.pngModal.classList.add('hidden'); });
    els.btnCloseHtml.addEventListener('click', function () { els.htmlModal.classList.add('hidden'); });
    els.btnCopyHtml.addEventListener('click', function () {
      void navigator.clipboard.writeText(els.htmlOutput.value || '').then(function () {
        showToast('已复制离线 HTML');
      });
    });
    els.btnPreviewHtmlFile.addEventListener('click', function () {
      var api = bridge();
      if (api && api.ui && typeof api.ui.openWorkspaceFile === 'function' && state.lastHtmlRelPath) {
        void api.ui.openWorkspaceFile({ botId: state.selectedGroupId, relativePath: state.lastHtmlRelPath });
      }
    });

    if (typeof window.ResizeObserver === 'function') {
      state.resizeObserver = new window.ResizeObserver(function () {
        if (state.chartInstance) state.chartInstance.resize();
      });
      state.resizeObserver.observe(els.chartCanvas);
    }
  }

  async function boot() {
    wireDomEvents();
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
        void syncRosterAndContext(false);
      });
    }
    await syncRosterAndContext(true);
  }

  void boot();
})(typeof window !== 'undefined' ? window : globalThis);
