(function (root) {
  'use strict';

  var CHART_TYPES = ['bar', 'line', 'area', 'pie', 'scatter', 'kpi'];
  var CHART_TYPE_LABELS = {
    bar: '柱状图',
    line: '折线图',
    area: '面积图',
    pie: '饼图',
    scatter: '散点图',
    kpi: 'KPI 指标卡',
  };
  var AGG_MODES = ['sum', 'avg', 'count', 'min', 'max'];
  var AGG_LABELS = {
    sum: '求和',
    avg: '均值',
    count: '计数',
    min: '最小',
    max: '最大',
  };
  var SORT_MODES = ['desc', 'asc', 'none'];
  var MAX_DATA_ROWS = 5000;
  var MAX_COLUMNS = 64;

  var PALETTE_LIGHT = ['#2563eb', '#0891b2', '#7c3aed', '#059669', '#d97706', '#dc2626', '#db2777'];
  var PALETTE_DARK = ['#60a5fa', '#22d3ee', '#a78bfa', '#34d399', '#fbbf24', '#f87171', '#f472b6'];

  var SAMPLE_CSV = [
    '区域,品类,销售额,订单数,利润',
    '华东,插件订阅,128400,412,51360',
    '华南,插件订阅,96200,325,36556',
    '华北,企业版,142000,180,68160',
    '西南,企业版,68500,98,28770',
    '海外,插件订阅,115800,390,48636',
    '华东,定制服务,89000,42,40050',
    '华南,定制服务,54000,29,21600',
    '华北,插件订阅,84300,275,32034'
  ].join('\n');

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

  function unwrapWorkspaceFiles(res) {
    if (Array.isArray(res)) return res;
    if (res && Array.isArray(res.files)) return res.files;
    return [];
  }

  function unwrapStorageGet(res) {
    if (res === null || res === undefined) return null;
    if (
      typeof res === 'object' &&
      typeof res.found === 'boolean' &&
      !('schemaVersion' in res) &&
      !Array.isArray(res.charts) &&
      !('dataRows' in res)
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
      !('ok' in res) &&
      typeof res.html !== 'string'
    ) {
      return res.result;
    }
    return res;
  }

  function isForbiddenString(text) {
    if (typeof text !== 'string') return false;
    if (text.indexOf('\0') >= 0) return true;
    var patterns = [
      /<\s*\/?\s*script\b/i,
      /javascript\s*:/i,
      /vbscript\s*:/i,
      /data\s*:\s*text\/html/i,
      /\bnew\s+Function\b/,
      /\beval\s*\(/,
      /\bfunction\s*\([^)]*\)\s*\{/,
      /=>\s*\{/,
    ];
    for (var i = 0; i < patterns.length; i++) {
      if (patterns[i].test(text)) return true;
    }
    return false;
  }

  function assertSafeValue(val, field, depth) {
    var d = depth || 0;
    if (d > 12) throw new Error(field + ' exceeds max nesting depth');
    if (typeof val === 'string') {
      if (isForbiddenString(val)) {
        throw new Error(field + ' contains forbidden script/function payload');
      }
      return;
    }
    if (Array.isArray(val)) {
      if (val.length > MAX_DATA_ROWS) {
        throw new Error(field + ' exceeds max row limit');
      }
      for (var i = 0; i < val.length; i++) {
        assertSafeValue(val[i], field + '[' + i + ']', d + 1);
      }
      return;
    }
    if (val && typeof val === 'object') {
      var keys = Object.keys(val);
      for (var j = 0; j < keys.length; j++) {
        var k = keys[j];
        if (k.trim().toLowerCase() === 'formatter') {
          throw new Error('formatter key is forbidden in declarative chart spec');
        }
        if (isForbiddenString(k)) {
          throw new Error(field + ' key contains forbidden script/function payload');
        }
        assertSafeValue(val[k], field + '.' + k, d + 1);
      }
    }
  }

  function toNumber(raw) {
    if (typeof raw === 'number') return isFinite(raw) ? raw : null;
    if (typeof raw === 'boolean' || raw === null || raw === undefined) return null;
    var s = String(raw).trim();
    if (!s) return null;
    var cleaned = s.replace(/,/g, '').replace(/%$/, '');
    if (!cleaned) return null;
    var num = Number(cleaned);
    return isFinite(num) ? num : null;
  }

  function formatNumber(val) {
    if (typeof val !== 'number' || !isFinite(val)) return String(val == null ? '' : val);
    if (Math.abs(val) >= 1000 && Math.abs(val % 1) < 1e-6) {
      return Math.round(val).toLocaleString('en-US');
    }
    if (Math.abs(val % 1) < 1e-6) return String(Math.round(val));
    return Number(val.toFixed(2)).toLocaleString('en-US');
  }

  function parseDelimited(text, delimiter) {
    var src = String(text || '').replace(/^\uFEFF/, '');
    var delim = delimiter || ',';
    var matrix = [];
    var row = [];
    var cell = '';
    var inQuotes = false;

    for (var i = 0; i < src.length; i++) {
      var ch = src[i];
      if (inQuotes) {
        if (ch === '"') {
          if (src[i + 1] === '"') {
            cell += '"';
            i++;
          } else {
            inQuotes = false;
          }
        } else {
          cell += ch;
        }
      } else if (ch === '"') {
        inQuotes = true;
      } else if (ch === delim) {
        row.push(cell);
        cell = '';
      } else if (ch === '\r') {
        if (src[i + 1] === '\n') i++;
        row.push(cell);
        matrix.push(row);
        row = [];
        cell = '';
      } else if (ch === '\n') {
        row.push(cell);
        matrix.push(row);
        row = [];
        cell = '';
      } else {
        cell += ch;
      }
    }
    if (cell.length > 0 || row.length > 0) {
      row.push(cell);
      matrix.push(row);
    }

    var nonEmpty = matrix.filter(function (r) {
      return r.some(function (c) { return String(c).trim().length > 0; });
    });
    if (nonEmpty.length === 0) return { columns: [], rows: [] };

    var headers = nonEmpty[0].map(function (h, idx) {
      var name = String(h || '').trim();
      return name || ('col_' + (idx + 1));
    }).slice(0, MAX_COLUMNS);

    var rows = [];
    var limit = Math.min(nonEmpty.length, MAX_DATA_ROWS + 1);
    for (var rIdx = 1; rIdx < limit; rIdx++) {
      var rawRow = nonEmpty[rIdx];
      var obj = {};
      for (var cIdx = 0; cIdx < headers.length; cIdx++) {
        var valStr = rawRow[cIdx] !== undefined ? String(rawRow[cIdx]).trim() : '';
        var num = toNumber(valStr);
        obj[headers[cIdx]] = num !== null ? num : valStr;
      }
      rows.push(obj);
    }
    return { columns: headers, rows: rows };
  }

  function parseJsonDataset(text) {
    var parsed = JSON.parse(String(text || '').replace(/^\uFEFF/, ''));
    var list = parsed;
    if (parsed && !Array.isArray(parsed) && typeof parsed === 'object') {
      if (Array.isArray(parsed.rows)) list = parsed.rows;
      else if (Array.isArray(parsed.data)) list = parsed.data;
      else if (Array.isArray(parsed.dataRows)) list = parsed.dataRows;
    }
    if (!Array.isArray(list)) {
      throw new Error('JSON 数据集必须是对象数组或包含 rows/data 字段');
    }
    var cols = [];
    var seen = Object.create(null);
    var out = [];
    var limit = Math.min(list.length, MAX_DATA_ROWS);
    for (var i = 0; i < limit; i++) {
      var item = list[i];
      if (!item || typeof item !== 'object' || Array.isArray(item)) continue;
      var keys = Object.keys(item);
      var row = {};
      for (var j = 0; j < keys.length; j++) {
        var k = String(keys[j]).trim();
        if (!k) continue;
        if (!seen[k]) {
          if (cols.length >= MAX_COLUMNS) continue;
          seen[k] = true;
          cols.push(k);
        }
        var num = toNumber(item[keys[j]]);
        row[k] = num !== null ? num : (item[keys[j]] == null ? '' : item[keys[j]]);
      }
      out.push(row);
    }
    return { columns: cols, rows: out };
  }

  function parseDatasetText(nameOrExt, text) {
    var lower = String(nameOrExt || '').toLowerCase();
    if (lower.endsWith('.tsv')) return parseDelimited(text, '\t');
    if (lower.endsWith('.json')) return parseJsonDataset(text);
    return parseDelimited(text, ',');
  }

  function detectNumericColumns(columns, rows) {
    var numeric = [];
    var sample = (rows || []).slice(0, 30);
    for (var i = 0; i < (columns || []).length; i++) {
      var col = columns[i];
      var numCount = 0;
      var nonEmpty = 0;
      for (var j = 0; j < sample.length; j++) {
        var v = sample[j] ? sample[j][col] : null;
        if (v !== null && v !== undefined && String(v).trim() !== '') {
          nonEmpty++;
          if (toNumber(v) !== null) numCount++;
        }
      }
      if (nonEmpty > 0 && numCount >= Math.ceil(nonEmpty * 0.6)) {
        numeric.push(col);
      }
    }
    return numeric;
  }

  function computeAggregate(vals, agg, count) {
    if (agg === 'count') return count;
    if (!vals || vals.length === 0) return 0;
    var sum = 0;
    var minV = vals[0];
    var maxV = vals[0];
    for (var i = 0; i < vals.length; i++) {
      sum += vals[i];
      if (vals[i] < minV) minV = vals[i];
      if (vals[i] > maxV) maxV = vals[i];
    }
    if (agg === 'avg') return Number((sum / vals.length).toFixed(4));
    if (agg === 'min') return Number(minV.toFixed(4));
    if (agg === 'max') return Number(maxV.toFixed(4));
    return Number(sum.toFixed(4));
  }

  function aggregateDataset(opts) {
    var columns = Array.isArray(opts.columns) ? opts.columns : [];
    var rows = Array.isArray(opts.rows) ? opts.rows : [];
    var xField = opts.xField || columns[0] || '';
    var seriesField = opts.seriesField || null;
    var agg = AGG_MODES.indexOf(opts.agg) >= 0 ? opts.agg : 'sum';
    var sort = SORT_MODES.indexOf(opts.sort) >= 0 ? opts.sort : 'desc';
    var topN = typeof opts.topN === 'number' && opts.topN >= 1 ? Math.min(200, Math.floor(opts.topN)) : 50;
    var yFields = Array.isArray(opts.yFields) ? opts.yFields.filter(Boolean) : [];
    if (yFields.length === 0) {
      var nums = detectNumericColumns(columns, rows).filter(function (c) {
        return c !== xField && c !== seriesField;
      });
      yFields = nums.length > 0 ? [nums[0]] : ['count'];
      if (nums.length === 0) agg = 'count';
    }

    if (!xField || rows.length === 0) {
      return { columns: columns, rows: [], yFields: yFields, kpiCards: [] };
    }

    var buckets = new Map();
    for (var i = 0; i < rows.length; i++) {
      var r = rows[i] || {};
      var xv = r[xField] !== undefined && r[xField] !== null && String(r[xField]).trim() !== ''
        ? String(r[xField])
        : '(空)';
      var sv = seriesField
        ? (r[seriesField] !== undefined && r[seriesField] !== null && String(r[seriesField]).trim() !== ''
            ? String(r[seriesField])
            : '(空)')
        : '';
      var key = xv + '\u0000' + sv;
      if (!buckets.has(key)) buckets.set(key, { x: xv, s: sv, items: [] });
      buckets.get(key).items.push(r);
    }

    var aggregated = [];
    buckets.forEach(function (bucket) {
      var entry = {};
      entry[xField] = bucket.x;
      if (seriesField) entry[seriesField] = bucket.s;
      for (var k = 0; k < yFields.length; k++) {
        var yf = yFields[k];
        if (yf === 'count' && agg === 'count') {
          entry[yf] = bucket.items.length;
        } else {
          var vals = [];
          for (var j = 0; j < bucket.items.length; j++) {
            var n = toNumber(bucket.items[j][yf]);
            if (n !== null) vals.push(n);
          }
          entry[yf] = computeAggregate(vals, agg, bucket.items.length);
        }
      }
      aggregated.push(entry);
    });

    var primaryY = yFields[0];
    if (sort === 'desc' || sort === 'asc') {
      aggregated.sort(function (a, b) {
        var va = Number(a[primaryY] || 0);
        var vb = Number(b[primaryY] || 0);
        return sort === 'desc' ? vb - va : va - vb;
      });
    }
    var sliced = aggregated.slice(0, topN);
    var outCols = [xField].concat(seriesField ? [seriesField] : []).concat(yFields);

    var totalPrimary = 0;
    var topItem = sliced[0] || null;
    for (var m = 0; m < sliced.length; m++) {
      var val = Number(sliced[m][primaryY] || 0);
      totalPrimary += val;
      if (!topItem || val > Number(topItem[primaryY] || 0)) topItem = sliced[m];
    }
    var avgPrimary = sliced.length > 0 ? totalPrimary / sliced.length : 0;

    var kpiCards = [
      { label: '原始记录', value: rows.length, unit: '行' },
      { label: '聚合分组', value: sliced.length, unit: '组' },
      { label: primaryY + ' (' + (AGG_LABELS[agg] || agg) + ')', value: Number(totalPrimary.toFixed(2)) },
      { label: primaryY + ' 均值', value: Number(avgPrimary.toFixed(2)) },
    ];
    if (topItem) {
      kpiCards.push({
        label: 'Top 1',
        value: String(topItem[xField]),
        delta: formatNumber(topItem[primaryY]),
      });
    }

    return {
      columns: outCols,
      rows: sliced,
      yFields: yFields,
      agg: agg,
      kpiCards: kpiCards,
    };
  }

  function sanitizeChartId(raw) {
    var text = typeof raw === 'string' ? raw.trim() : '';
    var cleaned = text.replace(/[^a-zA-Z0-9._-]+/g, '-').replace(/^[._-]+|[._-]+$/g, '').slice(0, 64).toLowerCase();
    if (cleaned && /^[a-zA-Z0-9][a-zA-Z0-9._-]{0,127}$/.test(cleaned)) return cleaned;
    return 'chart-' + Date.now().toString(36);
  }

  function sanitizeChartSpec(raw, groupId) {
    if (!raw || typeof raw !== 'object' || Array.isArray(raw)) {
      throw new Error('chart spec must be an object');
    }
    assertSafeValue(raw, 'spec', 0);

    var title = typeof raw.title === 'string' && raw.title.trim() ? raw.title.trim().slice(0, 160) : '未命名图表';
    var chartType = CHART_TYPES.indexOf(raw.chartType || raw.chart_type) >= 0
      ? (raw.chartType || raw.chart_type)
      : 'bar';
    var rows = Array.isArray(raw.dataRows) ? raw.dataRows : (Array.isArray(raw.data_rows) ? raw.data_rows : []);
    if (rows.length > MAX_DATA_ROWS) throw new Error('dataRows exceeds 5000 limit');

    var cols = Array.isArray(raw.columns) ? raw.columns.slice(0, MAX_COLUMNS) : [];
    if (cols.length === 0 && rows.length > 0 && rows[0] && typeof rows[0] === 'object') {
      cols = Object.keys(rows[0]).slice(0, MAX_COLUMNS);
    }

    var xField = raw.xField || raw.x_field || cols[0] || null;
    var yFields = Array.isArray(raw.yFields)
      ? raw.yFields.slice()
      : (Array.isArray(raw.y_fields) ? raw.y_fields.slice() : []);
    var seriesField = raw.seriesField || raw.series_field || null;
    var agg = AGG_MODES.indexOf(raw.agg) >= 0 ? raw.agg : 'sum';

    return {
      schemaVersion: 1,
      id: sanitizeChartId(raw.id || title),
      groupId: raw.groupId || groupId || 'default',
      title: title,
      subtitle: typeof raw.subtitle === 'string' && raw.subtitle.trim() ? raw.subtitle.trim().slice(0, 240) : null,
      chartType: chartType,
      sourceFile: raw.sourceFile || raw.source_file || null,
      columns: cols,
      xField: xField,
      yFields: yFields,
      seriesField: seriesField,
      agg: agg,
      dataRows: rows,
      kpiCards: Array.isArray(raw.kpiCards) ? raw.kpiCards : (Array.isArray(raw.kpi_cards) ? raw.kpi_cards : []),
      echartsThemeHints: raw.echartsThemeHints && typeof raw.echartsThemeHints === 'object' ? raw.echartsThemeHints : {},
      updatedAt: typeof raw.updatedAt === 'number' && isFinite(raw.updatedAt) ? raw.updatedAt : Date.now(),
      updatedBy: typeof raw.updatedBy === 'string' && raw.updatedBy.trim() ? raw.updatedBy.trim() : 'user',
    };
  }

  function readCssToken(name, fallback) {
    try {
      if (typeof document !== 'undefined' && typeof getComputedStyle === 'function' && document.documentElement) {
        var val = getComputedStyle(document.documentElement).getPropertyValue(name);
        if (val && val.trim()) return val.trim();
      }
    } catch (_e) {}
    return fallback;
  }

  function buildEChartsOption(spec, isDark, options) {
    var safeSpec = sanitizeChartSpec(spec, spec && spec.groupId);
    var opts = options && typeof options === 'object' ? options : {};
    var showLegend = opts.showLegend !== false;
    var compact = Boolean(opts.compact);
    var palette = isDark ? PALETTE_DARK : PALETTE_LIGHT;
    var textPrimary = readCssToken('--codync-color-text', isDark ? '#e2e8f0' : '#0f172a');
    var textMuted = readCssToken('--codync-color-text-secondary', isDark ? '#94a3b8' : '#64748b');
    var borderCol = readCssToken('--codync-color-border', isDark ? '#334155' : '#e2e8f0');
    var surfaceCol = readCssToken('--codync-color-surface', isDark ? '#0f172a' : '#ffffff');
    var rows = safeSpec.dataRows || [];
    var xField = safeSpec.xField || (safeSpec.columns[0] || 'label');
    var yFields = safeSpec.yFields && safeSpec.yFields.length > 0 ? safeSpec.yFields : ['count'];
    var seriesField = safeSpec.seriesField;
    var hints = safeSpec.echartsThemeHints || {};
    var showLabel = Boolean(hints.showLabel);
    var smooth = hints.smooth !== undefined ? Boolean(hints.smooth) : true;

    if (safeSpec.chartType === 'pie') {
      var yCol = yFields[0];
      var pieData = rows.map(function (r) {
        return {
          name: String(r[xField] == null ? '(空)' : r[xField]),
          value: Number(toNumber(r[yCol]) || 0),
        };
      });
      return {
        color: palette,
        backgroundColor: 'transparent',
        tooltip: { trigger: 'item' },
        legend: {
          show: showLegend,
          bottom: 4,
          type: 'scroll',
          textStyle: { color: textMuted },
        },
        series: [
          {
            name: yCol,
            type: 'pie',
            radius: compact ? ['34%', '66%'] : ['38%', '68%'],
            center: showLegend ? ['50%', '44%'] : ['50%', '50%'],
            itemStyle: { borderRadius: 6, borderColor: surfaceCol, borderWidth: 2 },
            label: { show: showLabel || (!compact && pieData.length <= 10), color: textPrimary },
            data: pieData,
          },
        ],
      };
    }

    if (safeSpec.chartType === 'scatter') {
      var xNumCol = xField;
      var yNumCol = yFields[0];
      var pts = rows.map(function (r, idx) {
        var xv = toNumber(r[xNumCol]);
        var yv = toNumber(r[yNumCol]);
        return [xv !== null ? xv : idx, yv !== null ? yv : 0, String(r[xField] || idx)];
      });
      return {
        color: palette,
        backgroundColor: 'transparent',
        tooltip: { trigger: 'item' },
        legend: { show: showLegend, top: 4, textStyle: { color: textMuted } },
        grid: {
          left: compact ? 36 : 56,
          right: compact ? 14 : 24,
          top: showLegend ? 36 : 20,
          bottom: compact ? 30 : 48,
          containLabel: true,
        },
        xAxis: {
          type: 'value',
          name: xNumCol,
          nameTextStyle: { color: textMuted },
          axisLabel: { color: textMuted },
          splitLine: { lineStyle: { color: borderCol, type: 'dashed' } },
        },
        yAxis: {
          type: 'value',
          name: yNumCol,
          nameTextStyle: { color: textMuted },
          axisLabel: { color: textMuted },
          splitLine: { lineStyle: { color: borderCol, type: 'dashed' } },
        },
        series: [
          {
            name: yNumCol,
            type: 'scatter',
            symbolSize: 12,
            data: pts,
          },
        ],
      };
    }

    var categories = [];
    var catSeen = Object.create(null);
    for (var i = 0; i < rows.length; i++) {
      var cat = String(rows[i][xField] == null ? '(空)' : rows[i][xField]);
      if (!catSeen[cat]) {
        catSeen[cat] = true;
        categories.push(cat);
      }
    }

    var seriesList = [];
    if (seriesField && yFields.length === 1) {
      var yTarget = yFields[0];
      var groups = [];
      var groupSet = Object.create(null);
      var matrix = Object.create(null);
      for (var j = 0; j < rows.length; j++) {
        var r = rows[j];
        var cName = String(r[xField] == null ? '(空)' : r[xField]);
        var sName = String(r[seriesField] == null ? '(空)' : r[seriesField]);
        if (!groupSet[sName]) {
          groupSet[sName] = true;
          groups.push(sName);
          matrix[sName] = Object.create(null);
        }
        matrix[sName][cName] = Number(toNumber(r[yTarget]) || 0);
      }
      for (var gIdx = 0; gIdx < groups.length; gIdx++) {
        var gName = groups[gIdx];
        var sObj = {
          name: gName,
          type: safeSpec.chartType === 'area' ? 'line' : (safeSpec.chartType === 'line' ? 'line' : 'bar'),
          smooth: smooth,
          data: categories.map(function (c) { return matrix[gName][c] !== undefined ? matrix[gName][c] : 0; }),
          label: { show: showLabel, position: 'top', color: textPrimary },
        };
        if (safeSpec.chartType === 'area') sObj.areaStyle = { opacity: 0.22 };
        if (hints.stack) sObj.stack = 'total';
        seriesList.push(sObj);
      }
    } else {
      for (var yIdx = 0; yIdx < yFields.length; yIdx++) {
        var yf = yFields[yIdx];
        var lookup = Object.create(null);
        for (var rIdx = 0; rIdx < rows.length; rIdx++) {
          var rowCat = String(rows[rIdx][xField] == null ? '(空)' : rows[rIdx][xField]);
          lookup[rowCat] = Number(toNumber(rows[rIdx][yf]) || 0);
        }
        var seriesItem = {
          name: yf,
          type: safeSpec.chartType === 'area' ? 'line' : (safeSpec.chartType === 'line' ? 'line' : 'bar'),
          smooth: smooth,
          barMaxWidth: 44,
          data: categories.map(function (c) { return lookup[c] !== undefined ? lookup[c] : 0; }),
          label: { show: showLabel, position: 'top', color: textPrimary },
        };
        if (safeSpec.chartType === 'area') seriesItem.areaStyle = { opacity: 0.22 };
        if (hints.stack) seriesItem.stack = 'total';
        seriesList.push(seriesItem);
      }
    }

    var option = {
      color: palette,
      backgroundColor: 'transparent',
      tooltip: { trigger: 'axis' },
      legend: {
        show: showLegend,
        top: 4,
        type: 'scroll',
        textStyle: { color: textMuted },
      },
      grid: {
        left: compact ? 32 : 48,
        right: compact ? 12 : 24,
        top: showLegend ? (compact ? 32 : 44) : (compact ? 16 : 22),
        bottom: categories.length > 16 && !compact ? 72 : (compact ? 26 : 44),
        containLabel: true,
      },
      xAxis: {
        type: 'category',
        data: categories,
        axisLabel: { color: textMuted, rotate: categories.length > 8 ? 24 : 0 },
        axisLine: { lineStyle: { color: borderCol } },
      },
      yAxis: {
        type: 'value',
        axisLabel: { color: textMuted },
        splitLine: { lineStyle: { color: borderCol, type: 'dashed' } },
      },
      series: seriesList,
    };

    if (categories.length > 16) {
      option.dataZoom = [
        { type: 'inside', start: 0, end: 100 },
        { type: 'slider', height: 18, bottom: 8 },
      ];
    }
    return option;
  }

  function buildGroupInsightMessage(spec, relPath) {
    var lines = [];
    lines.push('📊 数据图表结论：' + (spec.title || spec.id));
    if (spec.subtitle) lines.push(spec.subtitle);

    var kpis = Array.isArray(spec.kpiCards) ? spec.kpiCards : [];
    if (kpis.length > 0) {
      var kpiParts = kpis.slice(0, 4).map(function (k) {
        return k.label + ': ' + k.value + (k.unit ? ' ' + k.unit : '') + (k.delta ? ' (' + k.delta + ')' : '');
      });
      lines.push('关键指标：' + kpiParts.join(' | '));
    }

    var rows = Array.isArray(spec.dataRows) ? spec.dataRows : [];
    var xField = spec.xField || (spec.columns && spec.columns[0]);
    var yField = spec.yFields && spec.yFields[0];
    if (rows.length > 0 && xField && yField) {
      var top3 = rows.slice(0, 3).map(function (r, idx) {
        return (idx + 1) + '. ' + r[xField] + ' = ' + formatNumber(toNumber(r[yField]) !== null ? toNumber(r[yField]) : r[yField]);
      });
      lines.push('Top 3：' + top3.join('；'));
    }

    if (relPath) lines.push('图表 Spec：' + relPath);
    return lines.join('\n');
  }

  function kvIndexKeyForGroup(groupId) {
    return 'chart_index.' + String(groupId || 'default').replace(/[^a-zA-Z0-9._-]/g, '_');
  }

  function kvChartKey(groupId, chartId) {
    return 'chart.' + String(groupId || 'default').replace(/[^a-zA-Z0-9._-]/g, '_') + '.' + sanitizeChartId(chartId);
  }

  var api = {
    CHART_TYPES: CHART_TYPES,
    CHART_TYPE_LABELS: CHART_TYPE_LABELS,
    AGG_MODES: AGG_MODES,
    AGG_LABELS: AGG_LABELS,
    SORT_MODES: SORT_MODES,
    SAMPLE_CSV: SAMPLE_CSV,
    unwrapBotsList: unwrapBotsList,
    unwrapWorkspacesList: unwrapWorkspacesList,
    unwrapWorkspaceFiles: unwrapWorkspaceFiles,
    unwrapStorageGet: unwrapStorageGet,
    unwrapPluginCall: unwrapPluginCall,
    isForbiddenString: isForbiddenString,
    assertSafeValue: assertSafeValue,
    toNumber: toNumber,
    formatNumber: formatNumber,
    parseDelimited: parseDelimited,
    parseJsonDataset: parseJsonDataset,
    parseDatasetText: parseDatasetText,
    detectNumericColumns: detectNumericColumns,
    aggregateDataset: aggregateDataset,
    sanitizeChartId: sanitizeChartId,
    sanitizeChartSpec: sanitizeChartSpec,
    buildEChartsOption: buildEChartsOption,
    buildGroupInsightMessage: buildGroupInsightMessage,
    kvIndexKeyForGroup: kvIndexKeyForGroup,
    kvChartKey: kvChartKey,
  };

  if (typeof module !== 'undefined' && module.exports) {
    module.exports = api;
  }
  if (root) {
    root.DataChartsModel = api;
  }
})(typeof window !== 'undefined' ? window : globalThis);
