(function (root) {
  'use strict';

  var M = (typeof module !== 'undefined' && module.exports)
    ? require('./charts.js')
    : (root && root.DataChartsModel);
  var X = (typeof module !== 'undefined' && module.exports)
    ? require('./xlsx.js')
    : (root && root.DataChartsXlsx);

  var ALLOWED_CHART_TYPES = ['bar', 'line', 'pie'];
  var MAX_PREVIEW_ROWS = 5000;

  function bridge() {
    return root && root.codync ? root.codync : null;
  }

  function normalizeChartType(rawType) {
    var val = typeof rawType === 'string' ? rawType.trim().toLowerCase() : '';
    return ALLOWED_CHART_TYPES.indexOf(val) >= 0 ? val : 'bar';
  }

  function formatClickPoint(params) {
    if (!params || typeof params !== 'object') return null;
    var label = params.name !== undefined && params.name !== null ? String(params.name) : '';
    var series = params.seriesName !== undefined && params.seriesName !== null ? String(params.seriesName) : '';
    var rawVal = params.value;
    if (Array.isArray(rawVal)) {
      rawVal = rawVal[rawVal.length - 1];
    } else if (rawVal && typeof rawVal === 'object' && 'value' in rawVal) {
      rawVal = rawVal.value;
    }
    var valueText = rawVal !== undefined && rawVal !== null ? String(rawVal) : '';
    if (!label && !series && !valueText) return null;
    return {
      seriesName: series,
      name: label,
      value: valueText,
      dataIndex: typeof params.dataIndex === 'number' ? params.dataIndex : null,
    };
  }

  function buildAnnotationDraftText(spec, point, note) {
    var title = (spec && spec.title) ? String(spec.title).trim() : '图表预览';
    var cleanNote = typeof note === 'string' ? note.trim() : '';
    var parts = [];
    if (point && point.seriesName) parts.push(point.seriesName);
    if (point && point.name) parts.push(point.name);
    var subject = parts.join(' · ');
    var targetLabel = subject && point && point.value
      ? (subject + ' = ' + point.value)
      : (subject || (point && point.value ? point.value : '选中数据点'));

    if (cleanNote) {
      return '> 图表批注「' + title + '」(' + targetLabel + ')：' + cleanNote;
    }
    return '> 图表批注「' + title + '」(' + targetLabel + ')';
  }

  async function loadAttachmentViaHandleWithApi(api, fetchFn, ctx, settings, sheetName) {
    var maxRows = settings && typeof settings.maxRows === 'number'
      ? Math.max(10, Math.min(50000, Math.floor(settings.maxRows)))
      : MAX_PREVIEW_ROWS;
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
      maxRows: maxRows,
      sheetName: sheetName,
    });
    return {
      fileName: effectiveName,
      handleUrl: streamUrl,
      buffer: buffer,
      dataset: parsed,
    };
  }

  async function writeAnnotationDraftWithApi(api, botId, spec, point, note) {
    if (!api) throw new Error('Bridge 不可用');
    var text = buildAnnotationDraftText(spec, point, note);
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
    if (structured && typeof structured === 'object' && structured.chart && typeof structured.chart === 'object') {
      return M.sanitizeChartSpec(structured.chart, structured.chart.groupId);
    }
    return null;
  }

  function buildPreviewSpecFromDataset(label, dataset, chartType) {
    var columns = Array.isArray(dataset && dataset.columns) ? dataset.columns : [];
    var rows = Array.isArray(dataset && dataset.rows) ? dataset.rows : [];
    var numCols = M.detectNumericColumns(columns, rows);
    var xField = columns[0] || '';
    var yCols = numCols.filter(function (c) { return c !== xField; });
    var ySelected = yCols.length > 0 ? yCols.slice(0, 2) : (columns[1] ? [columns[1]] : []);
    var aggregated = M.aggregateDataset({
      columns: columns,
      rows: rows,
      xField: xField,
      yFields: ySelected,
      agg: 'sum',
      sort: 'desc',
      topN: 30,
    });
    return M.sanitizeChartSpec({
      id: M.sanitizeChartId(label || 'preview-chart'),
      title: label || '表格预览',
      chartType: normalizeChartType(chartType),
      columns: aggregated.columns,
      xField: xField,
      yFields: aggregated.yFields,
      agg: aggregated.agg || 'sum',
      dataRows: aggregated.rows,
      kpiCards: aggregated.kpiCards,
      sourceFile: label || null,
    });
  }

  var bridgeLayer = {
    ALLOWED_CHART_TYPES: ALLOWED_CHART_TYPES,
    normalizeChartType: normalizeChartType,
    formatClickPoint: formatClickPoint,
    buildAnnotationDraftText: buildAnnotationDraftText,
    loadAttachmentViaHandleWithApi: loadAttachmentViaHandleWithApi,
    writeAnnotationDraftWithApi: writeAnnotationDraftWithApi,
    extractChartFromToolResult: extractChartFromToolResult,
    buildPreviewSpecFromDataset: buildPreviewSpecFromDataset,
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

  var slotMode = (document.body && document.body.dataset && document.body.dataset.slot) || 'attachment-viewer';

  var state = {
    slot: slotMode,
    botId: null,
    activeAttachmentCtx: null,
    activeAttachmentBuffer: null,
    activeFileName: null,
    activeSheets: [],
    activeSheet: null,
    rawDataset: null,
    currentSpec: null,
    selectedPoint: null,
    isDark: false,
    chartInstance: null,
    resizeObserver: null,
    toastTimer: null,
    mcpSeq: 0,
  };

  var els = {
    chartHeading: document.getElementById('chart-heading'),
    chartSubheading: document.getElementById('chart-subheading'),
    sheetWrap: document.getElementById('sheet-wrap'),
    sheetSelect: document.getElementById('sheet-select'),
    cfgType: document.getElementById('cfg-type'),
    chartCanvas: document.getElementById('chart-canvas'),
    emptyState: document.getElementById('empty-state'),
    annotationPopover: document.getElementById('annotation-popover'),
    annotationTarget: document.getElementById('annotation-target'),
    annotationInput: document.getElementById('annotation-input'),
    btnAnnotationDraft: document.getElementById('btn-annotation-draft'),
    btnAnnotationCancel: document.getElementById('btn-annotation-cancel'),
    toast: document.getElementById('toast'),
  };

  function showToast(msg) {
    if (!els.toast) return;
    els.toast.textContent = String(msg || '');
    els.toast.classList.remove('hidden');
    if (state.toastTimer) clearTimeout(state.toastTimer);
    state.toastTimer = setTimeout(function () {
      els.toast.classList.add('hidden');
    }, 2400);
  }

  function applyTheme(resolved) {
    state.isDark = resolved === 'dark';
    if (document.documentElement) {
      document.documentElement.dataset.theme = state.isDark ? 'dark' : 'light';
    }
    renderChartVisual();
  }

  function postMcpRpc(method, params, withId) {
    if (typeof window === 'undefined' || !window.parent || window.parent === window) return;
    var msg = { jsonrpc: '2.0', method: method, params: params || {} };
    if (withId) {
      state.mcpSeq += 1;
      msg.id = state.mcpSeq;
    }
    try {
      window.parent.postMessage(msg, '*');
    } catch (_err) {}
  }

  function notifyCardSize() {
    if (state.slot !== 'message-card') return;
    var h = document.documentElement ? document.documentElement.scrollHeight : 300;
    postMcpRpc('ui/notifications/size-changed', { height: Math.max(180, Math.min(520, h)) }, false);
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
      opt.selected = name === activeSheet;
      els.sheetSelect.appendChild(opt);
    });
  }

  function hideAnnotationPopover() {
    state.selectedPoint = null;
    if (els.annotationPopover) els.annotationPopover.classList.add('hidden');
    if (els.annotationInput) els.annotationInput.value = '';
    notifyCardSize();
  }

  function openAnnotationPopover(point) {
    if (!point || !els.annotationPopover || !els.annotationTarget) return;
    state.selectedPoint = point;
    var parts = [];
    if (point.seriesName) parts.push(point.seriesName);
    if (point.name) parts.push(point.name);
    var label = parts.join(' · ') || '数据点';
    els.annotationTarget.textContent = point.value ? (label + ' = ' + point.value) : label;
    els.annotationPopover.classList.remove('hidden');
    if (els.annotationInput) {
      els.annotationInput.value = '';
      els.annotationInput.focus();
    }
    notifyCardSize();
  }

  function ensureChartInstance() {
    if (state.chartInstance || !els.chartCanvas || typeof window.echarts === 'undefined') return;
    state.chartInstance = window.echarts.init(els.chartCanvas, null, { renderer: 'canvas' });
    state.chartInstance.on('click', function (params) {
      var pt = formatClickPoint(params);
      if (pt) openAnnotationPopover(pt);
    });
  }

  function renderChartVisual() {
    var spec = state.currentSpec;
    if (!spec) {
      if (els.chartCanvas) els.chartCanvas.classList.add('hidden');
      if (els.emptyState) els.emptyState.classList.remove('hidden');
      return;
    }

    if (els.chartHeading) els.chartHeading.textContent = spec.title || state.activeFileName || '图表预览';
    if (els.chartSubheading) {
      var rowsCount = Array.isArray(spec.dataRows) ? spec.dataRows.length : 0;
      els.chartSubheading.textContent = (state.activeSheet ? ('工作表 ' + state.activeSheet + ' · ') : '') + rowsCount + ' 条记录 · 点击图表元素可批注';
    }
    if (els.cfgType) {
      els.cfgType.value = normalizeChartType(spec.chartType);
    }
    if (els.emptyState) els.emptyState.classList.add('hidden');
    if (els.chartCanvas) els.chartCanvas.classList.remove('hidden');

    if (typeof window.echarts === 'undefined') {
      showToast('ECharts 离线包未加载');
      return;
    }
    ensureChartInstance();
    var displaySpec = Object.assign({}, spec, { chartType: normalizeChartType(spec.chartType) });
    var option = M.buildEChartsOption(displaySpec, state.isDark, {
      showLegend: true,
      compact: state.slot === 'message-card',
    });
    state.chartInstance.setOption(option, true);
    state.chartInstance.resize();
    notifyCardSize();
  }

  function applyDataset(fileName, dataset) {
    state.activeFileName = fileName;
    state.rawDataset = dataset;
    state.activeSheets = Array.isArray(dataset.sheets) ? dataset.sheets : [];
    state.activeSheet = dataset.activeSheet || null;
    renderSheetSelector(state.activeSheets, state.activeSheet);

    var desiredType = els.cfgType ? normalizeChartType(els.cfgType.value) : 'bar';
    state.currentSpec = buildPreviewSpecFromDataset(fileName, dataset, desiredType);
    hideAnnotationPopover();
    renderChartVisual();
  }

  async function loadAttachmentContext(ctx, sheetName) {
    var api = bridge();
    if (!ctx) return;
    state.activeAttachmentCtx = ctx;
    var att = ctx.attachment || ctx;
    if (att.botId) state.botId = att.botId;
    try {
      var loaded = await loadAttachmentViaHandleWithApi(
        api,
        typeof fetch === 'function' ? fetch.bind(window) : null,
        ctx,
        { maxRows: MAX_PREVIEW_ROWS },
        sheetName,
      );
      state.activeAttachmentBuffer = loaded.buffer;
      applyDataset(loaded.fileName, loaded.dataset);
    } catch (err) {
      showToast('读取附件失败: ' + (err && err.message ? err.message : '未知错误'));
    }
  }

  async function handleSubmitAnnotation() {
    if (!state.selectedPoint) return;
    var note = els.annotationInput ? els.annotationInput.value : '';
    try {
      await writeAnnotationDraftWithApi(bridge(), state.botId, state.currentSpec, state.selectedPoint, note);
      hideAnnotationPopover();
      showToast('批注已写入主聊草稿');
    } catch (err) {
      showToast('写入草稿失败: ' + (err && err.message ? err.message : '未知错误'));
    }
  }

  function wireDomEvents() {
    if (els.cfgType) {
      els.cfgType.addEventListener('change', function () {
        var nextType = normalizeChartType(els.cfgType.value);
        if (state.rawDataset) {
          state.currentSpec = buildPreviewSpecFromDataset(state.activeFileName, state.rawDataset, nextType);
          renderChartVisual();
        } else if (state.currentSpec) {
          state.currentSpec = Object.assign({}, state.currentSpec, { chartType: nextType });
          renderChartVisual();
        }
      });
    }

    if (els.sheetSelect) {
      els.sheetSelect.addEventListener('change', function () {
        var chosen = els.sheetSelect.value;
        if (state.activeAttachmentBuffer && X) {
          void X.parseSpreadsheetBuffer(state.activeAttachmentBuffer, state.activeFileName, {
            maxRows: MAX_PREVIEW_ROWS,
            sheetName: chosen,
          }).then(function (ds) {
            applyDataset(state.activeFileName, ds);
          }).catch(function (err) {
            showToast('切换工作表失败: ' + (err && err.message ? err.message : '未知错误'));
          });
        } else if (state.activeAttachmentCtx) {
          void loadAttachmentContext(state.activeAttachmentCtx, chosen);
        }
      });
    }

    if (els.btnAnnotationDraft) {
      els.btnAnnotationDraft.addEventListener('click', function () {
        void handleSubmitAnnotation();
      });
    }
    if (els.btnAnnotationCancel) {
      els.btnAnnotationCancel.addEventListener('click', hideAnnotationPopover);
    }
    if (els.annotationInput) {
      els.annotationInput.addEventListener('keydown', function (ev) {
        if (ev.key === 'Enter') {
          ev.preventDefault();
          void handleSubmitAnnotation();
        } else if (ev.key === 'Escape') {
          ev.preventDefault();
          hideAnnotationPopover();
        }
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
    if (ctx.botId) state.botId = ctx.botId;
    if (ctx.attachment && ctx.attachment.botId) state.botId = ctx.attachment.botId;
    if (ctx.attachment || ctx.handleUrl) {
      void loadAttachmentContext(ctx);
      return;
    }
    var cardChart = extractChartFromToolResult(ctx);
    if (cardChart) {
      state.currentSpec = cardChart;
      renderChartVisual();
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
        if (extracted) {
          state.currentSpec = extracted;
          renderChartVisual();
        }
      }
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

      if (!state.botId && api.host && typeof api.host.getActiveContext === 'function') {
        try {
          var active = await api.host.getActiveContext();
          if (active && active.activeBotId) state.botId = active.activeBotId;
        } catch (_err) {}
      }

      var onEvt = (api.events && typeof api.events.on === 'function')
        ? api.events.on
        : (api.host && api.host.watch);
      if (typeof onEvt === 'function') {
        onEvt('theme', function (payload) {
          applyTheme(payload && payload.resolved);
        });
        onEvt('attachment:selected', function (payload) {
          handleToolContext(payload);
        });
      }
    }
    renderChartVisual();
  }

  void boot();
})(typeof window !== 'undefined' ? window : globalThis);
