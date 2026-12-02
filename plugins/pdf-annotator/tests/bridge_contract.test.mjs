import assert from 'node:assert/strict';
import crypto from 'node:crypto';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import test from 'node:test';
import { createRequire } from 'node:module';
import { execFileSync } from 'node:child_process';

const require = createRequire(import.meta.url);
const PLUGIN_ROOT = path.resolve(path.dirname(new URL(import.meta.url).pathname), '..');
const annotator = require(path.join(PLUGIN_ROOT, 'ui', 'annotator.js'));
const app = require(path.join(PLUGIN_ROOT, 'ui', 'app.js'));

function createDesktopBridgeHarness({
  bots = [],
  workspaces = [],
  activeBotId = null,
  workspaceFiles = new Map(),
  workspaceBinaries = new Map(),
  kvStore = new Map(),
  pluginHandler = null,
} = {}) {
  const sentMessages = [];
  const draftedMessages = [];
  const openedFiles = [];

  const api = {
    host: {
      async getBots() {
        return bots;
      },
      async getActiveContext() {
        return { computerId: 'local', activeBotId };
      },
      watch() {
        return () => {};
      },
    },
    workspaces: {
      async list() {
        return workspaces;
      },
    },
    workspace: {
      async listFiles({ botId, prefix, extensions }) {
        const ws = workspaces.find((w) => w.botId === botId);
        if (!ws || !ws.hasProject) {
          const err = new Error('bot has no bound workspace');
          err.status = 403;
          throw err;
        }
        const results = [];
        for (const [key, content] of workspaceFiles.entries()) {
          if (!key.startsWith(`${botId}:`)) continue;
          const rel = key.slice(botId.length + 1);
          if (prefix) {
            if (!rel.startsWith(`${prefix}/`) && rel !== prefix) continue;
          } else if (rel.startsWith('.codync/') || rel.startsWith('.git/')) {
            continue;
          }
          if (Array.isArray(extensions) && extensions.length > 0) {
            const ext = path.extname(rel).replace(/^\./, '').toLowerCase();
            if (!extensions.includes(ext)) continue;
          }
          results.push({ relativePath: rel, size: Buffer.byteLength(content, 'utf8') });
        }
        for (const [key, entry] of workspaceBinaries.entries()) {
          if (!key.startsWith(`${botId}:`)) continue;
          const rel = key.slice(botId.length + 1);
          if (prefix && !rel.startsWith(`${prefix}/`)) continue;
          if (!prefix && rel.startsWith('.codync/')) continue;
          if (Array.isArray(extensions) && extensions.length > 0) {
            const ext = path.extname(rel).replace(/^\./, '').toLowerCase();
            if (!extensions.includes(ext)) continue;
          }
          results.push({ relativePath: rel, size: entry.declaredSize ?? entry.bytes.length });
        }
        if (prefix && results.length === 0) {
          const err = new Error(`prefix not found: ${prefix}`);
          err.status = 404;
          throw err;
        }
        return { botId, files: results };
      },
      async readText({ botId, relativePath }) {
        const key = `${botId}:${relativePath}`;
        if (!workspaceFiles.has(key)) {
          const err = new Error(`not found: ${relativePath}`);
          err.status = 404;
          throw err;
        }
        const content = workspaceFiles.get(key);
        return { botId, relativePath, content, bytes: Buffer.byteLength(content, 'utf8') };
      },
      async readBinary({ botId, relativePath }) {
        const key = `${botId}:${relativePath}`;
        if (!workspaceBinaries.has(key)) {
          const err = new Error(`not found: ${relativePath}`);
          err.status = 404;
          throw err;
        }
        const entry = workspaceBinaries.get(key);
        const totalSize = entry.declaredSize ?? entry.bytes.length;
        if (totalSize > annotator.MAX_BRIDGE_BINARY_BYTES) {
          const err = new Error('file exceeds 16777216 byte binary read limit');
          err.status = 413;
          throw err;
        }
        return {
          botId,
          relativePath,
          encoding: 'base64',
          data: entry.bytes.toString('base64'),
          bytes: entry.bytes.length,
        };
      },
      async writeText({ botId, relativePath, content }) {
        const key = `${botId}:${relativePath}`;
        workspaceFiles.set(key, content);
        return { botId, relativePath, bytes: Buffer.byteLength(content, 'utf8'), ok: true };
      },
    },
    storage: {
      async get(key) {
        return kvStore.has(key) ? kvStore.get(key) : null;
      },
      async set(key, value) {
        kvStore.set(key, JSON.parse(JSON.stringify(value)));
        return { key, ok: true };
      },
    },
    plugin: {
      async call(method, params) {
        if (!pluginHandler) {
          throw new Error('plugin.call disabled in harness');
        }
        return pluginHandler(method, params);
      },
    },
    ui: {
      async getTheme() {
        return { resolved: 'light' };
      },
      async draftMessage({ botId, text }) {
        draftedMessages.push({ botId, text });
        return { ok: true, botId };
      },
      async sendMessage({ botId, text }) {
        sentMessages.push({ botId, text });
        return { ok: true, sent: true, botId };
      },
      async openWorkspaceFile({ botId, relativePath }) {
        openedFiles.push({ botId, relativePath });
        return { ok: true, relativePath };
      },
    },
  };

  return { api, workspaceFiles, kvStore, sentMessages, draftedMessages, openedFiles };
}

test('annotator.js pure logic: SHA-256 parity, sidecar paths, coords, chat excerpts, binary unwrap', () => {
  const sample = 'docs/v1/设计规范.pdf';
  const expectedPyHash = crypto.createHash('sha256').update(sample, 'utf8').digest('hex');
  assert.equal(annotator.sha256Hex(sample), expectedPyHash);
  assert.equal(
    annotator.computeSidecarPath(sample),
    `.codync/pdf-annotations/doc-${expectedPyHash.slice(0, 12)}.annotations.json`,
  );

  // clientRectsToNormalized clamps & drops zero-sized rects
  const rects = annotator.clientRectsToNormalized(
    [
      { left: 120, top: 200, width: 100, height: 20 },
      { left: 100, top: 100, width: 0, height: 10 },
    ],
    { left: 100, top: 100, width: 500, height: 1000 },
  );
  assert.deepEqual(rects, [[0.04, 0.1, 0.2, 0.02]]);

  // unwrapReadBinary strictly reads `data` (never `contentBase64`)
  const decoded = annotator.unwrapReadBinary({
    botId: 'grp-1',
    relativePath: 'docs/spec.pdf',
    encoding: 'base64',
    data: Buffer.from('%PDF-1.4\n').toString('base64'),
    bytes: 9,
  });
  assert.equal(Buffer.from(decoded.bytes).toString('utf8'), '%PDF-1.4\n');
  assert.throws(() => annotator.unwrapReadBinary({ contentBase64: 'JVBERi0=' }), /data/);
  assert.throws(
    () => annotator.unwrapReadBinary({ data: 'AA==', bytes: annotator.MAX_BRIDGE_BINARY_BYTES + 1 }),
    (err) => err.status === 413,
  );

  // Excerpt formatting & HTML XSS safety
  const sc = annotator.emptySidecar('grp-1', 'docs/spec.pdf');
  sc.annotations.push(
    annotator.normalizeAnnotation({
      id: 'ann-11223344',
      page: 2,
      kind: 'highlight',
      rects: [[0.1, 0.2, 0.3, 0.04]],
      quote: '<script>alert(1)</script>',
      comment: '边界条件需确认',
      status: 'open',
    }),
  );
  const msg = annotator.buildChatExcerptMessage(sc, sc.annotations, 'single');
  assert.match(msg, /p\.2/);
  assert.match(msg, /ann-11223344/);
  assert.match(msg, /边界条件需确认/);

  const htmlDoc = annotator.buildHtmlReport(sc);
  assert.doesNotMatch(htmlDoc, /<script>/);
  assert.doesNotMatch(htmlDoc, /https?:\/\//);
});

test('Desktop Bridge: scan PDFs, 404 sidecar dir, readBinary 404/413, CRUD, chat dispatch, and report export', async () => {
  const samplePdf = Buffer.from('%PDF-1.4\n%Sample\n%%EOF\n', 'utf8');
  const workspaceBinaries = new Map([
    ['grp-1:docs/spec.pdf', { bytes: samplePdf }],
    ['grp-1:docs/huge.pdf', { bytes: Buffer.from('%PDF'), declaredSize: 17 * 1024 * 1024 }],
  ]);
  const tmpDataDir = fs.mkdtempSync(path.join(os.tmpdir(), 'pdfann-bridge-'));
  try {
    const { api, workspaceFiles, draftedMessages, sentMessages, openedFiles } = createDesktopBridgeHarness({
      bots: [
        { id: 'bot-solo', name: 'Solo', kind: 'bot' },
        { id: 'grp-1', name: 'Review Group', kind: 'group' },
      ],
      workspaces: [
        { botId: 'bot-solo', hasProject: false },
        { botId: 'grp-1', hasProject: true },
      ],
      activeBotId: 'grp-1',
      workspaceBinaries,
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

    const roster = await app.fetchRosterWithApi(api, true);
    assert.equal(app.pickDefaultGroupIdFromData(roster.bots, roster.workspacesById, roster.activeBotId), 'grp-1');

    const pdfs = await app.scanWorkspacePdfsWithApi(api, roster.workspacesById, 'grp-1');
    assert.equal(pdfs.length, 2);
    assert.equal(pdfs.find((p) => p.relativePath === 'docs/huge.pdf').tooLargeForBridge, true);

    // 404 when .codync/pdf-annotations does not exist yet
    const initialSidecars = await app.scanWorkspaceSidecarsWithApi(api, roster.workspacesById, 'grp-1');
    assert.deepEqual(initialSidecars, []);

    // readBinary decodes `data`, and classifies 404/413 gracefully
    const bin = await app.loadPdfBinaryWithApi(api, 'grp-1', 'docs/spec.pdf');
    assert.equal(Buffer.from(bin.bytes).toString('utf8'), samplePdf.toString('utf8'));
    await assert.rejects(
      () => app.loadPdfBinaryWithApi(api, 'grp-1', 'docs/missing.pdf'),
      (err) => annotator.classifyBridgeError(err).code === 'not_found',
    );
    await assert.rejects(
      () => app.loadPdfBinaryWithApi(api, 'grp-1', 'docs/huge.pdf'),
      (err) => annotator.classifyBridgeError(err).code === 'too_large',
    );

    // Add -> Resolve -> Chat Draft/Send -> Export MD & HTML
    const added = await app.addAnnotationWithApi(api, roster.workspacesById, 'grp-1', 'docs/spec.pdf', {
      page: 1,
      pageCount: 4,
      kind: 'area',
      rects: [[0.1, 0.2, 0.3, 0.15]],
      quote: '关键条款',
      comment: '需法务复核',
    });
    assert.equal(added.storageKind, 'workspace');
    assert.ok(workspaceFiles.has(`grp-1:${annotator.computeSidecarPath('docs/spec.pdf')}`));

    await app.sendExcerptToChatWithApi(api, 'grp-1', added.sidecar, [added.annotation], 'single', false);
    assert.equal(draftedMessages.length, 1);
    assert.match(draftedMessages[0].text, /需法务复核/);

    await app.sendExcerptToChatWithApi(api, 'grp-1', added.sidecar, [added.annotation], 'single', true);
    assert.equal(sentMessages.length, 1);

    const resolved = await app.resolveAnnotationWithApi(api, roster.workspacesById, 'grp-1', 'docs/spec.pdf', {
      id: added.annotation.id,
      status: 'resolved',
      reply: '已确认 OK',
    });
    assert.equal(resolved.annotation.status, 'resolved');

    const mdRes = await app.exportReportWithApi(api, roster.workspacesById, 'grp-1', resolved.sidecar, 'markdown');
    const htmlRes = await app.exportReportWithApi(api, roster.workspacesById, 'grp-1', resolved.sidecar, 'html');
    assert.equal(mdRes.written, true);
    assert.equal(htmlRes.written, true);
    assert.equal(openedFiles.length, 2);
    assert.doesNotMatch(htmlRes.content, /https?:\/\//);
  } finally {
    fs.rmSync(tmpDataDir, { recursive: true, force: true });
  }
});

test('Desktop Bridge: unbound KV fallback stores sidecar via storage.get/set', async () => {
  const { api } = createDesktopBridgeHarness({
    bots: [{ id: 'solo-1', name: 'Solo', kind: 'bot' }],
    workspaces: [{ botId: 'solo-1', hasProject: false }],
  });
  const roster = await app.fetchRosterWithApi(api, true);
  const added = await app.addAnnotationWithApi(api, roster.workspacesById, 'solo-1', 'notes/paper.pdf', {
    page: 2,
    comment: 'KV 模式下保存批注',
  });
  assert.equal(added.storageKind, 'kv');

  const reloaded = await app.loadSidecarWithApi(api, roster.workspacesById, 'solo-1', 'notes/paper.pdf');
  assert.equal(reloaded.storageKind, 'kv');
  assert.equal(reloaded.sidecar.annotations.length, 1);
  assert.equal(reloaded.sidecar.annotations[0].comment, 'KV 模式下保存批注');
});

test('Dual Drift Guard: apps/desktop/src/main/plugins.ts keeps supportFetchAPI: true and mapBridgeMethodToHost unwraps', () => {
  const repoRoot = path.resolve(PLUGIN_ROOT, '..', '..');
  const src = fs.readFileSync(path.join(repoRoot, 'apps', 'desktop', 'src', 'main', 'plugins.ts'), 'utf8');

  // Guard 1: registerPluginScheme must include supportFetchAPI: true for codync-plugin:// ES modules & CMap fetch
  const schemeStart = src.indexOf('export function registerPluginScheme(');
  const schemeEnd = src.indexOf('\nexport function registerPlugins(', schemeStart);
  assert.ok(schemeStart >= 0 && schemeEnd > schemeStart, 'registerPluginScheme not found');
  const schemeBody = src.slice(schemeStart, schemeEnd);
  assert.match(schemeBody, /standard:\s*true/);
  assert.match(schemeBody, /secure:\s*true/);
  assert.match(schemeBody, /supportFetchAPI:\s*true/);

  // Guard 2: mapBridgeMethodToHost unwrap contracts
  const fnStart = src.indexOf('function mapBridgeMethodToHost(');
  const fnEnd = src.indexOf('\nasync function executeHostBridgeCall(', fnStart);
  assert.ok(fnStart >= 0 && fnEnd > fnStart, 'mapBridgeMethodToHost not found');
  const body = src.slice(fnStart, fnEnd);

  assert.match(body, /case\s+['"]host\.getBots['"]:[\s\S]*?unwrap:\s*\(v\)\s*=>\s*v\.bots\s*\?\?\s*\[\]/);
  assert.match(body, /case\s+['"]workspaces\.list['"]:[\s\S]*?unwrap:\s*\(v\)\s*=>\s*v\.workspaces\s*\?\?\s*\[\]/);
  assert.match(body, /case\s+['"]workspace\.listFiles['"]:[\s\S]*?unwrap:\s*\(v\)\s*=>\s*v\b/);
  assert.match(body, /case\s+['"]workspace\.readText['"]:[\s\S]*?unwrap:\s*\(v\)\s*=>\s*v\b/);
  assert.match(body, /case\s+['"]workspace\.readBinary['"]:[\s\S]*?unwrap:\s*\(v\)\s*=>\s*v\b/);
  assert.match(body, /case\s+['"]workspace\.writeText['"]:[\s\S]*?unwrap:\s*\(v\)\s*=>\s*v\b/);
  assert.match(body, /case\s+['"]storage\.get['"]:[\s\S]*?unwrap:\s*\(v\)\s*=>\s*\(?v\.found\s*\?\s*v\.value\s*:\s*null\)?/);
  assert.match(body, /case\s+['"]storage\.set['"]:[\s\S]*?unwrap:\s*\(v\)\s*=>\s*v\b/);
  assert.match(body, /case\s+['"]plugin\.call['"]:[\s\S]*?unwrap:\s*\(v\)\s*=>\s*\(?['"]result['"]\s+in\s+v\s*\?\s*v\.result\s*:\s*null\)?/);
});
