(function (root) {
  'use strict';

  var M = (typeof window !== 'undefined' && window.DataChartsModel) || (typeof require === 'function' ? require('./charts.js') : null);
  var X = (typeof window !== 'undefined' && window.CodyncXlsx) || (typeof require === 'function' ? require('./xlsx.js') : null);
  var CHARTS_DIR = '.codync/charts';
  var DEFAULT_SETTINGS = {
    defaultChartType: 'bar',
    maxRows: 5000,
    showLegend: true,
  };
  var MAX_UI_STATE_BYTES = 60 * 1024;
  var TABULAR_EXT_RE = /\.(csv|tsv|xlsx|xls)$/i;

  function normalizeSettings(raw) {
    var src = raw && typeof raw === 'object' ? raw : {};
    var allowedTypes = ['bar', 'line', 'pie', 'scatter'];
    var defaultChartType = allowedTypes.indexOf(src.defaultChartType) >= 0
      ? src.defaultChartType
      : DEFAULT_SETTINGS.defaultChartType;
    var parsedMax = parseInt(src.maxRows, 10);
    var maxRows = Number.isFinite(parsedMax)
      ? Math.max(10, Math.min(50000, parsedMax))
      : DEFAULT_SETTINGS.maxRows;
    var showLegend = typeof src.showLegend === 'boolean' ? src.showLegend : DEFAULT_SETTINGS.showLegend;
    return {
      defaultChartType: defaultChartType,
      maxRows: maxRows,
      showLegend: showLegend,
    };
  }

  function compactUiStateSnapshot(stateObj) {
    var s = stateObj && typeof stateObj === 'object' ? stateObj : {};
    var snap = {
      schemaVersion: 2,
      slot: s.slot || 'chat-right-panel',
      selectedGroupId: s.selectedGroupId || null,
      activeSavedPath: s.activeSavedPath || null,
      activeSourceFile: s.activeSourceFile || null,
      activeSheet: s.activeSheet || null,
      chartType: s.chartType || null,
      agg: s.agg || 'sum',
      sort: s.sort || 'desc',
      topN: typeof s.topN === 'number' ? s.topN : 30,
      xField: s.xField || null,
      yFields: Array.isArray(s.yFields) ? s.yFields.slice(0, 16) : [],
      seriesField: s.seriesField || null,
      title: typeof s.title === 'string' ? s.title.slice(0, 160) : null,
      chartId: typeof s.chartId === 'string' ? s.chartId.slice(0, 64) : null,
      tableCollapsed: Boolean(s.tableCollapsed),
    };
    var serialized = JSON.stringify(snap);
    if (serialized.length > MAX_UI_STATE_BYTES) {
      snap.yFields = snap.yFields.slice(0, 4);
      snap.title = snap.title ? snap.title.slice(0, 64) : null;
    }
    return snap;
  }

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
        extensions: ['csv', 'tsv', 'json', 'xlsx', 'xls'],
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

  async function listRecentTabularAttachmentsWithApi(api, botId) {
    if (!api || !api.attachment || typeof api.attachment.listRecent !== 'function' || !botId) {
      return [];
    }
    try {
      var list = await api.attachment.listRecent({ botId: botId, limit: 20 });
      var rows = Array.isArray(list) ? list : (list && Array.isArray(list.attachments) ? list.attachments : []);
      return rows.filter(function (item) {
        if (!item) return false;
        var name = String(item.name || item.filename || '');
        return TABULAR_EXT_RE.test(name);
      });
    } catch (_err) {
      return [];
    }
  }

  async function loadAttachmentViaHandleWithApi(api, fetchFn, ctx, settings, sheetName) {
    var cfg = normalizeSettings(settings);
    var context = ctx && typeof ctx === 'object' ? ctx : {};
    var att = context.attachment && typeof context.attachment === 'object' ? context.attachment : context;
    var fileName = String(att.name || att.filename || 'attachment.csv');
    var handle = null;
    var streamUrl = context.handleUrl || '';
    var hasIds = Boolean(att.uploadId || att.id || att.entryId);

    async function requestHandle() {
      if (!api || !api.attachment || typeof api.attachment.getHandle !== 'function' || !hasIds) {
        return null;
      }
      return api.attachment.getHandle({
        botId: att.botId || context.botId,
        id: att.uploadId || att.id || att.entryId,
        attachmentId: att.uploadId || att.id || att.entryId,
        entryId: att.entryId || att.uploadId || att.id,
        source: att.source || 'uploads',
      });
    }

    if (!streamUrl) {
      handle = await requestHandle();
      streamUrl = (handle && handle.url) || '';
    }
    if (!streamUrl) {
      throw new Error('缺少可用的附件流式句柄 URL');
    }
    if (typeof fetchFn !== 'function') {
      throw new Error('当前环境缺少 fetch');
    }
    var response = await fetchFn(streamUrl);
    if ((!response || (typeof response.ok === 'boolean' && !response.ok)) && context.handleUrl && !handle && hasIds) {
      handle = await requestHandle();
      if (handle && handle.url) {
        streamUrl = handle.url;
        response = await fetchFn(streamUrl);
      }
    }
    if (!response || (typeof response.ok === 'boolean' && !response.ok)) {
      throw new Error('读取附件内容失败: ' + (response ? response.status : 'no response'));
    }
    var buffer = await response.arrayBuffer();
    if (!X || typeof X.parseSpreadsheetBuffer !== 'function') {
      throw new Error('表格解析器 xlsx.js 未加载');
    }
    var effectiveName = (handle && handle.name) || fileName;
    var parsed = await X.parseSpreadsheetBuffer(buffer, effectiveName, {
      maxRows: cfg.maxRows,
      sheetName: sheetName,
    });
    return {
      fileName: effectiveName,
      handleUrl: streamUrl,
      buffer: buffer,
      dataset: parsed,
    };
  }

  async function writeInsightDraftWithApi(api, botId, spec, relPath) {
    if (!spec) throw new Error('请先生成图表');
    if (!api) throw new Error('Bridge 不可用');
    var text = M.buildGroupInsightMessage(spec, relPath);
    if (api.chat && typeof api.chat.setDraft === 'function') {
      return api.chat.setDraft({ botId: botId, text: text, mode: 'replace' });
    }
    if (api.ui && typeof api.ui.draftMessage === 'function') {
      return api.ui.draftMessage({ botId: botId, text: text });
    }
    throw new Error('当前容器不支持写入草稿 (chat.setDraft)');
  }

  function extractChartFromToolResult(payload) {
    if (!payload || typeof payload !== 'object') return null;
    if (payload.chart && typeof payload.chart === 'object') {
      return M.sanitizeChartSpec(payload.chart, payload.chart.groupId);
    }
    var structured = payload.structuredContent;
    if (structured && typeof structured === 'object') {
      if (structured.chart && typeof structured.chart === 'object') {
        return M.sanitizeChartSpec(structured.chart, structured.chart.groupId);
      }
      if (Array.isArray(structured.charts) && structured.charts.length > 0) {
        return { listSummary: structured.charts, storage: structured.storage || 'workspace' };
      }
    }
    if (Array.isArray(payload.charts) && payload.charts.length > 0) {
      return { listSummary: payload.charts, storage: payload.storage || 'workspace' };
    }
    return null;
  }

  function resolveCommandArgsEffect(argsStr, savedCharts, dataFiles, recentAttachments) {
    var trimmed = typeof argsStr === 'string' ? argsStr.trim() : '';
    if (!trimmed) return null;
    var lower = trimmed.toLowerCase();
    if (M.CHART_TYPES.indexOf(lower) >= 0) {
      return { kind: 'chartType', chartType: lower };
    }
    var saved = Array.isArray(savedCharts) ? savedCharts : [];
    var hitChart = saved.find(function (c) {
      return c && ((c.id && String(c.id).toLowerCase() === lower) || (c.title && String(c.title).toLowerCase().indexOf(lower) >= 0));
    });
    if (hitChart) return { kind: 'savedChart', chart: hitChart };
    var files = Array.isArray(dataFiles) ? dataFiles : [];
    var hitFile = files.find(function (f) {
      return f && f.relativePath && f.relativePath.toLowerCase().indexOf(lower) >= 0;
    });
    if (hitFile) return { kind: 'workspaceFile', relativePath: hitFile.relativePath };
    var atts = Array.isArray(recentAttachments) ? recentAttachments : [];
    var hitAtt = atts.find(function (a) {
      return a && (a.name || a.filename) && String(a.name || a.filename).toLowerCase().indexOf(lower) >= 0;
    });
    if (hitAtt) return { kind: 'attachment', attachment: hitAtt };
    return null;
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
    DEFAULT_SETTINGS: DEFAULT_SETTINGS,
    normalizeSettings: normalizeSettings,
    compactUiStateSnapshot: compactUiStateSnapshot,
    indexWorkspaces: indexWorkspaces,
    hasBoundProjectInMap: hasBoundProjectInMap,
    pickDefaultGroupIdFromData: pickDefaultGroupIdFromData,
    fetchRosterWithApi: fetchRosterWithApi,
    scanWorkspaceDataFilesWithApi: scanWorkspaceDataFilesWithApi,
    listRecentTabularAttachmentsWithApi: listRecentTabularAttachmentsWithApi,
    loadAttachmentViaHandleWithApi: loadAttachmentViaHandleWithApi,
    writeInsightDraftWithApi: writeInsightDraftWithApi,
    extractChartFromToolResult: extractChartFromToolResult,
    resolveCommandArgsEffect: resolveCommandArgsEffect,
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

  var slotMode = (document.body && document.body.dataset && document.body.dataset.slot) || 'chat-right-panel';

  var state = {
    slot: slotMode,
    bots: [],
    workspacesById: Object.create(null),
    selectedGroupId: null,
    storageKind: 'kv',
    savedCharts: [],
    dataFiles: [],
    recentAttachments: [],
    activeSavedPath: null,
    activeSourceFile: null,
    activeAttachmentCtx: null,
    activeAttachmentBuffer: null,
    activeSheets: [],
    activeSheet: null,
    rawDataset: null,
    currentSpec: null,
    lastSavedRelPath: null,
    lastHtmlRelPath: null,
    lastPngDataUrl: null,
    settings: Object.assign({}, DEFAULT_SETTINGS),
    restoredUiState: null,
    pendingToolContext: null,
    isDark: false,
    tableCollapsed: false,
    chartInstance: null,
    resizeObserver: null,
    toastTimer: null,
    uiStateTimer: null,
    mcpSeq: 0,
  };

  var els = {
    groupSelect: document.getElementById('group-select'),
    storageBadge: document.getElementById('storage-badge'),
    settingsBadge: document.getElementById('settings-badge'),
    sheetWrap: document.getElementById('sheet-wrap'),
    sheetSelect: document.getElementById('sheet-select'),
    btnLoadSample: document.getElementById('btn-load-sample'),
    btnPasteData: document.getElementById('btn-paste-data'),
    btnRefresh: document.getElementById('btn-refresh'),
    recentAttachmentsCount: document.getElementById('recent-attachments-count'),
    recentAttachmentsList: document.getElementById('recent-attachments-list'),
    savedCount: document.getElementById('saved-charts-count'),
    savedChartsList: document.getElementById('saved-charts-list'),
    filesCount: document.getElementById('data-files-count'),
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
    btnCopyHtml: document.getElementById('btn-copy-html'),
    toast: document.getElementById('toast'),
  };

  function bridge() {
    return typeof window !== 'undefined' ? window.codync : null;
  }

  function showToast(msg, isSuccess) {
    if (!els.toast) return;
    els.toast.textContent = msg;
    els.toast.classList.remove('hidden');
    els.toast.style.border = isSuccess ? '1px solid var(--success)' : 'none';
    clearTimeout(state.toastTimer);
    state.toastTimer = setTimeout(function () {
      els.toast.classList.add('hidden');
    }, 2600);
  }

  function postMcpRpc(method, params, withId) {
    if (typeof window === 'undefined' || !window.parent || window.parent === window) return;
    var msg = { jsonrpc: '2.0', method: method, params: params || {} };
    if (withId) msg.id = 'mcp_' + (++state.mcpSeq);
    try {
      window.parent.postMessage(msg, '*');
    } catch (_err) {}
  }

  function notifyCardSize() {
    if (state.slot !== 'message-card' || typeof document === 'undefined') return;
    var height = Math.max(180, Math.min(480, document.documentElement ? document.documentElement.scrollHeight : 280));
    postMcpRpc('ui/size-change', { height: height }, false);
  }

  function applyTheme(resolved) {
    state.isDark = resolved === 'dark';
    document.documentElement.setAttribute('data-theme', state.isDark ? 'dark' : 'light');
    renderChartVisual();
  }

  function updateSettingsBadge() {
    if (!els.settingsBadge) return;
    els.settingsBadge.textContent =
      '默认 ' + state.settings.defaultChartType + ' · ' + state.settings.maxRows + '行' +
      (state.settings.showLegend ? '' : ' · 隐藏图例');
  }

  function schedulePersistUiState() {
    var api = bridge();
    if (!api || !api.ui || typeof api.ui.setState !== 'function') return;
    clearTimeout(state.uiStateTimer);
    state.uiStateTimer = setTimeout(function () {
      var snap = compactUiStateSnapshot({
        slot: state.slot,
        selectedGroupId: state.selectedGroupId,
        activeSavedPath: state.activeSavedPath,
        activeSourceFile: state.activeSourceFile,
        activeSheet: state.activeSheet,
        chartType: els.cfgType ? els.cfgType.value : (state.currentSpec && state.currentSpec.chartType),
        agg: els.cfgAgg ? els.cfgAgg.value : 'sum',
        sort: els.cfgSort ? els.cfgSort.value : 'desc',
        topN: els.cfgTopn ? (parseInt(els.cfgTopn.value, 10) || 30) : 30,
        xField: els.cfgX ? els.cfgX.value : null,
        yFields: els.cfgYList ? getSelectedYFields() : [],
        seriesField: els.cfgSeries ? els.cfgSeries.value : null,
        title: els.cfgTitle ? els.cfgTitle.value : (state.currentSpec && state.currentSpec.title),
        chartId: els.cfgId ? els.cfgId.value : (state.currentSpec && state.currentSpec.id),
        tableCollapsed: state.tableCollapsed,
      });
      void api.ui.setState(snap).catch(function () {});
    }, 150);
  }

  function renderStorageBadge() {
    if (!els.storageBadge) return;
    var hasWs = hasBoundProjectInMap(state.workspacesById, state.selectedGroupId);
    state.storageKind = hasWs ? 'workspace' : 'kv';
    els.storageBadge.className = 'pill ' + (hasWs ? 'pill-ws' : 'pill-kv');
    els.storageBadge.textContent = hasWs ? '共享工作区 (.codync/charts)' : 'KV Fallback';
  }

  function renderGroupSelector() {
    if (!els.groupSelect) return;
    els.groupSelect.innerHTML = '';
    var list = state.bots.length ? state.bots : [{ id: state.selectedGroupId || 'default', name: '当前会话', kind: 'bot' }];
    list.forEach(function (bot) {
      var opt = document.createElement('option');
      opt.value = bot.id;
      var hasWs = hasBoundProjectInMap(state.workspacesById, bot.id);
      opt.textContent = (bot.kind === 'group' ? '[群] ' : '') + (bot.name || bot.id) + (hasWs ? ' · 工作区' : '');
      els.groupSelect.appendChild(opt);
    });
    if (state.selectedGroupId) {
      els.groupSelect.value = state.selectedGroupId;
    }
  }

  function renderSheetSelector(sheets, activeSheet) {
    if (!els.sheetWrap || !els.sheetSelect) return;
    if (!Array.isArray(sheets) || sheets.length <= 1) {
      els.sheetWrap.classList.add('hidden');
      els.sheetSelect.innerHTML = '';
      return;
    }
    els.sheetWrap.classList.remove('hidden');
    els.sheetSelect.innerHTML = '';
    sheets.forEach(function (name) {
      var opt = document.createElement('option');
      opt.value = name;
      opt.textContent = name;
      els.sheetSelect.appendChild(opt);
    });
    if (activeSheet) els.sheetSelect.value = activeSheet;
  }

  function renderSavedChartsList() {
    if (!els.savedChartsList || !els.savedCount) return;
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
      btn.className = 'list-item' + (state.activeSavedPath === item.id ? ' active' : '');
      var t = document.createElement('div');
      t.className = 'list-item-title';
      t.textContent = item.title || item.id;
      var meta = document.createElement('div');
      meta.className = 'list-item-meta';
      meta.textContent = (M.CHART_TYPE_LABELS[item.chartType] || item.chartType) + ' · ' + (item.relativePath || item.id);
      btn.appendChild(t);
      btn.appendChild(meta);
      btn.addEventListener('click', function () {
        void openSavedChart(item);
      });
      els.savedChartsList.appendChild(btn);
    });
  }

  function renderDataFilesList() {
    if (!els.dataFilesList || !els.filesCount) return;
    els.filesCount.textContent = String(state.dataFiles.length);
    els.dataFilesList.innerHTML = '';
    if (state.dataFiles.length === 0) {
      var empty = document.createElement('div');
      empty.className = 'meta-text';
      empty.textContent = state.storageKind === 'workspace' ? '未扫到 .csv / .tsv / .xlsx / .json' : '当前会话未绑定工作区';
      els.dataFilesList.appendChild(empty);
      return;
    }
    state.dataFiles.forEach(function (file) {
      var btn = document.createElement('button');
      btn.type = 'button';
      btn.className = 'list-item' + (state.activeSourceFile === file.relativePath ? ' active' : '');
      var t = document.createElement('div');
      t.className = 'list-item-title';
      t.textContent = file.relativePath;
      var meta = document.createElement('div');
      meta.className = 'list-item-meta';
      meta.textContent = Math.max(1, Math.round((file.size || 0) / 1024)) + ' KB';
      btn.appendChild(t);
      btn.appendChild(meta);
      btn.addEventListener('click', function () {
        void loadWorkspaceDataset(file.relativePath);
      });
      els.dataFilesList.appendChild(btn);
    });
  }

  function renderRecentAttachmentsList() {
    if (!els.recentAttachmentsList || !els.recentAttachmentsCount) return;
    els.recentAttachmentsCount.textContent = String(state.recentAttachments.length);
    els.recentAttachmentsList.innerHTML = '';
    if (state.recentAttachments.length === 0) {
      var empty = document.createElement('div');
      empty.className = 'meta-text';
      empty.textContent = '暂无最近表格附件';
      els.recentAttachmentsList.appendChild(empty);
      return;
    }
    state.recentAttachments.forEach(function (att) {
      var name = att.name || att.filename || att.id || '附件';
      var btn = document.createElement('button');
      btn.type = 'button';
      btn.className = 'list-item' + (state.activeSourceFile === name ? ' active' : '');
      var t = document.createElement('div');
      t.className = 'list-item-title';
      t.textContent = name;
      var meta = document.createElement('div');
      meta.className = 'list-item-meta';
      meta.textContent = (att.source || 'uploads') + (att.size ? (' · ' + Math.max(1, Math.round(att.size / 1024)) + ' KB') : '');
      btn.appendChild(t);
      btn.appendChild(meta);
      btn.addEventListener('click', function () {
        void loadAttachmentContext({ attachment: Object.assign({ botId: state.selectedGroupId }, att) });
      });
      els.recentAttachmentsList.appendChild(btn);
    });
  }

  function populateFieldSelectors(columns, selectedX, selectedY, selectedSeries) {
    if (!els.cfgX || !els.cfgSeries || !els.cfgYList) return;
    els.cfgX.innerHTML = '';
    els.cfgSeries.innerHTML = '<option value="">（不分组）</option>';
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
    if (selectedX && columns.indexOf(selectedX) >= 0) els.cfgX.value = selectedX;
    if (selectedSeries && columns.indexOf(selectedSeries) >= 0) els.cfgSeries.value = selectedSeries;

    els.cfgYList.innerHTML = '';
    columns.forEach(function (col) {
      var lbl = document.createElement('label');
      lbl.className = 'chk-chip';
      var chk = document.createElement('input');
      chk.type = 'checkbox';
      chk.value = col;
      chk.checked = selectedY.indexOf(col) >= 0;
      chk.addEventListener('change', rebuildSpecFromControls);
      var span = document.createElement('span');
      span.textContent = col;
      lbl.appendChild(chk);
      lbl.appendChild(span);
      els.cfgYList.appendChild(lbl);
    });
  }

  function getSelectedYFields() {
    if (!els.cfgYList) return [];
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
    var xField = (els.cfgX && els.cfgX.value) || state.rawDataset.columns[0];
    var yFields = els.cfgYList ? getSelectedYFields() : (state.currentSpec && state.currentSpec.yFields) || [];
    var seriesField = (els.cfgSeries && els.cfgSeries.value) || null;
    var agg = (els.cfgAgg && els.cfgAgg.value) || 'sum';
    var sort = (els.cfgSort && els.cfgSort.value) || 'desc';
    var topN = Math.min(200, Math.max(1, parseInt(els.cfgTopn && els.cfgTopn.value, 10) || 30));
    var chartType = (els.cfgType && els.cfgType.value) || state.settings.defaultChartType || 'bar';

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

    var title = (els.cfgTitle && els.cfgTitle.value.trim()) ||
      (state.activeSourceFile ? state.activeSourceFile + ' 分析' : '交互数据图表');
    var chartId = M.sanitizeChartId((els.cfgId && els.cfgId.value.trim()) || title);
    var truncNote = state.rawDataset.truncated
      ? (' · 已截断至前 ' + state.rawDataset.rows.length + '/' + state.rawDataset.totalRows + ' 行')
      : '';
    var sheetNote = state.activeSheet && state.activeSheets.length > 1 ? (' · Sheet: ' + state.activeSheet) : '';

    state.currentSpec = M.sanitizeChartSpec({
      id: chartId,
      groupId: state.selectedGroupId || 'default',
      title: title,
      subtitle: (state.activeSourceFile ? '来源: ' + state.activeSourceFile : '数据集') +
        sheetNote + ' · 聚合: ' + (M.AGG_LABELS[agg] || agg) + truncNote,
      chartType: chartType,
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
    schedulePersistUiState();
  }

  function renderKpis(kpis, container) {
    if (!container) return;
    container.innerHTML = '';
    if (state.slot === 'message-card') {
      (kpis || []).slice(0, 4).forEach(function (k) {
        var pill = document.createElement('span');
        pill.className = 'card-kpi-pill';
        pill.textContent = (k.label || '') + ': ' + String(k.value == null ? '' : k.value) + (k.unit ? ' ' + k.unit : '');
        container.appendChild(pill);
      });
      return;
    }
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
    if (!els.tableMeta || !els.dataTableWrap) return;
    var spec = state.currentSpec;
    var rows = spec && Array.isArray(spec.dataRows) ? spec.dataRows : [];
    var cols = spec && Array.isArray(spec.columns) ? spec.columns : [];
    var previewRows = state.rawDataset && Array.isArray(state.rawDataset.rows) && state.slot === 'attachment-viewer'
      ? state.rawDataset.rows
      : rows;
    var previewCols = state.rawDataset && Array.isArray(state.rawDataset.columns) && state.slot === 'attachment-viewer'
      ? state.rawDataset.columns
      : cols;
    var truncInfo = state.rawDataset && state.rawDataset.truncated
      ? (' (上限 ' + state.settings.maxRows + ')')
      : '';
    els.tableMeta.textContent = previewRows.length + ' 行 · ' + previewCols.length + ' 列' + truncInfo;
    els.dataTableWrap.classList.toggle('hidden', state.tableCollapsed);
    els.dataTableWrap.innerHTML = '';
    if ((!spec && !state.rawDataset) || previewRows.length === 0 || previewCols.length === 0) return;

    var table = document.createElement('table');
    var thead = document.createElement('thead');
    var hr = document.createElement('tr');
    previewCols.forEach(function (c) {
      var th = document.createElement('th');
      th.textContent = c;
      hr.appendChild(th);
    });
    thead.appendChild(hr);
    table.appendChild(thead);

    var tbody = document.createElement('tbody');
    var cap = Math.min(previewRows.length, Math.max(10, Math.min(200, state.settings.maxRows)));
    previewRows.slice(0, cap).forEach(function (r) {
      var tr = document.createElement('tr');
      previewCols.forEach(function (c) {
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
    if (!els.chartHeading || !els.chartSubheading || !els.chartCanvas || !els.kpiBoard) return;
    var spec = state.currentSpec;
    if (!spec) {
      els.chartHeading.textContent = '暂无图表';
      els.chartSubheading.textContent = state.slot === 'attachment-viewer'
        ? '等待表格附件数据…'
        : '选择工作区数据集、表格附件或点击「示例数据」开始';
      els.chartCanvas.classList.remove('hidden');
      els.kpiBoard.classList.add('hidden');
      if (state.chartInstance) state.chartInstance.clear();
      return;
    }

    els.chartHeading.textContent = spec.title;
    els.chartSubheading.textContent = spec.subtitle || '';
    if (els.cfgType && els.cfgType.value !== spec.chartType) {
      els.cfgType.value = spec.chartType;
    }

    if (spec.chartType === 'kpi') {
      els.chartCanvas.classList.add('hidden');
      els.kpiBoard.classList.remove('hidden');
      renderKpis(spec.kpiCards, els.kpiBoard);
      notifyCardSize();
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
    var option = M.buildEChartsOption(spec, state.isDark, {
      showLegend: state.settings.showLegend,
      compact: state.slot === 'message-card',
    });
    state.chartInstance.setOption(option, true);
    notifyCardSize();
  }

  function renderAllVisuals() {
    var kpis = state.currentSpec ? state.currentSpec.kpiCards : [];
    renderKpis(kpis, els.kpiStrip);
    renderChartVisual();
    renderDataTable();
  }

  function applySettings(rawSettings, shouldRerender) {
    var prevMax = state.settings.maxRows;
    var prevDefault = state.settings.defaultChartType;
    state.settings = normalizeSettings(rawSettings);
    updateSettingsBadge();
    if (els.cfgType && (!state.currentSpec || state.currentSpec.chartType === prevDefault)) {
      els.cfgType.value = state.settings.defaultChartType;
      if (state.currentSpec && shouldRerender) {
        state.currentSpec = Object.assign({}, state.currentSpec, { chartType: state.settings.defaultChartType });
      }
    }
    if (shouldRerender && state.activeAttachmentBuffer && state.activeAttachmentCtx && prevMax !== state.settings.maxRows && X) {
      void X.parseSpreadsheetBuffer(state.activeAttachmentBuffer, state.activeSourceFile, {
        maxRows: state.settings.maxRows,
        sheetName: state.activeSheet,
      }).then(function (ds) {
        loadDatasetObject(state.activeSourceFile, ds, els.cfgTitle ? els.cfgTitle.value : undefined);
      }).catch(function () {});
      return;
    }
    if (shouldRerender) renderChartVisual();
  }

  function loadDatasetObject(label, dataset, customTitle, preferredOpts) {
    state.activeSourceFile = label;
    state.activeSavedPath = null;
    state.rawDataset = dataset;
    state.activeSheets = Array.isArray(dataset.sheets) ? dataset.sheets : [];
    state.activeSheet = dataset.activeSheet || null;
    renderSheetSelector(state.activeSheets, state.activeSheet);

    var numCols = M.detectNumericColumns(dataset.columns, dataset.rows);
    var opts = preferredOpts && typeof preferredOpts === 'object' ? preferredOpts : {};
    var xField = (opts.xField && dataset.columns.indexOf(opts.xField) >= 0) ? opts.xField : (dataset.columns[0] || '');
    var yCols = numCols.filter(function (c) { return c !== xField; });
    var defaultY = yCols.length > 0 ? yCols.slice(0, 2) : (dataset.columns[1] ? [dataset.columns[1]] : []);
    var ySelected = Array.isArray(opts.yFields) && opts.yFields.length > 0
      ? opts.yFields.filter(function (c) { return dataset.columns.indexOf(c) >= 0; })
      : defaultY;
    if (ySelected.length === 0) ySelected = defaultY;

    if (els.cfgTitle) els.cfgTitle.value = customTitle || (label ? label + ' 分析' : '数据探索图表');
    if (els.cfgId) els.cfgId.value = M.sanitizeChartId((els.cfgTitle && els.cfgTitle.value) || label || 'chart');
    if (els.cfgType) {
      els.cfgType.value = (opts.chartType && M.CHART_TYPES.indexOf(opts.chartType) >= 0)
        ? opts.chartType
        : (state.settings.defaultChartType || 'bar');
    }
    populateFieldSelectors(dataset.columns, xField, ySelected, opts.seriesField || null);
    renderSavedChartsList();
    renderDataFilesList();
    renderRecentAttachmentsList();
    rebuildSpecFromControls();
  }

  async function loadWorkspaceDataset(relativePath) {
    var api = bridge();
    if (!api || !api.workspace) return;
    try {
      var lower = String(relativePath || '').toLowerCase();
      var dataset;
      if ((lower.endsWith('.xlsx') || lower.endsWith('.xls')) && typeof api.workspace.readBinary === 'function' && X) {
        var binRes = await api.workspace.readBinary({ botId: state.selectedGroupId, relativePath: relativePath });
        var rawB64 = binRes && (binRes.base64 || binRes.content || '');
        var binary = atob(rawB64);
        var bytes = new Uint8Array(binary.length);
        for (var i = 0; i < binary.length; i++) bytes[i] = binary.charCodeAt(i);
        state.activeAttachmentBuffer = bytes.buffer;
        state.activeAttachmentCtx = null;
        dataset = await X.parseSpreadsheetBuffer(bytes.buffer, relativePath, { maxRows: state.settings.maxRows });
      } else if (typeof api.workspace.readText === 'function') {
        var res = await api.workspace.readText({ botId: state.selectedGroupId, relativePath: relativePath });
        state.activeAttachmentBuffer = null;
        state.activeAttachmentCtx = null;
        var parsed = M.parseDatasetText(relativePath, res.content || '');
        dataset = {
          columns: parsed.columns,
          rows: parsed.rows.slice(0, state.settings.maxRows),
          totalRows: parsed.rows.length,
          truncated: parsed.rows.length > state.settings.maxRows,
          sheets: [],
          activeSheet: null,
        };
      }
      if (dataset) {
        loadDatasetObject(relativePath, dataset, relativePath.split('/').pop() + ' 图表');
      }
    } catch (err) {
      showToast('读取数据集失败: ' + (err && err.message ? err.message : '未知错误'));
    }
  }

  async function loadAttachmentContext(ctx, sheetName) {
    var api = bridge();
    if (!ctx) return;
    state.activeAttachmentCtx = ctx;
    var att = ctx.attachment || ctx;
    if (att.botId) state.selectedGroupId = att.botId;
    try {
      var loaded = await loadAttachmentViaHandleWithApi(api, typeof fetch === 'function' ? fetch.bind(window) : null, ctx, state.settings, sheetName);
      state.activeAttachmentBuffer = loaded.buffer;
      var restored = state.restoredUiState && state.restoredUiState.activeSourceFile === loaded.fileName
        ? state.restoredUiState
        : null;
      loadDatasetObject(loaded.fileName, loaded.dataset, loaded.fileName + ' 图表', restored || undefined);
      showToast('已解析附件: ' + loaded.fileName, true);
    } catch (err) {
      showToast('读取附件失败: ' + (err && err.message ? err.message : '未知错误'));
    }
  }

  async function openSavedChart(item) {
    var api = bridge();
    try {
      var spec = await loadChartSpecWithApi(api, state.workspacesById, state.selectedGroupId, item);
      if (!spec) return showToast('未能读取该图表');
      state.activeSavedPath = spec.id;
      state.activeSourceFile = spec.sourceFile || null;
      state.activeAttachmentBuffer = null;
      state.rawDataset = { columns: spec.columns || [], rows: spec.dataRows || [] };
      state.currentSpec = spec;
      if (els.cfgTitle) els.cfgTitle.value = spec.title || '';
      if (els.cfgId) els.cfgId.value = spec.id || '';
      if (els.cfgType) els.cfgType.value = spec.chartType || 'bar';
      if (els.cfgAgg) els.cfgAgg.value = spec.agg || 'sum';
      if (els.cfgSort) els.cfgSort.value = (spec.echartsThemeHints && spec.echartsThemeHints.sort) || 'desc';
      if (els.cfgTopn) els.cfgTopn.value = String((spec.echartsThemeHints && spec.echartsThemeHints.topN) || 30);
      populateFieldSelectors(spec.columns || [], spec.xField, spec.yFields || [], spec.seriesField);
      renderSavedChartsList();
      renderDataFilesList();
      renderAllVisuals();
      schedulePersistUiState();
    } catch (err) {
      showToast('打开图表失败: ' + (err && err.message ? err.message : '未知错误'));
    }
  }

  async function handleSaveSpec() {
    if (!state.currentSpec) return showToast('请先生成图表');
    try {
      var saved = await saveChartSpecWithApi(bridge(), state.workspacesById, state.selectedGroupId, state.currentSpec);
      state.currentSpec = saved.spec;
      state.activeSavedPath = saved.spec.id;
      state.lastSavedRelPath = saved.relativePath;
      var listRes = await listSavedChartsWithApi(bridge(), state.workspacesById, state.selectedGroupId);
      state.savedCharts = listRes.charts;
      renderSavedChartsList();
      showToast('已保存图表：' + saved.relativePath, true);
    } catch (err) {
      showToast('保存失败: ' + (err && err.message ? err.message : '未知错误'));
    }
  }

  function renderOffscreenSvg() {
    if (typeof window.echarts === 'undefined' || !state.currentSpec || state.currentSpec.chartType === 'kpi') {
      return null;
    }
    var box = document.createElement('div');
    box.style.cssText = 'position:fixed;left:-9999px;top:-9999px;width:820px;height:440px;';
    document.body.appendChild(box);
    var inst = null;
    try {
      inst = window.echarts.init(box, null, { renderer: 'svg' });
      inst.setOption(M.buildEChartsOption(state.currentSpec, false, { showLegend: state.settings.showLegend }), true);
      var svgEl = box.querySelector('svg');
      return svgEl ? svgEl.outerHTML : null;
    } finally {
      if (inst) inst.dispose();
      box.remove();
    }
  }

  async function handleExportSvg() {
    if (!state.currentSpec) return showToast('请先生成图表');
    if (state.currentSpec.chartType === 'kpi') return showToast('KPI 指标卡请使用「离线 HTML」导出');
    try {
      var svgStr = renderOffscreenSvg();
      if (!svgStr) return showToast('未能生成 SVG');
      var res = await exportSvgWithApi(bridge(), state.workspacesById, state.selectedGroupId, state.currentSpec.id, svgStr);
      if (navigator.clipboard && typeof navigator.clipboard.writeText === 'function') {
        await navigator.clipboard.writeText(svgStr).catch(function () {});
      }
      showToast(res.relativePath ? ('SVG 已保存并复制：' + res.relativePath) : '已复制 SVG 源码到剪贴板', true);
    } catch (err) {
      showToast('导出 SVG 失败: ' + (err && err.message ? err.message : '未知错误'));
    }
  }

  async function handleExportHtml() {
    if (!state.currentSpec) return showToast('请先生成图表');
    try {
      var svgStr = state.currentSpec.chartType === 'kpi' ? null : renderOffscreenSvg();
      var res = await exportHtmlWithApi(bridge(), state.workspacesById, state.selectedGroupId, state.currentSpec, svgStr);
      state.lastHtmlRelPath = res.relativePath;
      if (els.htmlOutput) els.htmlOutput.value = res.html;
      if (els.htmlPathNote) {
        els.htmlPathNote.textContent = res.relativePath
          ? ('已保存至工作区：' + res.relativePath)
          : 'KV 模式未绑定工作区，可直接复制下方离线 HTML';
      }
      if (els.htmlModal) els.htmlModal.classList.remove('hidden');
    } catch (err) {
      showToast('导出 HTML 失败: ' + (err && err.message ? err.message : '未知错误'));
    }
  }

  function handleOpenPngModal() {
    if (!state.currentSpec) return showToast('请先生成图表');
    if (!state.chartInstance || state.currentSpec.chartType === 'kpi') {
      return showToast('KPI 指标卡暂不支持 PNG 截图');
    }
    var dataUrl = state.chartInstance.getDataURL({
      type: 'png',
      pixelRatio: 2,
      backgroundColor: state.isDark ? '#111827' : '#ffffff',
    });
    state.lastPngDataUrl = dataUrl;
    if (els.pngPreviewImg) els.pngPreviewImg.src = dataUrl;
    if (els.pngStatusNote) els.pngStatusNote.textContent = '高清 2x PNG 已生成，可直接复制或写入工作区';
    if (els.pngModal) els.pngModal.classList.remove('hidden');
  }

  async function handleCopyPng() {
    if (!state.lastPngDataUrl) return;
    try {
      if (typeof ClipboardItem === 'undefined' || !navigator.clipboard || typeof navigator.clipboard.write !== 'function') {
        return showToast('当前环境不支持图像剪贴板写入');
      }
      var res = await fetch(state.lastPngDataUrl);
      var blob = await res.blob();
      await navigator.clipboard.write([new ClipboardItem({ 'image/png': blob })]);
      showToast('已复制 PNG 到剪贴板', true);
    } catch (err) {
      showToast('复制 PNG 失败: ' + (err && err.message ? err.message : '未知错误'));
    }
  }

  async function handleSavePngWorkspace() {
    if (!state.currentSpec || !state.lastPngDataUrl) return;
    try {
      var res = await savePngWithApi(bridge(), state.selectedGroupId, state.currentSpec.id, state.lastPngDataUrl);
      if (res && res.ok) {
        if (els.pngStatusNote) els.pngStatusNote.textContent = '已落盘：' + res.relativePath;
        showToast('已写入工作区 PNG：' + res.relativePath, true);
      } else {
        if (els.pngStatusNote) els.pngStatusNote.textContent = '该群未绑定/索引工作区，请复制 PNG 或导出 SVG/HTML';
        showToast('未索引工作区，建议复制 PNG 或导出 SVG/HTML');
      }
    } catch (err) {
      showToast('落盘 PNG 失败: ' + (err && err.message ? err.message : '未知错误'));
    }
  }

  async function handleDraftAction() {
    if (!state.currentSpec) return showToast('请先生成图表');
    try {
      await writeInsightDraftWithApi(bridge(), state.selectedGroupId, state.currentSpec, state.lastSavedRelPath);
      showToast('已写入摘要到草稿框', true);
    } catch (err) {
      showToast('写入草稿失败: ' + (err && err.message ? err.message : '未知错误'));
    }
  }

  async function handleCommandInvoked(payload) {
    if (!payload || typeof payload !== 'object') return;
    if (payload.botId) state.selectedGroupId = payload.botId;
    var effect = resolveCommandArgsEffect(
      payload.args || '',
      state.savedCharts,
      state.dataFiles,
      state.recentAttachments,
    );
    if (!effect) {
      await refreshGroupContent();
      return;
    }
    if (effect.kind === 'chartType') {
      if (els.cfgType) els.cfgType.value = effect.chartType;
      if (state.rawDataset) rebuildSpecFromControls();
      else if (state.currentSpec) {
        state.currentSpec = Object.assign({}, state.currentSpec, { chartType: effect.chartType });
        renderAllVisuals();
      }
      showToast('已切换图表类型: ' + effect.chartType, true);
    } else if (effect.kind === 'savedChart') {
      await openSavedChart(effect.chart);
    } else if (effect.kind === 'workspaceFile') {
      await loadWorkspaceDataset(effect.relativePath);
    } else if (effect.kind === 'attachment') {
      await loadAttachmentContext({ attachment: Object.assign({ botId: state.selectedGroupId }, effect.attachment) });
    }
  }

  async function refreshGroupContent() {
    var api = bridge();
    renderStorageBadge();
    if (state.slot === 'message-card') {
      if (!state.currentSpec) {
        try {
          var cardSaved = await listSavedChartsWithApi(api, state.workspacesById, state.selectedGroupId);
          state.savedCharts = cardSaved.charts;
          if (state.savedCharts.length > 0) {
            await openSavedChart(state.savedCharts[0]);
            return;
          }
        } catch (_err) {}
      }
      return;
    }
    try {
      var results = await Promise.all([
        listSavedChartsWithApi(api, state.workspacesById, state.selectedGroupId),
        scanWorkspaceDataFilesWithApi(api, state.workspacesById, state.selectedGroupId),
        listRecentTabularAttachmentsWithApi(api, state.selectedGroupId),
      ]);
      state.savedCharts = results[0].charts;
      state.dataFiles = results[1];
      state.recentAttachments = results[2];
      renderSavedChartsList();
      renderDataFilesList();
      renderRecentAttachmentsList();

      if (state.slot === 'attachment-viewer') {
        if (state.pendingToolContext && (state.pendingToolContext.attachment || state.pendingToolContext.handleUrl)) {
          var ctx = state.pendingToolContext;
          state.pendingToolContext = null;
          await loadAttachmentContext(ctx);
        }
        return;
      }

      if (state.restoredUiState && !state.currentSpec) {
        var r = state.restoredUiState;
        if (r.activeSavedPath) {
          var hit = state.savedCharts.find(function (c) { return c.id === r.activeSavedPath; });
          if (hit) {
            await openSavedChart(hit);
            return;
          }
        }
        if (r.activeSourceFile) {
          var fHit = state.dataFiles.find(function (f) { return f.relativePath === r.activeSourceFile; });
          if (fHit) {
            await loadWorkspaceDataset(fHit.relativePath);
            return;
          }
        }
      }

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
    var api = bridge();
    var roster = await fetchRosterWithApi(api, isInitial);
    state.bots = roster.bots;
    state.workspacesById = roster.workspacesById;
    if ((isInitial || !state.selectedGroupId) && !(state.pendingToolContext && state.pendingToolContext.botId)) {
      state.selectedGroupId = pickDefaultGroupIdFromData(state.bots, state.workspacesById, roster.activeBotId);
    }
    if (api && api.chat && typeof api.chat.getContext === 'function' && state.selectedGroupId) {
      try {
        var chatCtx = await api.chat.getContext({ botId: state.selectedGroupId, messageLimit: 5 });
        if (chatCtx && chatCtx.botId) state.selectedGroupId = chatCtx.botId;
      } catch (_err) {}
    }
    renderGroupSelector();
    await refreshGroupContent();
  }

  function wireDomEvents() {
    if (els.groupSelect) {
      els.groupSelect.addEventListener('change', function () {
        state.selectedGroupId = els.groupSelect.value;
        state.currentSpec = null;
        state.rawDataset = null;
        state.activeSavedPath = null;
        state.activeSourceFile = null;
        state.activeAttachmentBuffer = null;
        void refreshGroupContent();
      });
    }

    if (els.sheetSelect) {
      els.sheetSelect.addEventListener('change', function () {
        if (!state.activeAttachmentBuffer || !state.activeAttachmentCtx) return;
        void loadAttachmentContext(state.activeAttachmentCtx, els.sheetSelect.value);
      });
    }

    if (els.btnLoadSample) {
      els.btnLoadSample.addEventListener('click', function () {
        state.activeAttachmentBuffer = null;
        state.activeAttachmentCtx = null;
        loadDatasetObject(null, M.parseDatasetText('.csv', M.SAMPLE_CSV), '示例销售数据看板');
      });
    }

    if (els.btnRefresh) {
      els.btnRefresh.addEventListener('click', function () {
        void syncRosterAndContext(false);
      });
    }

    [els.cfgTitle, els.cfgId, els.cfgType, els.cfgAgg, els.cfgX, els.cfgSeries, els.cfgSort, els.cfgTopn].forEach(function (el) {
      if (!el) return;
      el.addEventListener('change', function () {
        if (state.slot === 'message-card' && state.currentSpec && el === els.cfgType) {
          state.currentSpec = Object.assign({}, state.currentSpec, { chartType: els.cfgType.value || 'bar' });
          renderAllVisuals();
          return;
        }
        rebuildSpecFromControls();
      });
    });

    if (els.btnSaveSpec) els.btnSaveSpec.addEventListener('click', function () { void handleSaveSpec(); });
    if (els.btnExportSvg) els.btnExportSvg.addEventListener('click', function () { void handleExportSvg(); });
    if (els.btnExportHtml) els.btnExportHtml.addEventListener('click', function () { void handleExportHtml(); });
    if (els.btnExportPng) els.btnExportPng.addEventListener('click', handleOpenPngModal);
    if (els.btnCopyPng) els.btnCopyPng.addEventListener('click', function () { void handleCopyPng(); });
    if (els.btnSavePngWs) els.btnSavePngWs.addEventListener('click', function () { void handleSavePngWorkspace(); });
    if (els.btnDraftChat) els.btnDraftChat.addEventListener('click', function () { void handleDraftAction(); });

    if (els.btnToggleTable) {
      els.btnToggleTable.addEventListener('click', function () {
        state.tableCollapsed = !state.tableCollapsed;
        renderDataTable();
        schedulePersistUiState();
      });
    }

    if (els.btnPasteData && els.pasteModal) {
      els.btnPasteData.addEventListener('click', function () { els.pasteModal.classList.remove('hidden'); });
    }
    if (els.btnClosePaste && els.pasteModal) {
      els.btnClosePaste.addEventListener('click', function () { els.pasteModal.classList.add('hidden'); });
    }
    if (els.btnCancelPaste && els.pasteModal) {
      els.btnCancelPaste.addEventListener('click', function () { els.pasteModal.classList.add('hidden'); });
    }
    if (els.btnApplyPaste) {
      els.btnApplyPaste.addEventListener('click', function () {
        try {
          var fmt = (els.pasteFormat && els.pasteFormat.value) || '.csv';
          var ds = M.parseDatasetText(fmt, (els.pasteTextarea && els.pasteTextarea.value) || '');
          if (!ds.columns.length || !ds.rows.length) {
            return showToast('未解析到有效数据行');
          }
          if (els.pasteModal) els.pasteModal.classList.add('hidden');
          state.activeAttachmentBuffer = null;
          state.activeAttachmentCtx = null;
          loadDatasetObject(null, {
            columns: ds.columns,
            rows: ds.rows.slice(0, state.settings.maxRows),
            totalRows: ds.rows.length,
            truncated: ds.rows.length > state.settings.maxRows,
            sheets: [],
            activeSheet: null,
          }, (els.pasteTitle && els.pasteTitle.value.trim()) || '粘贴数据图表');
        } catch (err) {
          showToast('解析失败: ' + (err && err.message ? err.message : '格式错误'));
        }
      });
    }

    if (els.btnClosePng && els.pngModal) {
      els.btnClosePng.addEventListener('click', function () { els.pngModal.classList.add('hidden'); });
    }
    if (els.btnCloseHtml && els.htmlModal) {
      els.btnCloseHtml.addEventListener('click', function () { els.htmlModal.classList.add('hidden'); });
    }
    if (els.btnCopyHtml && els.htmlOutput) {
      els.btnCopyHtml.addEventListener('click', function () {
        void navigator.clipboard.writeText(els.htmlOutput.value || '').then(function () {
          showToast('已复制离线 HTML');
        });
      });
    }

    if (typeof window.ResizeObserver === 'function' && els.chartCanvas) {
      state.resizeObserver = new window.ResizeObserver(function () {
        if (state.chartInstance) state.chartInstance.resize();
      });
      state.resizeObserver.observe(els.chartCanvas);
    }
  }

  function handleToolContext(ctx) {
    if (!ctx || typeof ctx !== 'object') return;
    state.pendingToolContext = ctx;
    if (ctx.botId) state.selectedGroupId = ctx.botId;
    if (ctx.attachment && ctx.attachment.botId) state.selectedGroupId = ctx.attachment.botId;
    if (ctx.attachment || ctx.handleUrl) {
      state.slot = 'attachment-viewer';
      if (document.body) document.body.dataset.slot = 'attachment-viewer';
      void loadAttachmentContext(ctx);
      return;
    }
    if (typeof ctx.command === 'string') {
      void handleCommandInvoked(ctx);
      return;
    }
    var cardChart = extractChartFromToolResult(ctx);
    if (cardChart && !cardChart.listSummary) {
      state.currentSpec = cardChart;
      renderAllVisuals();
    }
  }

  function installPassiveMessageListeners() {
    if (typeof window === 'undefined') return;
    window.addEventListener('message', function (event) {
      if (event.source !== window.parent) return;
      var data = event.data;
      if (!data || typeof data !== 'object') return;
      if (data.kind === 'codync-plugin-bridge' && data.type === 'init' && data.toolContext) {
        handleToolContext(data.toolContext);
        return;
      }
      if (data.jsonrpc === '2.0' && data.method === 'ui/notifications/tool-result' && data.params) {
        var extracted = extractChartFromToolResult(data.params);
        if (extracted && !extracted.listSummary) {
          state.currentSpec = extracted;
          renderAllVisuals();
        }
      }
    });
    window.addEventListener('codync-settings', function (ev) {
      var detail = ev && ev.detail;
      var next = detail && detail.settings ? detail.settings : detail;
      applySettings(next, true);
    });
  }

  async function boot() {
    installPassiveMessageListeners();
    wireDomEvents();
    postMcpRpc('ui/initialize', {
      protocolVersion: '2026-01-26',
      clientInfo: { name: 'data-charts', version: '0.2.0' },
    }, true);
    postMcpRpc('ui/notifications/initialized', {}, false);

    var api = bridge();
    if (api) {
      try {
        var theme = await api.ui.getTheme();
        applyTheme(theme && theme.resolved);
      } catch (_err) {
        applyTheme('light');
      }

      if (api.settings && typeof api.settings.get === 'function') {
        try {
          applySettings(await api.settings.get(), false);
        } catch (_err) {
          applySettings(DEFAULT_SETTINGS, false);
        }
      } else {
        updateSettingsBadge();
      }

      if (api.ui && typeof api.ui.getState === 'function') {
        try {
          var savedUi = await api.ui.getState();
          if (savedUi && typeof savedUi === 'object') {
            state.restoredUiState = savedUi;
            if (typeof savedUi.tableCollapsed === 'boolean') state.tableCollapsed = savedUi.tableCollapsed;
            if (savedUi.selectedGroupId && !state.pendingToolContext) {
              state.selectedGroupId = savedUi.selectedGroupId;
            }
          }
        } catch (_err) {}
      }

      var onEvt = (api.events && typeof api.events.on === 'function')
        ? api.events.on
        : (api.host && api.host.watch);
      if (typeof onEvt === 'function') {
        onEvt('theme', function (payload) {
          applyTheme(payload && payload.resolved);
        });
        onEvt('settings:changed', function (payload) {
          var next = payload && payload.settings ? payload.settings : payload;
          applySettings(next, true);
        });
        onEvt('attachment:selected', function (payload) {
          handleToolContext(payload);
        });
        onEvt('command:invoked', function (payload) {
          void handleCommandInvoked(payload);
        });
        onEvt('bots', function () {
          void syncRosterAndContext(false);
        });
      }
    }
    await syncRosterAndContext(true);
  }

  void boot();
})(typeof window !== 'undefined' ? window : globalThis);
