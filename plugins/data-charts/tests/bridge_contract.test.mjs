import test from 'node:test';
import assert from 'node:assert/strict';
import { createRequire } from 'node:module';
import { execFileSync } from 'node:child_process';
import fs from 'node:fs';
import zlib from 'node:zlib';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const require = createRequire(import.meta.url);
const __dirname = path.dirname(fileURLToPath(import.meta.url));
const PLUGIN_ROOT = path.resolve(__dirname, '..');

const chartsModel = require('../ui/charts.js');
const xlsxModel = require('../ui/xlsx.js');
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
function buildTestZip(entries) {
  const localParts = [];
  const cdParts = [];
  let offset = 0;

  for (const [name, content] of Object.entries(entries)) {
    const nameBuf = Buffer.from(name, 'utf8');
    const rawBuf = Buffer.isBuffer(content) ? content : Buffer.from(String(content), 'utf8');
    const compBuf = zlib.deflateRawSync(rawBuf);

    const lfh = Buffer.alloc(30);
    lfh.writeUInt32LE(0x04034B50, 0);
    lfh.writeUInt16LE(20, 4);
    lfh.writeUInt16LE(0, 6);
    lfh.writeUInt16LE(8, 8);
    lfh.writeUInt32LE(compBuf.length, 18);
    lfh.writeUInt32LE(rawBuf.length, 22);
    lfh.writeUInt16LE(nameBuf.length, 26);
    lfh.writeUInt16LE(0, 28);
    localParts.push(lfh, nameBuf, compBuf);

    const cd = Buffer.alloc(46);
    cd.writeUInt32LE(0x02014B50, 0);
    cd.writeUInt16LE(20, 4);
    cd.writeUInt16LE(20, 6);
    cd.writeUInt16LE(0, 8);
    cd.writeUInt16LE(8, 10);
    cd.writeUInt32LE(compBuf.length, 20);
    cd.writeUInt32LE(rawBuf.length, 24);
    cd.writeUInt16LE(nameBuf.length, 28);
    cd.writeUInt16LE(0, 30);
    cd.writeUInt16LE(0, 32);
    cd.writeUInt32LE(offset, 42);
    cdParts.push(cd, nameBuf);

    offset += lfh.length + nameBuf.length + compBuf.length;
  }

  const cdBuf = Buffer.concat(cdParts);
  const eocd = Buffer.alloc(22);
  eocd.writeUInt32LE(0x06054B50, 0);
  eocd.writeUInt16LE(Object.keys(entries).length, 8);
  eocd.writeUInt16LE(Object.keys(entries).length, 10);
  eocd.writeUInt32LE(cdBuf.length, 12);
  eocd.writeUInt32LE(offset, 16);
  return Buffer.concat([...localParts, cdBuf, eocd]);
}

function buildMinimalBiff8Ole2Xls() {
  function biffRec(id, payload) {
    const hdr = Buffer.alloc(4);
    hdr.writeUInt16LE(id, 0);
    hdr.writeUInt16LE(payload.length, 2);
    return Buffer.concat([hdr, payload]);
  }
  function biffShortStr(s) {
    const strBuf = Buffer.from(s, 'latin1');
    return Buffer.concat([Buffer.from([strBuf.length, 0x00]), strBuf]);
  }
  function biffLabel16(row, col, s) {
    const hdr = Buffer.alloc(8);
    hdr.writeUInt16LE(row, 0);
    hdr.writeUInt16LE(col, 2);
    hdr.writeUInt16LE(0, 4);
    const strBuf = Buffer.from(s, 'latin1');
    hdr.writeUInt16LE(strBuf.length, 6);
    return biffRec(0x0204, Buffer.concat([hdr, Buffer.from([0x00]), strBuf]));
  }
  function biffNumber(row, col, val) {
    const payload = Buffer.alloc(14);
    payload.writeUInt16LE(row, 0);
    payload.writeUInt16LE(col, 2);
    payload.writeUInt16LE(0, 4);
    payload.writeDoubleLE(val, 6);
    return biffRec(0x0203, payload);
  }

  const bofGlobals = Buffer.alloc(16);
  bofGlobals.writeUInt16LE(0x0600, 0);
  bofGlobals.writeUInt16LE(0x0005, 2);
  const recBofG = biffRec(0x0809, bofGlobals);

  const bsName = biffShortStr('Sales');
  const bsMeta = Buffer.alloc(6);
  // Placeholder bofOffset updated below
  const recBoundTemp = biffRec(0x0085, Buffer.concat([bsMeta, bsName]));
  const recEofG = biffRec(0x000A, Buffer.alloc(0));

  const sheetStart = recBofG.length + recBoundTemp.length + recEofG.length;
  bsMeta.writeUInt32LE(sheetStart, 0);
  const recBound = biffRec(0x0085, Buffer.concat([bsMeta, bsName]));

  const bofSheet = Buffer.alloc(16);
  bofSheet.writeUInt16LE(0x0600, 0);
  bofSheet.writeUInt16LE(0x0010, 2);
  const workbookStream = Buffer.concat([
    recBofG,
    recBound,
    recEofG,
    biffRec(0x0809, bofSheet),
    biffLabel16(0, 0, 'region'),
    biffLabel16(0, 1, 'amount'),
    biffLabel16(1, 0, 'North'),
    biffNumber(1, 1, 320),
    biffRec(0x000A, Buffer.alloc(0)),
  ]);

  // Wrap workbookStream into minimal OLE2 CDF (sector 0..N, FAT in sector 0, dir in sector 1, stream starts at sector 2)
  const SECTOR = 512;
  const streamSectors = Math.max(1, Math.ceil(workbookStream.length / SECTOR));
  const totalSectors = 2 + streamSectors;
  const fileBuf = Buffer.alloc(SECTOR * (1 + totalSectors));

  // Header
  Buffer.from([0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1]).copy(fileBuf, 0);
  fileBuf.writeUInt16LE(0xFFFE, 28);
  fileBuf.writeUInt16LE(9, 30); // sectorSize = 512
  fileBuf.writeUInt16LE(6, 32);
  fileBuf.writeUInt32LE(1, 44); // 1 FAT sector
  fileBuf.writeUInt32LE(1, 48); // first dir sector = 1
  fileBuf.writeUInt32LE(0x1000, 56); // mini stream cutoff
  fileBuf.writeUInt32LE(0xFFFFFFFE, 60);
  fileBuf.writeUInt32LE(0xFFFFFFFE, 68);
  fileBuf.writeInt32LE(0, 76); // DIFAT[0] = sector 0
  for (let i = 1; i < 109; i += 1) fileBuf.writeUInt32LE(0xFFFFFFFF, 76 + i * 4);

  // Sector 0: FAT
  const fatBase = SECTOR;
  fileBuf.writeUInt32LE(0xFFFFFFFD, fatBase + 0 * 4); // FAT sector
  fileBuf.writeUInt32LE(0xFFFFFFFE, fatBase + 1 * 4); // Dir sector
  for (let s = 0; s < streamSectors; s += 1) {
    const secId = 2 + s;
    const nextId = s + 1 < streamSectors ? secId + 1 : 0xFFFFFFFE;
    fileBuf.writeUInt32LE(nextId, fatBase + secId * 4);
  }
  for (let k = totalSectors; k < 128; k += 1) {
    fileBuf.writeUInt32LE(0xFFFFFFFF, fatBase + k * 4);
  }

  // Sector 1: Directory (Entry 0 = Root Entry, Entry 1 = Workbook)
  const dirBase = SECTOR * 2;
  const rootName = Buffer.from('Root Entry\0', 'utf16le');
  rootName.copy(fileBuf, dirBase);
  fileBuf.writeUInt16LE(rootName.length, dirBase + 64);
  fileBuf[dirBase + 66] = 5; // Root Storage
  fileBuf.writeUInt32LE(1, dirBase + 76); // child = 1

  const wbOff = dirBase + 128;
  const wbName = Buffer.from('Workbook\0', 'utf16le');
  wbName.copy(fileBuf, wbOff);
  fileBuf.writeUInt16LE(wbName.length, wbOff + 64);
  fileBuf[wbOff + 66] = 2; // Stream
  fileBuf.writeUInt32LE(0xFFFFFFFF, wbOff + 68);
  fileBuf.writeUInt32LE(0xFFFFFFFF, wbOff + 72);
  fileBuf.writeUInt32LE(0xFFFFFFFF, wbOff + 76);
  fileBuf.writeUInt32LE(2, wbOff + 116); // startSector = 2
  fileBuf.writeUInt32LE(workbookStream.length, wbOff + 120);

  // Sector 2+: Workbook stream
  workbookStream.copy(fileBuf, SECTOR * 3);
  return fileBuf;
}

test('xlsx.js: parses multi-sheet deflate-raw .xlsx, clamps maxRows, and handles .xls variants offline', async () => {
  const sheet1Rows = [
    '<row r="1"><c r="A1" t="s"><v>0</v></c><c r="B1" t="s"><v>1</v></c></row>',
  ];
  for (let i = 1; i <= 15; i += 1) {
    sheet1Rows.push(
      `<row r="${i + 1}"><c r="A${i + 1}" t="inlineStr"><is><t>Item-${i}</t></is></c><c r="B${i + 1}"><v>${i * 10}</v></c></row>`,
    );
  }
  const xlsxBuf = buildTestZip({
    'xl/workbook.xml': `<?xml version="1.0" encoding="UTF-8"?>
      <workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships">
        <sheets>
          <sheet name="Summary" sheetId="1" r:id="rId1"/>
          <sheet name="Details" sheetId="2" r:id="rId2"/>
        </sheets>
      </workbook>`,
    'xl/_rels/workbook.xml.rels': `<?xml version="1.0" encoding="UTF-8"?>
      <Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
        <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.xml"/>
        <Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet2.xml"/>
      </Relationships>`,
    'xl/sharedStrings.xml': `<?xml version="1.0" encoding="UTF-8"?>
      <sst xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" count="2" uniqueCount="2">
        <si><t>category</t></si>
        <si><t>revenue</t></si>
      </sst>`,
    'xl/worksheets/sheet1.xml': `<?xml version="1.0" encoding="UTF-8"?>
      <worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main">
        <sheetData>${sheet1Rows.join('')}</sheetData>
      </worksheet>`,
    'xl/worksheets/sheet2.xml': `<?xml version="1.0" encoding="UTF-8"?>
      <worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main">
        <sheetData>
          <row r="1"><c r="A1" t="inlineStr"><is><t>city</t></is></c><c r="B1" t="inlineStr"><is><t>orders</t></is></c></row>
          <row r="2"><c r="A2" t="inlineStr"><is><t>Shanghai</t></is></c><c r="B2"><v>88</v></c></row>
        </sheetData>
      </worksheet>`,
  });

  const parsedS1 = await xlsxModel.parseSpreadsheetBuffer(xlsxBuf, 'sales.xlsx', { maxRows: 10 });
  assert.equal(parsedS1.format, 'xlsx');
  assert.deepEqual(parsedS1.sheets, ['Summary', 'Details']);
  assert.equal(parsedS1.activeSheet, 'Summary');
  assert.deepEqual(parsedS1.columns, ['category', 'revenue']);
  assert.equal(parsedS1.totalRows, 15);
  assert.equal(parsedS1.truncated, true);
  assert.equal(parsedS1.rows.length, 10);
  assert.equal(parsedS1.rows[0].category, 'Item-1');
  assert.equal(parsedS1.rows[0].revenue, 10);

  const parsedS2 = await xlsxModel.parseSpreadsheetBuffer(xlsxBuf, 'sales.xlsx', { sheetName: 'Details' });
  assert.equal(parsedS2.activeSheet, 'Details');
  assert.deepEqual(parsedS2.columns, ['city', 'orders']);
  assert.equal(parsedS2.rows[0].city, 'Shanghai');
  assert.equal(parsedS2.rows[0].orders, 88);

  // BIFF8 OLE2 .xls
  const biffBuf = buildMinimalBiff8Ole2Xls();
  const parsedBiff = await xlsxModel.parseSpreadsheetBuffer(biffBuf, 'legacy.xls');
  assert.equal(parsedBiff.format, 'xls-biff8');
  assert.deepEqual(parsedBiff.sheets, ['Sales']);
  assert.deepEqual(parsedBiff.columns, ['region', 'amount']);
  assert.equal(parsedBiff.rows[0].region, 'North');
  assert.equal(parsedBiff.rows[0].amount, 320);

  // SpreadsheetML 2003 XML .xls
  const xmlXls = `<Workbook><Worksheet ss:Name="Q1"><Table>
    <Row><Cell><Data>dept</Data></Cell><Cell><Data>cost</Data></Cell></Row>
    <Row><Cell><Data>R&amp;D</Data></Cell><Cell><Data>512</Data></Cell></Row>
  </Table></Worksheet></Workbook>`;
  const parsedXml = await xlsxModel.parseSpreadsheetBuffer(Buffer.from(xmlXls, 'utf8'), 'report.xls');
  assert.equal(parsedXml.format, 'xls-xml');
  assert.deepEqual(parsedXml.sheets, ['Q1']);
  assert.equal(parsedXml.rows[0].dept, 'R&D');
  assert.equal(parsedXml.rows[0].cost, 512);

  // HTML table .xls
  const htmlXls = `<table><tr><th>k</th><th>v</th></tr><tr><td>Alpha</td><td>99</td></tr></table>`;
  const parsedHtml = await xlsxModel.parseSpreadsheetBuffer(Buffer.from(htmlXls, 'utf8'), 'export.xls');
  assert.equal(parsedHtml.format, 'xls-html');
  assert.equal(parsedHtml.rows[0].k, 'Alpha');
  assert.equal(parsedHtml.rows[0].v, 99);
});

test('v2 Bridge contracts: streaming attachment handle, chat.setDraft, settings, uiState cap, commands, and card extraction', async () => {
  const xlsxBuf = buildTestZip({
    'xl/workbook.xml': '<workbook><sheets><sheet name="Sheet1" sheetId="1" r:id="rId1"/></sheets></workbook>',
    'xl/_rels/workbook.xml.rels': '<Relationships><Relationship Id="rId1" Target="worksheets/sheet1.xml"/></Relationships>',
    'xl/worksheets/sheet1.xml': `<worksheet><sheetData>
      <row r="1"><c r="A1" t="inlineStr"><is><t>team</t></is></c><c r="B1" t="inlineStr"><is><t>score</t></is></c></row>
      <row r="2"><c r="A2" t="inlineStr"><is><t>Core</t></is></c><c r="B2"><v>95</v></c></row>
    </sheetData></worksheet>`,
  });

  const handleCalls = [];
  const fetchCalls = [];
  const draftCalls = [];
  let sendMessageCalled = false;

  const v2Api = {
    attachment: {
      async getHandle(params) {
        handleCalls.push(params);
        return { url: 'codync-plugin://data-charts/_codync/attachment/tok-fresh', name: 'metrics.xlsx', size: xlsxBuf.length };
      },
    },
    chat: {
      async setDraft(params) {
        draftCalls.push(params);
        return { ok: true, drafted: true };
      },
    },
    ui: {
      async sendMessage() {
        sendMessageCalled = true;
        throw new Error('ui.sendMessage must never be called in v2');
      },
    },
  };

  async function mockFetch(url) {
    fetchCalls.push(url);
    if (url.includes('tok-stale')) {
      return { ok: false, status: 403 };
    }
    return {
      ok: true,
      status: 200,
      async arrayBuffer() {
        return xlsxBuf.buffer.slice(xlsxBuf.byteOffset, xlsxBuf.byteOffset + xlsxBuf.byteLength);
      },
    };
  }

  // Case 1: attachment context without handleUrl calls getHandle + streams fetch(url)
  const loadedFromHandle = await bridgeApp.loadAttachmentViaHandleWithApi(
    v2Api,
    mockFetch,
    { attachment: { botId: 'grp-1', uploadId: 'up-1', entryId: 'ent-1', name: 'metrics.xlsx', source: 'uploads' } },
    { defaultChartType: 'pie', maxRows: 100, showLegend: false },
  );
  assert.equal(handleCalls.length, 1);
  assert.equal(handleCalls[0].botId, 'grp-1');
  assert.equal(fetchCalls[0], 'codync-plugin://data-charts/_codync/attachment/tok-fresh');
  assert.equal(loadedFromHandle.dataset.rows[0].team, 'Core');
  assert.equal(loadedFromHandle.dataset.rows[0].score, 95);

  // Case 2: stale pre-minted handleUrl falls back cleanly to getHandle
  const loadedAfterRetry = await bridgeApp.loadAttachmentViaHandleWithApi(
    v2Api,
    mockFetch,
    {
      handleUrl: 'codync-plugin://data-charts/_codync/attachment/tok-stale',
      attachment: { botId: 'grp-1', uploadId: 'up-1', entryId: 'ent-1', name: 'metrics.xlsx' },
    },
    {},
  );
  assert.equal(handleCalls.length, 2);
  assert.equal(loadedAfterRetry.dataset.rows[0].score, 95);

  // Drafting writes via chat.setDraft and never calls ui.sendMessage
  await bridgeApp.writeInsightDraftWithApi(
    v2Api,
    'grp-1',
    {
      id: 'score-card',
      title: '团队得分',
      chartType: 'bar',
      columns: ['team', 'score'],
      xField: 'team',
      yFields: ['score'],
      dataRows: [{ team: 'Core', score: 95 }],
      kpiCards: [{ label: '最高分', value: 95 }],
    },
    '.codync/charts/score-card.chart.json',
  );
  assert.equal(sendMessageCalled, false);
  assert.equal(draftCalls.length, 1);
  assert.equal(draftCalls[0].botId, 'grp-1');
  assert.equal(draftCalls[0].mode, 'replace');
  assert.match(draftCalls[0].text, /团队得分/);

  // Settings normalization + showLegend/compact ECharts options
  const norm = bridgeApp.normalizeSettings({ defaultChartType: 'invalid', maxRows: 999999, showLegend: false });
  assert.deepEqual(norm, { defaultChartType: 'bar', maxRows: 50000, showLegend: false });

  const compactOpt = chartsModel.buildEChartsOption({
    id: 'cmp',
    title: 'Compact',
    chartType: 'bar',
    columns: ['team', 'score'],
    xField: 'team',
    yFields: ['score'],
    dataRows: [{ team: 'Core', score: 95 }],
  }, false, { showLegend: false, compact: true });
  assert.equal(compactOpt.legend.show, false);

  // uiState snapshot stays well under 64 KiB cap even with huge inputs
  const oversizedY = Array.from({ length: 100 }, (_, i) => `metric_${i}_${'x'.repeat(200)}`);
  const snap = bridgeApp.compactUiStateSnapshot({
    slot: 'chat-right-panel',
    selectedGroupId: 'grp-1',
    title: 'T'.repeat(5000),
    yFields: oversizedY,
    tableCollapsed: true,
  });
  assert.ok(Buffer.byteLength(JSON.stringify(snap), 'utf8') <= 64 * 1024);
  assert.equal(snap.tableCollapsed, true);

  // Command routing (/chart pie, saved chart, workspace file, recent attachment)
  assert.deepEqual(bridgeApp.resolveCommandArgsEffect('pie', [], [], []), { kind: 'chartType', chartType: 'pie' });
  assert.equal(bridgeApp.resolveCommandArgsEffect('sales.csv', [], [{ relativePath: 'data/sales.csv' }], []).kind, 'workspaceFile');
  assert.equal(bridgeApp.resolveCommandArgsEffect('q4.xlsx', [], [], [{ name: 'q4.xlsx' }]).kind, 'attachment');

  // Message-card toolResult extraction
  const extracted = bridgeApp.extractChartFromToolResult({
    structuredContent: {
      chart: {
        id: 'rev-card',
        title: 'Revenue Card',
        chartType: 'bar',
        columns: ['m', 'v'],
        xField: 'm',
        yFields: ['v'],
        dataRows: [{ m: 'Jan', v: 120 }],
      },
    },
  });
  assert.equal(extracted.id, 'rev-card');
  assert.equal(extracted.dataRows[0].v, 120);
});
function buildForgedSizeZip(entries) {
  const localParts = [];
  const cdParts = [];
  let offset = 0;

  for (const { name, rawBuf, declaredUncompSize } of entries) {
    const nameBuf = Buffer.from(name, 'utf8');
    const compBuf = zlib.deflateRawSync(rawBuf);

    const lfh = Buffer.alloc(30);
    lfh.writeUInt32LE(0x04034B50, 0);
    lfh.writeUInt16LE(20, 4);
    lfh.writeUInt16LE(0, 6);
    lfh.writeUInt16LE(8, 8);
    lfh.writeUInt32LE(compBuf.length, 18);
    lfh.writeUInt32LE(declaredUncompSize, 22);
    lfh.writeUInt16LE(nameBuf.length, 26);
    lfh.writeUInt16LE(0, 28);
    localParts.push(lfh, nameBuf, compBuf);

    const cd = Buffer.alloc(46);
    cd.writeUInt32LE(0x02014B50, 0);
    cd.writeUInt16LE(20, 4);
    cd.writeUInt16LE(20, 6);
    cd.writeUInt16LE(0, 8);
    cd.writeUInt16LE(8, 10);
    cd.writeUInt32LE(compBuf.length, 20);
    cd.writeUInt32LE(declaredUncompSize, 24);
    cd.writeUInt16LE(nameBuf.length, 28);
    cd.writeUInt16LE(0, 30);
    cd.writeUInt16LE(0, 32);
    cd.writeUInt32LE(offset, 42);
    cdParts.push(cd, nameBuf);

    offset += lfh.length + nameBuf.length + compBuf.length;
  }

  const cdBuf = Buffer.concat(cdParts);
  const eocd = Buffer.alloc(22);
  eocd.writeUInt32LE(0x06054B50, 0);
  eocd.writeUInt16LE(entries.length, 8);
  eocd.writeUInt16LE(entries.length, 10);
  eocd.writeUInt32LE(cdBuf.length, 12);
  eocd.writeUInt32LE(offset, 16);
  return Buffer.concat([...localParts, cdBuf, eocd]);
}

test('xlsx.js: DecompressionStream streaming guard aborts forged-header zip bombs early without arrayBuffer materialization', async () => {
  assert.equal(typeof globalThis.DecompressionStream, 'function', 'Node 20+ DecompressionStream must exist');

  // Verify Response.prototype.arrayBuffer is not used for DecompressionStream inflation
  const origResponseArrayBuffer = globalThis.Response?.prototype?.arrayBuffer;
  let responseArrayBufferCalls = 0;
  if (origResponseArrayBuffer) {
    globalThis.Response.prototype.arrayBuffer = function (...args) {
      responseArrayBufferCalls += 1;
      return origResponseArrayBuffer.apply(this, args);
    };
  }

  try {
    // 1. Single entry: header falsely declares 128 bytes, actual deflate stream expands to 33 MiB (> 32 MiB cap)
    const bomb33MiB = Buffer.alloc(33 * 1024 * 1024, 0x41);
    const forgedSingleZip = buildForgedSizeZip([
      { name: 'xl/worksheets/sheet1.xml', rawBuf: bomb33MiB, declaredUncompSize: 128 },
    ]);
    await assert.rejects(
      () => xlsxModel.parseSpreadsheetBuffer(forgedSingleZip, 'bomb.xlsx'),
      /超过大小限制|超过 32 MiB/,
    );
    assert.equal(responseArrayBufferCalls, 0, 'DecompressionStream must stream via reader.read(), never Response.arrayBuffer()');

    // 2. Cumulative multi-entry bomb: 3 entries each 24 MiB (each <= 32 MiB, total 72 MiB > 64 MiB cap), forged small headers
    const chunk24MiB = Buffer.alloc(24 * 1024 * 1024, 0x42);
    const forgedMultiZip = buildForgedSizeZip([
      { name: 'xl/worksheets/sheet1.xml', rawBuf: chunk24MiB, declaredUncompSize: 64 },
      { name: 'xl/worksheets/sheet2.xml', rawBuf: chunk24MiB, declaredUncompSize: 64 },
      { name: 'xl/worksheets/sheet3.xml', rawBuf: chunk24MiB, declaredUncompSize: 64 },
    ]);
    await assert.rejects(
      () => xlsxModel.parseSpreadsheetBuffer(forgedMultiZip, 'multi-bomb.xlsx'),
      /超过大小限制|64 MiB/,
    );
    assert.equal(responseArrayBufferCalls, 0);
  } finally {
    if (origResponseArrayBuffer) {
      globalThis.Response.prototype.arrayBuffer = origResponseArrayBuffer;
    }
  }
});
