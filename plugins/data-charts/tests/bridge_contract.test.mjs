import test from 'node:test';
import assert from 'node:assert/strict';
import { createRequire } from 'node:module';
import { execFileSync } from 'node:child_process';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const require = createRequire(import.meta.url);
const __dirname = path.dirname(fileURLToPath(import.meta.url));
const PLUGIN_ROOT = path.resolve(__dirname, '..');

const chartsModel = require('../ui/charts.js');
const bridgeApp = require('../ui/app.js');

function createDesktopBridgeHarness({
  bots = [],
  workspaces = [],
  activeBotId = null,
  kv = new Map(),
  workspaceFiles = new Map(),
  pluginHandler = null,
} = {}) {
  function rawHostCall(hostMethod, hostParams) {
    switch (hostMethod) {
      case 'bots.list':
        return { bots };
      case 'workspaces.list':
        return { workspaces };
      case 'storage.get': {
        const key = String(hostParams.key ?? '');
        if (kv.has(key)) return { found: true, value: structuredClone(kv.get(key)) };
        return { found: false, value: null };
      }
      case 'storage.set': {
        const key = String(hostParams.key ?? '');
        kv.set(key, structuredClone(hostParams.value));
        return { key, bytes: Buffer.byteLength(JSON.stringify(hostParams.value ?? null), 'utf8'), ok: true };
      }
      case 'workspace.listFiles': {
        const botId = String(hostParams.botId ?? '');
        const prefix = String(hostParams.prefix ?? '').replace(/^\/+|\/+$/g, '');
        const includeHidden = Boolean(hostParams.includeHidden);
        const exts = Array.isArray(hostParams.extensions)
          ? hostParams.extensions.map((e) => (e.startsWith('.') ? e.toLowerCase() : `.${e.toLowerCase()}`))
          : [];
        const matched = [];
        let prefixMatchedAny = prefix === '';
        for (const [k, content] of workspaceFiles.entries()) {
          if (!k.startsWith(`${botId}:`)) continue;
          const rel = k.slice(botId.length + 1);
          if (prefix) {
            if (!rel.startsWith(`${prefix}/`)) continue;
            prefixMatchedAny = true;
          } else if (!includeHidden && rel.startsWith('.')) {
            continue;
          }
          if (exts.length > 0 && !exts.some((ext) => rel.toLowerCase().endsWith(ext))) {
            continue;
          }
          matched.push({ relativePath: rel, kind: 'file', size: Buffer.byteLength(content, 'utf8') });
        }
        if (prefix && !prefixMatchedAny) {
          const err = new Error(`Workspace path not found: ${prefix}`);
          err.status = 404;
          throw err;
        }
        return { botId, prefix, files: matched, truncated: false };
      }
      case 'workspace.readText': {
        const botId = String(hostParams.botId ?? '');
        const rel = String(hostParams.relativePath ?? '');
        const composite = `${botId}:${rel}`;
        if (!workspaceFiles.has(composite)) {
          const err = new Error(`Workspace file not found: ${rel}`);
          err.status = 404;
          throw err;
        }
        const content = workspaceFiles.get(composite);
        return { botId, relativePath: rel, content, bytes: Buffer.byteLength(content, 'utf8') };
      }
      case 'workspace.writeText': {
        const botId = String(hostParams.botId ?? '');
        const rel = String(hostParams.relativePath ?? '');
        const content = String(hostParams.content ?? '');
        workspaceFiles.set(`${botId}:${rel}`, content);
        return { botId, relativePath: rel, bytes: Buffer.byteLength(content, 'utf8'), ok: true };
      }
      case 'plugin.call': {
        const res = pluginHandler ? pluginHandler(hostParams.method, hostParams.params) : null;
        return { result: res };
      }
      default:
        throw new Error(`Unsupported hostMethod: ${hostMethod}`);
    }
  }

  function desktopBridgeCall(method, params = {}) {
    switch (method) {
      case 'host.getBots':
        return rawHostCall('bots.list', {}).bots ?? [];
      case 'workspaces.list':
        return rawHostCall('workspaces.list', {}).workspaces ?? [];
      case 'storage.get': {
        const v = rawHostCall('storage.get', { key: params.key });
        return v.found ? v.value : null;
      }
      case 'storage.set':
        return rawHostCall('storage.set', { key: params.key, value: params.value });
      case 'workspace.listFiles':
        return rawHostCall('workspace.listFiles', params);
      case 'workspace.readText':
        return rawHostCall('workspace.readText', params);
      case 'workspace.writeText':
        return rawHostCall('workspace.writeText', params);
      case 'plugin.call': {
        const v = rawHostCall('plugin.call', {
          method: params.method,
          params: params.params && typeof params.params === 'object' ? params.params : {},
        });
        return 'result' in v ? v.result : null;
      }
      default:
        throw new Error(`Unsupported bridge method: ${method}`);
    }
  }

  const api = {
    host: {
      async getBots() { return desktopBridgeCall('host.getBots'); },
      async getActiveContext() { return { computerId: 'cmp-local', activeBotId }; },
    },
    workspaces: {
      async list() { return desktopBridgeCall('workspaces.list'); },
    },
    workspace: {
      async listFiles(params) { return desktopBridgeCall('workspace.listFiles', params); },
      async readText(params) { return desktopBridgeCall('workspace.readText', params); },
      async writeText(params) { return desktopBridgeCall('workspace.writeText', params); },
    },
    storage: {
      async get(key) { return desktopBridgeCall('storage.get', { key }); },
      async set(key, value) { return desktopBridgeCall('storage.set', { key, value }); },
    },
    plugin: {
      async call(method, params) { return desktopBridgeCall('plugin.call', { method, params }); },
    },
  };
  return { api, kv, workspaceFiles };
}

test('charts.js: CSV quoted newlines, TSV, JSON parsing, aggregation, sanitization, and ECharts options', () => {
  const csv = 'region,note,amount\n"East","line1\nline2",100\n"East","ok",50\n"West","quoted ""x""",200\n';
  const parsedCsv = chartsModel.parseDatasetText('.csv', csv);
  assert.deepEqual(parsedCsv.columns, ['region', 'note', 'amount']);
  assert.equal(parsedCsv.rows.length, 3);
  assert.equal(parsedCsv.rows[0].note, 'line1\nline2');
  assert.equal(parsedCsv.rows[2].note, 'quoted "x"');

  const parsedTsv = chartsModel.parseDatasetText('m.tsv', 'a\tb\nX\t12\n');
  assert.equal(parsedTsv.rows[0].b, 12);

  const parsedJson = chartsModel.parseDatasetText('m.json', JSON.stringify({ rows: [{ k: 'A', v: 10 }, { k: 'A', v: 20 }] }));
  const aggRes = chartsModel.aggregateDataset({
    columns: parsedJson.columns,
    rows: parsedJson.rows,
    xField: 'k',
    yFields: ['v'],
    agg: 'avg',
    sort: 'desc',
    topN: 10,
  });
  assert.equal(aggRes.rows.length, 1);
  assert.equal(aggRes.rows[0].v, 15);
  assert.ok(aggRes.kpiCards.length >= 4);

  // Sanitization rejects XSS / formatter / JS callbacks / oversize
  assert.throws(() => chartsModel.sanitizeChartSpec({ title: '<script>alert(1)</script>', chartType: 'bar' }));
  assert.throws(() => chartsModel.sanitizeChartSpec({ title: 'OK', chartType: 'bar', echartsThemeHints: { formatter: 'function(x){return x;}' } }));
  assert.throws(() => chartsModel.sanitizeChartSpec({ title: 'OK', chartType: 'bar', dataRows: [{ a: 'javascript:alert(1)' }] }));

  // ECharts option builders produce valid non-empty declarative options
  for (const chartType of ['bar', 'line', 'area', 'pie', 'scatter']) {
    const opt = chartsModel.buildEChartsOption({
      id: `t-${chartType}`,
      title: '测试图表',
      chartType,
      columns: ['region', 'amount'],
      xField: 'region',
      yFields: ['amount'],
      dataRows: parsedCsv.rows,
    }, true);
    assert.ok(Array.isArray(opt.series) && opt.series.length > 0);
  }

  const msg = chartsModel.buildGroupInsightMessage({
    id: 'rev',
    title: '收入统计',
    columns: ['region', 'amount'],
    xField: 'region',
    yFields: ['amount'],
    dataRows: [{ region: 'West', amount: 200 }],
    kpiCards: [{ label: '合计', value: 200 }],
  }, '.codync/charts/rev.chart.json');
  assert.match(msg, /收入统计/);
  assert.match(msg, /\.codync\/charts\/rev\.chart\.json/);
});

test('Desktop Bridge: split workspace.listFiles handles 404 charts dir, saves chart/SVG/HTML via real Python backend', async () => {
  const workspaceFiles = new Map([
    ['grp-1:reports/q4.csv', '地区,收入\n华东,1500\n华南,900\n'],
    ['grp-1:.codync/secret.json', '{"ignore":true}'],
  ]);
  const tmpDataDir = fs.mkdtempSync(path.join(os.tmpdir(), 'dc-bridge-test-'));
  try {
    const { api, workspaceFiles: filesOut } = createDesktopBridgeHarness({
      bots: [
        { id: 'bot-1', name: 'Solo', kind: 'bot' },
        { id: 'grp-1', name: 'Analytics Group', kind: 'group' },
      ],
      workspaces: [
        { botId: 'bot-1', hasProject: false },
        { botId: 'grp-1', hasProject: true },
      ],
      activeBotId: 'grp-1',
      workspaceFiles,
      pluginHandler(method, params) {
        const rawStdout = execFileSync('python3', [path.join(PLUGIN_ROOT, 'bin', 'plugin.py')], {
          input: JSON.stringify({ jsonrpc: '2.0', id: 1, method: 'ui/call', params: { method, params } }) + '\n',
          env: { ...process.env, PYTHONDONTWRITEBYTECODE: '1', CODYNC_PLUGIN_DATA_DIR: tmpDataDir },
          encoding: 'utf8',
        });
        const resp = JSON.parse(rawStdout.trim().split('\n')[0]);
        assert.ok(resp.result, `expected result for ${method}, got ${rawStdout}`);
        return resp.result;
      },
    });

    const roster = await bridgeApp.fetchRosterWithApi(api, true);
    assert.equal(roster.bots.length, 2);
    assert.equal(bridgeApp.pickDefaultGroupIdFromData(roster.bots, roster.workspacesById, roster.activeBotId), 'grp-1');

    // Split scan: data files finds reports/q4.csv (skipping .codync), .codync/charts 404 yields []
    const dataFiles = await bridgeApp.scanWorkspaceDataFilesWithApi(api, roster.workspacesById, 'grp-1');
    assert.equal(dataFiles.length, 1);
    assert.equal(dataFiles[0].relativePath, 'reports/q4.csv');

    const initialSaved = await bridgeApp.listSavedChartsWithApi(api, roster.workspacesById, 'grp-1');
    assert.equal(initialSaved.storageKind, 'workspace');
    assert.deepEqual(initialSaved.charts, []);

    // Save spec, SVG, and offline HTML report
    const saved = await bridgeApp.saveChartSpecWithApi(api, roster.workspacesById, 'grp-1', {
      id: 'q4-rev',
      title: 'Q4 收入分布',
      chartType: 'bar',
      columns: ['地区', '收入'],
      xField: '地区',
      yFields: ['收入'],
      dataRows: [{ 地区: '华东', 收入: 1500 }, { 地区: '华南', 收入: 900 }],
      kpiCards: [{ label: '总收入', value: 2400 }],
    });
    assert.equal(saved.relativePath, '.codync/charts/q4-rev.chart.json');

    const afterSaved = await bridgeApp.listSavedChartsWithApi(api, roster.workspacesById, 'grp-1');
    assert.equal(afterSaved.charts.length, 1);
    assert.equal(afterSaved.charts[0].id, 'q4-rev');

    const svgRes = await bridgeApp.exportSvgWithApi(
      api,
      roster.workspacesById,
      'grp-1',
      'q4-rev',
      '<svg xmlns="http://www.w3.org/2000/svg" width="100" height="40"><rect width="100" height="40"/></svg>',
    );
    assert.equal(svgRes.relativePath, '.codync/charts/q4-rev.svg');

    const htmlRes = await bridgeApp.exportHtmlWithApi(api, roster.workspacesById, 'grp-1', saved.spec, svgRes.svg);
    assert.equal(htmlRes.relativePath, '.codync/charts/q4-rev-report.html');
    assert.match(htmlRes.html, /^<!DOCTYPE html>/);
    assert.match(htmlRes.html, /Q4 收入分布/);
    assert.equal(filesOut.has('grp-1:.codync/charts/q4-rev-report.html'), true);

    // Unindexed savePng returns graceful workspace_not_indexed_by_tool
    const pngRes = await bridgeApp.savePngWithApi(api, 'grp-1', 'q4-rev', 'data:image/png;base64,iVBORw0KGgo=');
    assert.equal(pngRes.ok, false);
    assert.equal(pngRes.reason, 'workspace_not_indexed_by_tool');
  } finally {
    fs.rmSync(tmpDataDir, { recursive: true, force: true });
  }
});

test('Desktop Bridge: unbound KV fallback preserves existing charts via storage.get/set', async () => {
  const { api } = createDesktopBridgeHarness({
    bots: [{ id: 'solo-1', name: 'Solo', kind: 'bot' }],
    workspaces: [{ botId: 'solo-1', hasProject: false }],
  });
  const roster = await bridgeApp.fetchRosterWithApi(api, true);

  const emptyList = await bridgeApp.listSavedChartsWithApi(api, roster.workspacesById, 'solo-1');
  assert.equal(emptyList.storageKind, 'kv');
  assert.deepEqual(emptyList.charts, []);

  await bridgeApp.saveChartSpecWithApi(api, roster.workspacesById, 'solo-1', {
    id: 'kv-1',
    title: 'KV 图表',
    chartType: 'kpi',
    kpiCards: [{ label: '指标', value: 42 }],
  });

  const listed = await bridgeApp.listSavedChartsWithApi(api, roster.workspacesById, 'solo-1');
  assert.equal(listed.charts.length, 1);
  assert.equal(listed.charts[0].id, 'kv-1');
  const loaded = await bridgeApp.loadChartSpecWithApi(api, roster.workspacesById, 'solo-1', 'kv-1');
  assert.equal(loaded.title, 'KV 图表');
});

test('Drift guard: apps/desktop/src/main/plugins.ts mapBridgeMethodToHost unwrap rules stay aligned', () => {
  const repoRoot = path.resolve(PLUGIN_ROOT, '..', '..');
  const src = fs.readFileSync(path.join(repoRoot, 'apps', 'desktop', 'src', 'main', 'plugins.ts'), 'utf8');
  const fnStart = src.indexOf('function mapBridgeMethodToHost(');
  const fnEnd = src.indexOf('\nasync function executeHostBridgeCall(', fnStart);
  assert.ok(fnStart >= 0 && fnEnd > fnStart);
  const body = src.slice(fnStart, fnEnd);

  assert.match(body, /case\s+['"]host\.getBots['"]:[\s\S]*?unwrap:\s*\(v\)\s*=>\s*v\.bots\s*\?\?\s*\[\]/);
  assert.match(body, /case\s+['"]workspaces\.list['"]:[\s\S]*?unwrap:\s*\(v\)\s*=>\s*v\.workspaces\s*\?\?\s*\[\]/);
  assert.match(body, /case\s+['"]workspace\.listFiles['"]:[\s\S]*?unwrap:\s*\(v\)\s*=>\s*v\b/);
  assert.match(body, /case\s+['"]workspace\.readText['"]:[\s\S]*?unwrap:\s*\(v\)\s*=>\s*v\b/);
  assert.match(body, /case\s+['"]workspace\.writeText['"]:[\s\S]*?unwrap:\s*\(v\)\s*=>\s*v\b/);
  assert.match(body, /case\s+['"]storage\.get['"]:[\s\S]*?unwrap:\s*\(v\)\s*=>\s*\(?v\.found\s*\?\s*v\.value\s*:\s*null\)?/);
  assert.match(body, /case\s+['"]storage\.set['"]:[\s\S]*?unwrap:\s*\(v\)\s*=>\s*v\b/);
  assert.match(body, /case\s+['"]plugin\.call['"]:[\s\S]*?unwrap:\s*\(v\)\s*=>\s*\(?['"]result['"]\s+in\s+v\s*\?\s*v\.result\s*:\s*null\)?/);
});
