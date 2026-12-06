import type { PluginSummary } from './models'

export const PLUGIN_SCHEME = 'codync-plugin'
export const PLUGIN_BRIDGE_API_VERSION = 'codync/bridge/v1'
export const PLUGIN_BRIDGE_SDK_PATH = '_codync/bridge.js'
export const PLUGIN_BASE_CSS_PATH = '_codync/base.css'
export const PLUGIN_BRIDGE_MESSAGE_KIND = 'codync-plugin-bridge'
export const PLUGIN_MCP_APPS_PROTOCOL_VERSION = '2026-01-26'
export const PLUGIN_FRAME_CSP =
  "default-src 'self'; script-src 'self' 'wasm-unsafe-eval'; worker-src 'self' blob:; style-src 'self' 'unsafe-inline'; img-src 'self' data: blob:; font-src 'self' data:; object-src 'none'; connect-src 'self'; base-uri 'none'; form-action 'none'"

export const PLUGIN_BRIDGE_METHODS = [
  'host.getBots',
  'host.getRoutines',
  'host.getActiveContext',
  'host.get',
  'host.watch',
  'host.unwatch',
  'workspaces.list',
  'workspace.listFiles',
  'workspace.readText',
  'workspace.readBinary',
  'workspace.writeText',
  'workspace.stat',
  'workspace.watch',
  'workspace.unwatch',
  'plugin.call',
  'storage.get',
  'storage.set',
  'storage.remove',
  'storage.list',
  'ui.getTheme',
  'ui.openBot',
  'ui.draftMessage',
  'ui.sendMessage',
  'ui.openWorkspaceFile',
  'ui.openLink',
  'ui.notify',
  'ui.getState',
  'ui.setState',
  'ui.expandToPreview',
  'ui.openPreview',
  'ui.showContextMenu',
  'ui.openSlot',
  'ui.closeSlot',
  'clipboard.writeText',
  'clipboard.writeImage',
  'chat.getContext',
  'chat.setDraft',
  'chat.searchMessages',
  'chat.jumpToMessage',
  'chat.annotations.list',
  'chat.annotations.save',
  'chat.annotations.delete',
  'group.getContext',
  'group.listMembers',
  'group.listSharedFiles',
  'attachment.listRecent',
  'attachment.getHandle',
  'attachment.issueHandle',
  'attachment.exportFile',
  'routines.list',
  'routines.getLastRun',
  'settings.get',
  'settings.set',
  'events.on',
] as const

export const MCP_APPS_UI_METHODS = [
  'ui/initialize',
  'ui/call-tool',
  'ui/message',
  'ui/open-link',
  'ui/update-model-context',
  'ui/size-change',
  'ui/notifications/initialized',
  'ui/notifications/tool-input',
  'ui/notifications/tool-result',
] as const

export type McpAppsUiMethod = (typeof MCP_APPS_UI_METHODS)[number]
export const MCP_APP_FRAME_METHODS = [
  'ui/initialize',
  'ui/size-change',
  'tools/call',
  'ui/notifications/initialized',
  'ui/notifications/tool-input',
  'ui/notifications/tool-result',
] as const

export type McpAppFrameMethod = (typeof MCP_APP_FRAME_METHODS)[number]

const MCP_APP_FRAME_METHOD_SET = new Set<string>(MCP_APP_FRAME_METHODS)

export function isMcpAppFrameMethod(method: string): method is McpAppFrameMethod {
  return MCP_APP_FRAME_METHOD_SET.has(method)
}

export interface ValidatedMcpAppRpcEnvelope {
  jsonrpc: '2.0'
  /** `null` is a real JSON-RPC ID here; an omitted ID is a notification. */
  id: string | number | null
  isNotification: boolean
  method: string
  params: Record<string, unknown>
}

/** Validates only the JSON-RPC 2.0 envelope; method allowance is a separate gate. */
export function validateMcpAppRpcEnvelope(data: unknown): ValidatedMcpAppRpcEnvelope | null {
  if (!data || typeof data !== 'object' || Array.isArray(data)) return null
  const msg = data as Record<string, unknown>
  if (msg.jsonrpc !== '2.0' || typeof msg.method !== 'string' || !msg.method) return null
  if (msg.id !== undefined && msg.id !== null && typeof msg.id !== 'string' && typeof msg.id !== 'number') return null
  const params = msg.params
  if (params !== undefined && (typeof params !== 'object' || params === null || Array.isArray(params))) return null
  return {
    jsonrpc: '2.0',
    id: (msg.id as string | number | null | undefined) ?? null,
    isNotification: !Object.hasOwn(msg, 'id'),
    method: msg.method,
    params: (params as Record<string, unknown> | undefined) ?? {},
  }
}

/** Validates the envelope and narrows the method to the MCP App frame allowlist. */
export function validateMcpAppFramePayload(data: unknown): ValidatedMcpAppRpcEnvelope & { method: McpAppFrameMethod } | null {
  const envelope = validateMcpAppRpcEnvelope(data)
  if (!envelope || !isMcpAppFrameMethod(envelope.method)) return null
  return envelope as ValidatedMcpAppRpcEnvelope & { method: McpAppFrameMethod }
}

export type PluginBridgeMethod = (typeof PLUGIN_BRIDGE_METHODS)[number]

const ALLOWED_METHODS = new Set<string>(PLUGIN_BRIDGE_METHODS)
const PLUGIN_ID_RE = /^[a-z0-9][a-z0-9._-]{1,62}$/

export function isValidPluginId(id: string): boolean {
  return PLUGIN_ID_RE.test(id)
}

export function pluginOrigin(pluginId: string): string {
  return `${PLUGIN_SCHEME}://${pluginId}`
}

export function isPluginURL(url: string | null | undefined): boolean {
  return typeof url === 'string' && url.startsWith(`${PLUGIN_SCHEME}://`)
}

export function buildPluginFrameURL(pluginId: string, bundleHash: string, entry: string): string {
  const cleanEntry = entry.replace(/^\/+/, '')
  return `${PLUGIN_SCHEME}://${pluginId}/${encodeURIComponent(bundleHash)}/${cleanEntry}`
}

export interface PluginNavSlotEntry {
  key: string
  computerId: string
  pluginId: string
  bundleHash: string
  entry: string
  title: string
  icon: string
}

export function extractMainNavSlots(computerId: string, plugins: readonly PluginSummary[]): PluginNavSlotEntry[] {
  const entries: PluginNavSlotEntry[] = []
  for (const plugin of plugins) {
    if (plugin.state !== 'running' || !plugin.ui?.bundleHash || !isValidPluginId(plugin.id)) continue
    const explicitSlots = (plugin.slots ?? []).filter((s) => s && s.slot === 'main-nav')
    if (explicitSlots.length > 0) {
      for (const slot of explicitSlots) {
        entries.push({
          key: `plugin:${computerId}:${plugin.id}`,
          computerId,
          pluginId: plugin.id,
          bundleHash: plugin.ui.bundleHash,
          entry: slot.entry || plugin.ui.entry || 'index.html',
          title: slot.title || plugin.name || plugin.id,
          icon: slot.icon || 'puzzlepiece',
        })
      }
      continue
    }
    if (plugin.ui.slots?.includes('main-nav')) {
      entries.push({
        key: `plugin:${computerId}:${plugin.id}`,
        computerId,
        pluginId: plugin.id,
        bundleHash: plugin.ui.bundleHash,
        entry: plugin.ui.entry || 'index.html',
        title: plugin.name || plugin.id,
        icon: 'puzzlepiece',
      })
    }
  }
  return entries
}

export interface BridgeRequestMessage {
  kind: typeof PLUGIN_BRIDGE_MESSAGE_KIND
  apiVersion: typeof PLUGIN_BRIDGE_API_VERSION
  id: string
  method: PluginBridgeMethod
  params?: Record<string, unknown>
}

export interface BridgeResponseMessage {
  kind: typeof PLUGIN_BRIDGE_MESSAGE_KIND
  apiVersion: typeof PLUGIN_BRIDGE_API_VERSION
  id: string
  ok: boolean
  result?: unknown
  error?: { status: number; message: string }
}

export interface BridgeEventMessage {
  kind: typeof PLUGIN_BRIDGE_MESSAGE_KIND
  apiVersion: typeof PLUGIN_BRIDGE_API_VERSION
  event: string
  payload: unknown
}

export function isAllowedBridgeMethod(method: string): method is PluginBridgeMethod {
  return ALLOWED_METHODS.has(method)
}

export interface ValidatedBridgeRequest {
  id: string
  method: PluginBridgeMethod
  params: Record<string, unknown>
}

/**
 * Strictly validates the payload shape, API version, and method allowlist.
 */
export function validateBridgePayload(data: unknown): ValidatedBridgeRequest | null {
  if (!data || typeof data !== 'object' || Array.isArray(data)) return null
  const msg = data as Record<string, unknown>
  if (msg.kind !== PLUGIN_BRIDGE_MESSAGE_KIND) return null
  if (msg.apiVersion !== PLUGIN_BRIDGE_API_VERSION) return null
  if (typeof msg.id !== 'string' || !msg.id || msg.id.length > 128) return null
  if (typeof msg.method !== 'string' || !isAllowedBridgeMethod(msg.method)) return null
  const params = msg.params
  if (params !== undefined && (typeof params !== 'object' || params === null || Array.isArray(params))) return null
  return {
    id: msg.id,
    method: msg.method,
    params: (params as Record<string, unknown> | undefined) ?? {},
  }
}

/**
 * Strictly validates an incoming postMessage from a sandboxed plugin iframe:
 * rejects mismatched `event.source`, mismatched `event.origin` (against exact `codync-plugin://<id>`),
 * wrong API version, or any method outside the `PLUGIN_BRIDGE_METHODS` allowlist.
 */
export function isBridgeEscapePayload(data: unknown): boolean {
  if (!data || typeof data !== 'object' || Array.isArray(data)) return false
  const msg = data as Record<string, unknown>
  return (
    msg.kind === PLUGIN_BRIDGE_MESSAGE_KIND &&
    msg.apiVersion === PLUGIN_BRIDGE_API_VERSION &&
    msg.type === 'ui:escape' &&
    msg.isComposing !== true
  )
}

export function validateBridgeEscapeMessage(
  event: { source: unknown; origin: string; data: unknown },
  expectedSource: unknown,
  expectedPluginOrigin: string,
): boolean {
  if (!expectedSource || event.source !== expectedSource) return false
  if (event.origin !== expectedPluginOrigin) return false
  return isBridgeEscapePayload(event.data)
}

export function validateBridgePostMessage(
  event: { source: unknown; origin: string; data: unknown },
  expectedSource: unknown,
  expectedPluginOrigin: string,
): ValidatedBridgeRequest | null {
  if (!expectedSource || event.source !== expectedSource) return null
  if (event.origin !== expectedPluginOrigin) return null
  return validateBridgePayload(event.data)
}

export interface ValidatedMcpAppsRequest {
  jsonrpc: '2.0'
  id: string | number | null
  method: McpAppsUiMethod
  params: Record<string, unknown>
}

const MCP_APPS_METHOD_SET = new Set<string>(MCP_APPS_UI_METHODS)

export function isMcpAppsUiMethod(method: string): method is McpAppsUiMethod {
  return MCP_APPS_METHOD_SET.has(method)
}

/** Validates MCP Apps JSON-RPC 2.0 `ui/*` requests (orthogonal to `codync/bridge/v1`). */
export function validateMcpAppsPayload(data: unknown): ValidatedMcpAppsRequest | null {
  if (!data || typeof data !== 'object' || Array.isArray(data)) return null
  const msg = data as Record<string, unknown>
  if (msg.jsonrpc !== '2.0') return null
  if (typeof msg.method !== 'string' || !isMcpAppsUiMethod(msg.method)) return null
  if (msg.id !== null && typeof msg.id !== 'string' && typeof msg.id !== 'number') return null
  const params = msg.params
  if (params !== undefined && (typeof params !== 'object' || params === null || Array.isArray(params))) return null
  return {
    jsonrpc: '2.0',
    id: (msg.id as string | number | null | undefined) ?? null,
    method: msg.method,
    params: (params as Record<string, unknown> | undefined) ?? {},
  }
}

export function validateMcpAppsPostMessage(
  event: { source: unknown; origin: string; data: unknown },
  expectedSource: unknown,
  expectedPluginOrigin: string,
): ValidatedMcpAppsRequest | null {
  if (!expectedSource || event.source !== expectedSource) return null
  if (event.origin !== expectedPluginOrigin) return null
  return validateMcpAppsPayload(event.data)
}

export function injectBridgeScriptTag(html: string, bundleHash: string): string {
  const src = `/${encodeURIComponent(bundleHash)}/${PLUGIN_BRIDGE_SDK_PATH}`
  if (html.includes(PLUGIN_BRIDGE_SDK_PATH)) return html
  const tag = `<script src="${src}"></script>`
  const headClose = /<\/head>/i
  if (headClose.test(html)) return html.replace(headClose, `  ${tag}\n</head>`)
  const bodyOpen = /<body\b[^>]*>/i
  if (bodyOpen.test(html)) return html.replace(bodyOpen, (m) => `${m}\n${tag}`)
  return `${tag}\n${html}`
}

/**
 * Generates the locked-down JS SDK (`window.codync`, `apiVersion: "codync/bridge/v1"`)
 * loaded inside the plugin sandbox iframe via `<script src="/<hash>/_codync/bridge.js">`.
 * Never receives any Bridge Token or Hub Bearer Token.
 */
export function generateBridgeSdkJs(pluginId: string, uiHash: string): string {
  const idLit = JSON.stringify(pluginId)
  const hashLit = JSON.stringify(uiHash)
  const verLit = JSON.stringify(PLUGIN_BRIDGE_API_VERSION)
  const kindLit = JSON.stringify(PLUGIN_BRIDGE_MESSAGE_KIND)
  return `(function () {
  'use strict';
  if (window.codync && window.codync.apiVersion === ${verLit}) return;

  var API_VERSION = ${verLit};
  var KIND = ${kindLit};
  var PLUGIN_ID = ${idLit};
  var UI_HASH = ${hashLit};
  var pending = new Map();
  var watchers = new Map();
  var workspaceWatchers = new Map();
  var seq = 0;
  var lastContextMenuGesture = null;
  var lastInteractionGesture = null;

  function captureTrustedGesture(slot, kind, ev) {
    // First fast-fail layer only; Main enforces the unforgeable Chromium input-event ledger.
    if (!ev || ev.isTrusted !== true) return;
    var hint = { kind: kind, trusted: true, capturedAt: Date.now() };
    if (slot === 'contextmenu') {
      lastContextMenuGesture = hint;
      lastInteractionGesture = hint;
    } else {
      lastInteractionGesture = hint;
    }
  }

  function takeTrustedGesture(kind) {
    var g = kind === 'contextmenu' ? lastContextMenuGesture : lastInteractionGesture;
    if (kind === 'contextmenu') lastContextMenuGesture = null;
    else lastInteractionGesture = null;
    if (!g || g.trusted !== true) return null;
    if (Date.now() - g.capturedAt > 2000) return null;
    return g;
  }

  function rejectUntrustedGesture(msg) {
    var err = new Error(msg);
    err.status = 403;
    return Promise.reject(err);
  }
  var parentOrigin = null;
  var bridgePort = null;
  var THEME_TOKEN = /^--[A-Za-z0-9-]+$/;

  // The desktop sends its resolved theme.css tokens (light or dark). Apply them to the plugin document so a
  // plugin workbench uses the same native colors, radii, type and spacing as the window around it.
  function applyTheme(theme) {
    if (!theme || typeof theme !== 'object') return false;
    var mode = theme.mode === 'dark' || theme.resolved === 'dark' ? 'dark' : 'light';
    var root = document.documentElement;
    root.setAttribute('data-theme', mode);
    root.style.colorScheme = mode;
    var tokens = theme.tokens;
    if (tokens && typeof tokens === 'object') {
      for (var name in tokens) {
        if (Object.prototype.hasOwnProperty.call(tokens, name) && THEME_TOKEN.test(name)) {
          root.style.setProperty(name, String(tokens[name]));
        }
      }
    }
    try {
      window.dispatchEvent(new CustomEvent('codync-theme', { detail: { mode: mode, tokens: tokens || {} } }));
    } catch (e) {
      // CustomEvent is available in every supported renderer; a plugin's own JS may still be older.
    }
    return true;
  }

  function safeTargetOrigin() {
    if (parentOrigin && /^https?:\\/\\//i.test(parentOrigin)) return parentOrigin;
    return null;
  }

  function dispatchMessage(payload) {
    if (bridgePort) {
      bridgePort.postMessage(payload);
      return true;
    }
    var targetOrigin = safeTargetOrigin();
    if (targetOrigin && window.parent) {
      window.parent.postMessage(payload, targetOrigin);
      return true;
    }
    return false;
  }

  var earlyQueue = [];
  function postToHost(payload) {
    if (!dispatchMessage(payload)) {
      earlyQueue.push(payload);
    }
  }

  function flushEarlyQueue() {
    while (earlyQueue.length > 0) {
      var next = earlyQueue[0];
      if (!dispatchMessage(next)) break;
      earlyQueue.shift();
    }
  }

  function handleIncoming(eventOrigin, source, data, ports) {
    if (!data || typeof data !== 'object') return;
    if (data.kind === KIND && data.type === 'init' && data.apiVersion === API_VERSION) {
      if (typeof data.parentOrigin === 'string' && data.parentOrigin !== '*' && data.parentOrigin !== 'null') {
        parentOrigin = data.parentOrigin;
      }
      if (ports && ports[0]) {
        bridgePort = ports[0];
        bridgePort.onmessage = function (ev) {
          handleIncoming(parentOrigin || 'file://', bridgePort, ev.data, null);
        };
        if (typeof bridgePort.start === 'function') bridgePort.start();
      }
      if (data.theme) applyTheme(data.theme);
      flushEarlyQueue();
      return;
    }
    if (data.kind !== KIND || data.apiVersion !== API_VERSION) return;
    if (typeof data.event === 'string') {
      if (data.event === 'theme') applyTheme(data.payload);
      if (data.event === 'settings:changed') {
        try {
          window.dispatchEvent(new CustomEvent('codync-settings', { detail: data.payload }));
        } catch (e) {}
      }
      if (data.event === 'workspace:changed' && data.payload && typeof data.payload.watchId === 'string') {
        var wsSet = workspaceWatchers.get(data.payload.watchId);
        if (wsSet) {
          wsSet.forEach(function (fn) {
            try { fn(data.payload); } catch (e) { console.error('[codync bridge] workspace watcher error', e); }
          });
        }
      }
      var set = watchers.get(data.event);
      if (set) {
        set.forEach(function (fn) {
          try { fn(data.payload); } catch (e) { console.error('[codync bridge] watcher error', e); }
        });
      }
      return;
    }
    if (typeof data.id === 'string' && pending.has(data.id)) {
      var entry = pending.get(data.id);
      pending.delete(data.id);
      if (data.ok) entry.resolve(data.result);
      else {
        var msg = (data.error && data.error.message) || 'Bridge call failed';
        var err = new Error(msg);
        if (data.error && typeof data.error.status === 'number') err.status = data.error.status;
        entry.reject(err);
      }
    }
  }

  window.addEventListener('contextmenu', function (ev) {
    captureTrustedGesture('contextmenu', 'contextmenu', ev);
  }, true);

  ['pointerup', 'click', 'keydown'].forEach(function (evName) {
    window.addEventListener(evName, function (ev) {
      captureTrustedGesture('interaction', evName, ev);
    }, true);
  });

  window.addEventListener('keydown', function (ev) {
    if (ev && ev.key === 'Escape' && !ev.isComposing) {
      postToHost({ kind: KIND, apiVersion: API_VERSION, type: 'ui:escape', isComposing: false });
    }
  });

  window.addEventListener('message', function (event) {
    if (event.source !== window.parent) return;
    if (parentOrigin && event.origin !== parentOrigin) return;
    handleIncoming(event.origin, event.source, event.data, event.ports);
  });

  function call(method, params) {
    return new Promise(function (resolve, reject) {
      var id = 'req_' + (++seq) + '_' + Math.random().toString(36).slice(2, 8);
      var timer = setTimeout(function () {
        if (pending.has(id)) {
          pending.delete(id);
          reject(new Error('Bridge request timed out: ' + method));
        }
      }, 20000);
      pending.set(id, {
        resolve: function (v) { clearTimeout(timer); resolve(v); },
        reject: function (e) { clearTimeout(timer); reject(e); }
      });
      postToHost({
        kind: KIND,
        apiVersion: API_VERSION,
        id: id,
        method: method,
        params: params || {}
      });
    });
  }

  var codyncApi = Object.freeze({
    apiVersion: API_VERSION,
    pluginId: PLUGIN_ID,
    uiHash: UI_HASH,
    host: Object.freeze({
      getBots: function () { return call('host.getBots', {}); },
      getRoutines: function (botId) { return call('host.getRoutines', botId ? { botId: botId } : {}); },
      getActiveContext: function () { return call('host.getActiveContext', {}); },
      get: function (resource, params) { return call('host.get', Object.assign({ resource: resource }, params || {})); },
      watch: function (topic, callback) {
        if (typeof callback !== 'function') throw new TypeError('watch callback must be a function');
        var set = watchers.get(topic);
        var first = !set;
        if (!set) {
          set = new Set();
          watchers.set(topic, set);
        }
        set.add(callback);
        if (first) void call('host.watch', { topic: topic }).catch(function () {});
        return function () {
          var cur = watchers.get(topic);
          if (!cur) return;
          cur.delete(callback);
          if (cur.size === 0) {
            watchers.delete(topic);
            void call('host.unwatch', { topic: topic }).catch(function () {});
          }
        };
      }
    }),
    workspaces: Object.freeze({
      list: function () { return call('workspaces.list', {}); }
    }),
    workspace: Object.freeze({
      listFiles: function (params) { return call('workspace.listFiles', params || {}); },
      readText: function (params) { return call('workspace.readText', params || {}); },
      readBinary: function (params) { return call('workspace.readBinary', params || {}); },
      writeText: function (params) { return call('workspace.writeText', params || {}); },
      stat: function (params) {
        var p = typeof params === 'string' ? { relativePath: params } : (params || {});
        return call('workspace.stat', p);
      },
      watch: function (paramsOrCallback, maybeCallback) {
        var params = typeof paramsOrCallback === 'function' ? {} : (paramsOrCallback || {});
        var callback = typeof paramsOrCallback === 'function' ? paramsOrCallback : maybeCallback;
        return call('workspace.watch', params).then(function (res) {
          if (typeof callback === 'function' && res && typeof res.watchId === 'string') {
            var watchId = res.watchId;
            var set = workspaceWatchers.get(watchId);
            if (!set) {
              set = new Set();
              workspaceWatchers.set(watchId, set);
            }
            set.add(callback);
            return function unwatch() {
              var cur = workspaceWatchers.get(watchId);
              if (cur) {
                cur.delete(callback);
                if (cur.size === 0) workspaceWatchers.delete(watchId);
              }
              return call('workspace.unwatch', { watchId: watchId });
            };
          }
          return res;
        });
      },
      unwatch: function (params) {
        var p = typeof params === 'string' ? { watchId: params } : (params || {});
        if (p && typeof p.watchId === 'string') workspaceWatchers.delete(p.watchId);
        return call('workspace.unwatch', p);
      }
    }),
    plugin: Object.freeze({
      call: function (method, params) {
        if (typeof method === 'object' && method !== null) return call('plugin.call', method);
        return call('plugin.call', { method: method, params: params || {} });
      }
    }),
    storage: Object.freeze({
      get: function (key) { return call('storage.get', { key: key }); },
      set: function (key, value) { return call('storage.set', { key: key, value: value }); },
      remove: function (key) { return call('storage.remove', { key: key }); },
      list: function () { return call('storage.list', {}); }
    }),
    ui: Object.freeze({
      getTheme: function () {
        return call('ui.getTheme', {}).then(function (theme) {
          applyTheme(theme);
          return theme;
        });
      },
      openBot: function (botId) { return call('ui.openBot', { botId: botId }); },
      draftMessage: function (params) { return call('ui.draftMessage', params || {}); },
      sendMessage: function (params) { return call('ui.sendMessage', params || {}); },
      openWorkspaceFile: function (params) { return call('ui.openWorkspaceFile', params || {}); },
      openLink: function (url) { return call('ui.openLink', { url: url }); },
      notify: function (messageOrOpts) {
        var params = typeof messageOrOpts === 'string' ? { message: messageOrOpts } : (messageOrOpts || {});
        return call('ui.notify', params);
      },
      getState: function () { return call('ui.getState', {}); },
      setState: function (state) { return call('ui.setState', { state: state }); },
      expandToPreview: function (params) { return call('ui.expandToPreview', params || {}); },
      openPreview: function (params) { return call('ui.openPreview', params || {}); },
      showContextMenu: function (items, point) {
        var gesture = takeTrustedGesture('contextmenu');
        if (!gesture) return rejectUntrustedGesture('Trusted contextmenu gesture required');
        return call('ui.showContextMenu', { items: items, point: point, gesture: gesture });
      },
      openSlot: function (params) { return call('ui.openSlot', params || {}); },
      closeSlot: function (params) { return call('ui.closeSlot', params || {}); }
    }),
    clipboard: Object.freeze({
      writeText: function (text) {
        var gesture = takeTrustedGesture('interaction');
        if (!gesture) return rejectUntrustedGesture('Trusted user activation required');
        var value = typeof text === 'object' && text !== null ? text.text : text;
        return call('clipboard.writeText', { text: value, gesture: gesture });
      },
      writeImage: function (pngBase64) {
        var gesture = takeTrustedGesture('interaction');
        if (!gesture) return rejectUntrustedGesture('Trusted user activation required');
        var value = typeof pngBase64 === 'object' && pngBase64 !== null ? pngBase64.pngBase64 : pngBase64;
        return call('clipboard.writeImage', { pngBase64: value, gesture: gesture });
      }
    }),
    chat: Object.freeze({
      getContext: function (params) { return call('chat.getContext', params || {}); },
      setDraft: function (params) { return call('chat.setDraft', params || {}); },
      searchMessages: function (params) {
        var p = typeof params === 'string' ? { query: params } : (params || {});
        return call('chat.searchMessages', p);
      },
      jumpToMessage: function (params) {
        var p = typeof params === 'string' ? { messageId: params } : (params || {});
        return call('chat.jumpToMessage', p);
      },
      annotations: Object.freeze({
        list: function (params) {
          var p = typeof params === 'string' ? { fileId: params } : (params || {});
          return call('chat.annotations.list', p);
        },
        save: function (params) { return call('chat.annotations.save', params || {}); },
        delete: function (params) { return call('chat.annotations.delete', params || {}); }
      })
    }),
    group: Object.freeze({
      getContext: function (params) { return call('group.getContext', params || {}); },
      listMembers: function (params) { return call('group.listMembers', params || {}); },
      listSharedFiles: function (params) { return call('group.listSharedFiles', params || {}); }
    }),
    attachment: Object.freeze({
      listRecent: function (params) { return call('attachment.listRecent', params || {}); },
      getHandle: function (params) { return call('attachment.getHandle', params || {}); },
      exportFile: function (params) { return call('attachment.exportFile', params || {}); }
    }),
    routines: Object.freeze({
      list: function (params) {
        var p = typeof params === 'string' ? { botId: params } : (params || {});
        return call('routines.list', p);
      },
      getLastRun: function (params) {
        var p = typeof params === 'string' ? { routineId: params } : (params || {});
        return call('routines.getLastRun', p);
      }
    }),
    settings: Object.freeze({
      get: function () { return call('settings.get', {}); },
      set: function (value) { return call('settings.set', { value: value }); }
    }),
    events: Object.freeze({
      on: function (topic, callback) { return codyncApi.host.watch(topic, callback); }
    })
  });

  Object.defineProperty(window, 'codync', {
    value: codyncApi,
    writable: false,
    configurable: false,
    enumerable: true
  });
})();
`
}
