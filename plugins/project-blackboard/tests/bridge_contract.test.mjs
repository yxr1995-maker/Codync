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

const boardModel = require('../ui/board.js');
const bridgeApp = require('../ui/app.js');

/**
 * Mirrors Desktop Electron main-process bridge unwrapping in
 * `apps/desktop/src/main/plugins.ts` (`mapBridgeMethodToHost`) and
 * renderer bridge handling in `PluginSandboxView.tsx`.
 */
function createDesktopBridgeHarness({
  bots = [],
  workspaces = [],
  activeBotId = null,
  kv = new Map(),
  workspaceFiles = new Map(),
  pluginHandler = null,
} = {}) {
  const hostCalls = [];

  function rawHostCall(hostMethod, hostParams) {
    hostCalls.push({ hostMethod, hostParams });
    switch (hostMethod) {
      case 'bots.list':
        return { bots };
      case 'workspaces.list':
        return { workspaces };
      case 'storage.get': {
        const key = String(hostParams.key ?? '');
        if (kv.has(key)) {
          return { found: true, value: structuredClone(kv.get(key)) };
        }
        return { found: false, value: null };
      }
      case 'storage.set': {
        const key = String(hostParams.key ?? '');
        kv.set(key, structuredClone(hostParams.value));
        const bytes = Buffer.byteLength(JSON.stringify(hostParams.value ?? null), 'utf8');
        return { key, bytes, ok: true };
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
        return {
          botId,
          relativePath: rel,
          content,
          bytes: Buffer.byteLength(content, 'utf8'),
        };
      }
      case 'workspace.writeText': {
        const botId = String(hostParams.botId ?? '');
        const rel = String(hostParams.relativePath ?? '');
        const content = String(hostParams.content ?? '');
        workspaceFiles.set(`${botId}:${rel}`, content);
        return {
          botId,
          relativePath: rel,
          bytes: Buffer.byteLength(content, 'utf8'),
          ok: true,
        };
      }
      case 'plugin.call': {
        const res = pluginHandler ? pluginHandler(hostParams.method, hostParams.params) : null;
        return { result: res };
      }
      default:
        throw new Error(`Unsupported hostMethod: ${hostMethod}`);
    }
  }

  function desktopBridgeCall(bridgeMethod, params = {}) {
    switch (bridgeMethod) {
      case 'host.getBots': {
        const v = rawHostCall('bots.list', {});
        return v.bots ?? [];
      }
      case 'workspaces.list': {
        const v = rawHostCall('workspaces.list', {});
        return v.workspaces ?? [];
      }
      case 'storage.get': {
        const v = rawHostCall('storage.get', { key: params.key });
        return v.found ? v.value : null;
      }
      case 'storage.set':
        return rawHostCall('storage.set', { key: params.key, value: params.value });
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
        throw new Error(`Unsupported bridge method: ${bridgeMethod}`);
    }
  }

  const api = {
    host: {
      async getBots() {
        return desktopBridgeCall('host.getBots');
      },
      async getActiveContext() {
        return { computerId: 'cmp-local', activeBotId };
      },
    },
    workspaces: {
      async list() {
        return desktopBridgeCall('workspaces.list');
      },
    },
    storage: {
      async get(key) {
        return desktopBridgeCall('storage.get', { key });
      },
      async set(key, value) {
        return desktopBridgeCall('storage.set', { key, value });
      },
    },
    workspace: {
      async readText(params) {
        return desktopBridgeCall('workspace.readText', params);
      },
      async writeText(params) {
        return desktopBridgeCall('workspace.writeText', params);
      },
    },
    plugin: {
      async call(method, params) {
        return desktopBridgeCall('plugin.call', { method, params });
      },
    },
  };

  return { api, hostCalls, kv, workspaceFiles };
}

test('Blocker 1: Desktop unwrapped arrays from host.getBots() and workspaces.list() load non-empty roster and bound workspace', async () => {
  const { api } = createDesktopBridgeHarness({
    bots: [
      { id: 'bot-solo', name: 'Solo Bot', kind: 'bot' },
      { id: 'grp-alpha', name: 'Alpha Squad', kind: 'group' },
    ],
    workspaces: [
      { botId: 'bot-solo', hasProject: false },
      { botId: 'grp-alpha', hasProject: true },
    ],
    activeBotId: 'grp-alpha',
  });

  const roster = await bridgeApp.fetchRosterWithApi(api, true);
  assert.equal(roster.bots.length, 2);
  assert.equal(roster.bots[1].id, 'grp-alpha');
  assert.equal(bridgeApp.hasBoundProjectInMap(roster.workspacesById, 'grp-alpha'), true);
  assert.equal(bridgeApp.hasBoundProjectInMap(roster.workspacesById, 'bot-solo'), false);
  assert.equal(
    bridgeApp.pickDefaultGroupIdFromData(roster.bots, roster.workspacesById, roster.activeBotId),
    'grp-alpha',
  );
});

test('Blocker 1 fallback: legacy wrapped payloads ({ bots }, { workspaces }) also unwrap cleanly', () => {
  assert.equal(bridgeApp.unwrapBotsList([{ id: 'b1' }]).length, 1);
  assert.equal(bridgeApp.unwrapBotsList({ bots: [{ id: 'b1' }, { id: 'b2' }] }).length, 2);
  assert.equal(bridgeApp.unwrapBotsList(null).length, 0);

  assert.equal(bridgeApp.unwrapWorkspacesList([{ botId: 'b1', hasProject: true }]).length, 1);
  assert.equal(bridgeApp.unwrapWorkspacesList({ workspaces: [{ botId: 'b1', hasProject: false }] }).length, 1);
  assert.equal(bridgeApp.unwrapWorkspacesList(undefined).length, 0);
});

test('Blocker 2: Unbound KV storage.get() reads unwrapped Desktop object without losing existing cards, and returns empty board on null', async () => {
  const existingBoard = {
    schemaVersion: 1,
    groupId: 'bot-solo',
    goal: 'Keep existing KV cards intact',
    updatedAt: 1700000000000,
    updatedBy: 'bot-solo',
    cards: [
      {
        id: 'card-01',
        title: 'Existing KV card',
        column: 'in_progress',
        ownerBotId: 'bot-solo',
        ownerName: 'Solo Bot',
        summary: 'Persisted before reload',
        blocker: null,
        artifacts: ['notes/spec.md'],
        updatedAt: 1700000000000,
      },
    ],
  };

  const kv = new Map([[boardModel.kvKeyForGroup('bot-solo'), existingBoard]]);
  const { api } = createDesktopBridgeHarness({
    bots: [{ id: 'bot-solo', name: 'Solo Bot', kind: 'bot' }],
    workspaces: [{ botId: 'bot-solo', hasProject: false }],
    kv,
  });

  const roster = await bridgeApp.fetchRosterWithApi(api, true);
  const loaded = await bridgeApp.loadBoardWithApi(api, roster.workspacesById, 'bot-solo');

  assert.equal(loaded.storageKind, 'kv');
  assert.equal(loaded.board.goal, 'Keep existing KV cards intact');
  assert.equal(loaded.board.cards.length, 1);
  assert.equal(loaded.board.cards[0].id, 'card-01');
  assert.equal(loaded.board.cards[0].column, 'in_progress');

  // Adding a second card and persisting preserves card-01
  const updatedBoard = {
    ...loaded.board,
    cards: [
      ...loaded.board.cards,
      boardModel.normalizeCard({
        id: 'card-02',
        title: 'Second card',
        column: 'todo',
      }),
    ],
  };
  await bridgeApp.persistBoardWithApi(api, roster.workspacesById, 'bot-solo', updatedBoard, 'user');
  const reloaded = await bridgeApp.loadBoardWithApi(api, roster.workspacesById, 'bot-solo');
  assert.equal(reloaded.board.cards.length, 2);
  assert.equal(reloaded.board.cards[0].title, 'Existing KV card');
  assert.equal(reloaded.board.cards[1].title, 'Second card');

  // Uninitialized KV group -> storage.get returns null -> emptyBoard
  const missingLoaded = await bridgeApp.loadBoardWithApi(api, roster.workspacesById, 'bot-empty');
  assert.equal(missingLoaded.storageKind, 'kv');
  assert.equal(missingLoaded.board.groupId, 'bot-empty');
  assert.equal(missingLoaded.board.cards.length, 0);
});

test('Blocker 2 edge cases: unwrapStorageGet handles Desktop null, direct board, and legacy { found, value }', () => {
  assert.equal(bridgeApp.unwrapStorageGet(null), null);
  assert.equal(bridgeApp.unwrapStorageGet(undefined), null);
  assert.equal(bridgeApp.unwrapStorageGet({ found: false, value: null }), null);
  assert.deepEqual(bridgeApp.unwrapStorageGet({ found: true, value: { goal: 'Legacy' } }), { goal: 'Legacy' });
  const direct = { schemaVersion: 1, groupId: 'g1', goal: 'Direct', cards: [] };
  assert.deepEqual(bridgeApp.unwrapStorageGet(direct), direct);
});

test('Bound project workspace.readText / writeText handles 404 initialization and JSON persistence', async () => {
  const { api, workspaceFiles } = createDesktopBridgeHarness({
    bots: [{ id: 'grp-alpha', name: 'Alpha Squad', kind: 'group' }],
    workspaces: [{ botId: 'grp-alpha', hasProject: true }],
  });

  const roster = await bridgeApp.fetchRosterWithApi(api, true);

  // Missing .codync/blackboard.json returns 404 -> initializes clean empty board
  const initial = await bridgeApp.loadBoardWithApi(api, roster.workspacesById, 'grp-alpha');
  assert.equal(initial.storageKind, 'workspace');
  assert.equal(initial.board.groupId, 'grp-alpha');
  assert.deepEqual(initial.board.cards, []);

  // Persist updates workspace file directly
  const nextBoard = {
    ...initial.board,
    goal: 'Ship bound project',
    cards: [
      boardModel.normalizeCard({
        id: 'card-01',
        title: 'Wait review',
        column: 'blocked_waiting_user',
        ownerBotId: 'grp-alpha',
        ownerName: 'Alpha Squad',
        summary: 'Ready for review',
        blocker: 'Needs approval',
      }),
    ],
  };
  await bridgeApp.persistBoardWithApi(api, roster.workspacesById, 'grp-alpha', nextBoard, 'user');
  assert.equal(workspaceFiles.has('grp-alpha:.codync/blackboard.json'), true);

  const reread = await bridgeApp.loadBoardWithApi(api, roster.workspacesById, 'grp-alpha');
  assert.equal(reread.storageKind, 'workspace');
  assert.equal(reread.board.goal, 'Ship bound project');
  assert.equal(reread.board.cards.length, 1);
  assert.equal(reread.board.cards[0].column, 'blocked_waiting_user');
  assert.equal(boardModel.filterCards(reread.board.cards, { blockedOnly: true }).length, 1);
});

test('Blocker 3: Desktop unwrapped plugin.call("board.exportHtml") returns HTML via real Python backend', async () => {
  const sampleBoard = {
    schemaVersion: 1,
    groupId: 'grp-alpha',
    goal: 'Desktop bridge export verification',
    updatedAt: 1700000001000,
    updatedBy: 'user',
    cards: [
      {
        id: 'card-01',
        title: 'Verify HTML export',
        column: 'blocked_waiting_user',
        ownerBotId: 'bot-dev',
        ownerName: 'Dev Bot',
        summary: 'Check escaped output',
        blocker: 'Waiting CI',
        artifacts: ['report.md'],
        updatedAt: 1700000001000,
      },
    ],
  };

  const tmpDataDir = fs.mkdtempSync(path.join(os.tmpdir(), 'pb-bridge-test-'));
  try {
    const { api } = createDesktopBridgeHarness({
      pluginHandler(method, params) {
        assert.equal(method, 'board.exportHtml');
        const rawStdout = execFileSync('python3', [path.join(PLUGIN_ROOT, 'bin', 'plugin.py')], {
          input: JSON.stringify({
            jsonrpc: '2.0',
            id: 1,
            method: 'ui/call',
            params: { method, params },
          }) + '\n',
          env: {
            ...process.env,
            PYTHONDONTWRITEBYTECODE: '1',
            CODYNC_PLUGIN_DATA_DIR: tmpDataDir,
          },
          encoding: 'utf8',
        });
        const rpcResp = JSON.parse(rawStdout.trim().split('\n')[0]);
        assert.ok(rpcResp.result && rpcResp.result.ok);
        return rpcResp.result;
      },
    });

    const html = await bridgeApp.exportBoardHtmlWithApi(api, 'grp-alpha', sampleBoard);
    assert.equal(typeof html, 'string');
    assert.match(html, /^<!DOCTYPE html>/);
    assert.match(html, /Desktop bridge export verification/);
    assert.match(html, /Verify HTML export/);
    assert.match(html, /Waiting CI/);
  } finally {
    fs.rmSync(tmpDataDir, { recursive: true, force: true });
  }

  // Also verify unwrapPluginCall handles legacy wrapped { result: { ok, html } }
  const wrappedUnwrapped = bridgeApp.unwrapPluginCall({ result: { ok: true, html: '<p>legacy</p>' } });
  assert.equal(wrappedUnwrapped.html, '<p>legacy</p>');
});

test('Drift guard (W1): apps/desktop/src/main/plugins.ts mapBridgeMethodToHost unwrap shapes match test harness', () => {
  const repoRoot = path.resolve(PLUGIN_ROOT, '..', '..');
  const desktopPluginsTs = path.join(repoRoot, 'apps', 'desktop', 'src', 'main', 'plugins.ts');
  const src = fs.readFileSync(desktopPluginsTs, 'utf8');

  const fnStart = src.indexOf('function mapBridgeMethodToHost(');
  assert.ok(fnStart >= 0, 'mapBridgeMethodToHost not found in apps/desktop/src/main/plugins.ts');
  const fnEnd = src.indexOf('\nasync function executeHostBridgeCall(', fnStart);
  assert.ok(fnEnd > fnStart, 'executeHostBridgeCall boundary not found');
  const fnBody = src.slice(fnStart, fnEnd);

  assert.match(
    fnBody,
    /case\s+['"]host\.getBots['"]:[\s\S]*?hostMethod:\s*['"]bots\.list['"][\s\S]*?unwrap:\s*\(v\)\s*=>\s*v\.bots\s*\?\?\s*\[\]/,
    'host.getBots unwrap drifted in Desktop main process',
  );
  assert.match(
    fnBody,
    /case\s+['"]workspaces\.list['"]:[\s\S]*?hostMethod:\s*['"]workspaces\.list['"][\s\S]*?unwrap:\s*\(v\)\s*=>\s*v\.workspaces\s*\?\?\s*\[\]/,
    'workspaces.list unwrap drifted in Desktop main process',
  );
  assert.match(
    fnBody,
    /case\s+['"]storage\.get['"]:[\s\S]*?hostMethod:\s*['"]storage\.get['"][\s\S]*?unwrap:\s*\(v\)\s*=>\s*\(?v\.found\s*\?\s*v\.value\s*:\s*null\)?/,
    'storage.get unwrap drifted in Desktop main process',
  );
  assert.match(
    fnBody,
    /case\s+['"]plugin\.call['"]:[\s\S]*?hostMethod:\s*['"]plugin\.call['"][\s\S]*?unwrap:\s*\(v\)\s*=>\s*\(?['"]result['"]\s+in\s+v\s*\?\s*v\.result\s*:\s*null\)?/,
    'plugin.call unwrap drifted in Desktop main process',
  );
  assert.match(
    fnBody,
    /case\s+['"]storage\.set['"]:[\s\S]*?unwrap:\s*\(v\)\s*=>\s*v\b/,
    'storage.set unwrap drifted in Desktop main process',
  );
  assert.match(
    fnBody,
    /case\s+['"]workspace\.readText['"]:[\s\S]*?unwrap:\s*\(v\)\s*=>\s*v\b/,
    'workspace.readText unwrap drifted in Desktop main process',
  );
  assert.match(
    fnBody,
    /case\s+['"]workspace\.writeText['"]:[\s\S]*?unwrap:\s*\(v\)\s*=>\s*v\b/,
    'workspace.writeText unwrap drifted in Desktop main process',
  );
});
