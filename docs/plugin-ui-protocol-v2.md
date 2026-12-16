# Codync Plugin UI Protocol v2 (`codync/plugin/v2` · Wave 5 / v2.1)

Developer contract for Codync Desktop plugin UI. This document reflects the
shipping Desktop + Host behavior across Wave 4 (Slices 4-1 … 4-3b) and Wave 5
(Slices 5-5A & 5-5B / v2.1 extensions).

## Goals

- Keep MCP Apps (`ui/*`, 2026-01-26) as the conversation / tool-card UI standard.
- Extend Codync capabilities (`codync/bridge/v1` + v2 / v2.1 feature-detect)
  without a parallel private bridge.
- Mount **10 declarative host slots** (6 core Must-Have + 4 v2.1 slots) only for
  `apiVersion === "codync/plugin/v2"`.
- Never put plugin icons in `NavRail`. Never Base64 large files through
  `postMessage`. Never silently send chat messages from v2 plugins (`ui.sendMessage`
  always returns `403` for v2).
- Enforce strict per-conversation `boundBotId` isolation, Electron Main native
  Chromium gesture verification (`input-event` / `before-input-event` / `context-menu`,
  `<= 2000ms`, single-use `remaining = 1`, ignoring iframe-supplied `issuedAt`/`token`),
  payload caps, and regular-file export safety.
- Keep `codync/plugin/v1` and iOS (`apps/ios/`) unchanged.

## Manifest

```jsonc
{
  "id": "org.example.charts",
  "name": "Charts",
  "version": "1.0.0",
  "apiVersion": "codync/plugin/v2",
  "scopes": [
    "chat:context:read",
    "chat:draft:write",
    "chat:attachments:read",
    "chat:attachments:export",
    "chat:annotations:read",
    "chat:annotations:write",
    "group:read",
    "workspace:read",
    "routines:read",
    "ui:preview",
    "ui:context-menu",
    "clipboard:write"
  ],
  "activationEvents": ["onCommand:charts.open"],
  "ui": {
    "dir": "ui",
    "entry": "index.html",
    "slots": [
      "chat-right-panel",
      "attachment-viewer",
      "message-card",
      "group-details-tab",
      "floating-window",
      "fullscreen",
      "pip"
    ]
  },
  "slots": [
    { "slot": "chat-right-panel", "title": "Charts", "icon": "chart.bar", "entry": "panel.html" },
    { "slot": "attachment-viewer", "title": "CSV viewer", "entry": "viewer.html" },
    { "slot": "message-card", "title": "Chart card", "entry": "card.html" },
    { "slot": "floating-window", "title": "Charts Pad", "icon": "macwindow", "entry": "float.html" },
    { "slot": "fullscreen", "title": "Charts Studio", "entry": "studio.html" },
    { "slot": "pip", "title": "Mini Monitor", "entry": "pip.html" }
  ],
  "contributes": {
    "commands": [
      {
        "name": "charts",
        "description": "Open charts",
        "slotTarget": "chat-right-panel",
        "when": "chatKind != 'group'"
      },
      {
        "name": "charts-float",
        "description": "Open charts floating pad",
        "slotTarget": "floating-window"
      }
    ],
    "settings": {
      "type": "object",
      "required": ["theme"],
      "additionalProperties": false,
      "properties": {
        "theme": {
          "type": "string",
          "title": "Theme",
          "description": "Preferred chart palette",
          "enum": ["auto", "light", "dark"],
          "default": "auto"
        },
        "dense": { "type": "boolean", "title": "Dense layout", "default": false },
        "maxRows": {
          "type": "integer",
          "title": "Max rows",
          "description": "Row cap per chart query",
          "minimum": 1,
          "maximum": 5000,
          "default": 200
        }
      }
    },
    "attachmentEditors": [
      {
        "id": "csv",
        "title": "CSV",
        "extensions": ["csv", "tsv"],
        "mimeTypes": ["text/csv"],
        "priority": 10,
        "entry": "viewer.html"
      }
    ],
    "messageActions": [
      {
        "id": "chartize",
        "title": "Chart this",
        "when": "messageRole == 'agent' && chatKind != 'group'",
        "targetSlot": "chat-right-panel"
      }
    ],
    "groupDetailsTabs": [
      {
        "id": "kanban",
        "title": "Kanban",
        "icon": "square.grid.2x2",
        "entry": "kanban.html",
        "when": "chatKind == 'group'"
      }
    ],
    "floatingWindows": [
      {
        "id": "pad",
        "title": "Charts Pad",
        "entry": "float.html",
        "width": 440,
        "height": 380,
        "when": "chatKind != 'group'"
      }
    ]
  }
}
```

### Command & contribute field aliases

- `contributes.commands[]`:
  - `command` (alias `name`): slash command name without leading `/` (validated against built-ins).
  - `title`: optional human title (falls back to `command` if omitted; cannot be blank if provided).
  - `detail` (alias `description`): concise subtitle shown alongside the plugin name in `/`.
  - `slotTarget` (aliases `panel`, `slot`): `"chat-right-panel" | "floating-window" | "fullscreen" | "pip" | "draft" | "rpc"`. When set to a UI slot, executing `/` opens or activates that slot and delivers a `command:invoked` event with `{ command, args, botId, pluginId, slotTarget }`. When omitted or `"rpc"`, Desktop dispatches `plugin.call` (`method: "command/invoke"`, `{ command, args, botId }`) and only populates the draft if the plugin returns `{ draft }` (never auto-sending).
  - `when`: optional static predicate expression.
- `contributes.messageActions[]`:
  - `targetSlot`: `"chat-right-panel" | "floating-window" | "fullscreen" | "pip" | "mcp-ui"`.
- `contributes.groupDetailsTabs[]`:
  - `id`, `title`, `icon?`, `entry?`, `slot?` (`"group-details-tab"`), `when?`.
- `contributes.floatingWindows[]`:
  - `id?`, `title?`, `icon?`, `entry?`, `width?`, `height?`, `when?`.

### Compatibility

| `apiVersion` | Host slots (10 total) | Legacy `main-nav` | iOS |
| --- | --- | --- | --- |
| `codync/plugin/v1` | **Not mounted** | Allowed (unchanged) | Unchanged |
| `codync/plugin/v2` | Mounted when running / lazily activatable (`enabled` + UI bundle) | Not required | Unchanged |

Desktop helpers live in `apps/desktop/src/shared/plugin-slots.ts`.

## Bridge surface

### Transport

- iframe origin: `codync-plugin://<pluginId>`
- `MessageChannel` / `postMessage` with strict `event.origin` + `event.source` checks
- Bridge tokens exist **only** in Electron Main (`apps/desktop/src/main/plugins.ts`) — never exposed to Renderer or iframe JS.
- CSP (`PLUGIN_FRAME_CSP`): `connect-src 'self'`; `script-src 'self' 'wasm-unsafe-eval'`;
  `worker-src 'self' blob:`; `object-src 'none'`

### MCP Apps (`ui/*`)

Supported JSON-RPC methods:

| Method | Host behavior |
| --- | --- |
| `ui/initialize` | Negotiate protocol (`2026-01-26`); push theme tokens |
| `ui/call-tool` | Forward tool call through host (tool cards) |
| `ui/message` | **Draft + focus only** (`chat:draft:write`) — never auto-send |
| `ui/open-link` | `https:` / `http:` / `mailto:` only |
| `ui/update-model-context` | Update model context snapshot |
| `ui/size-change` | Resize slot chrome |

### Codync capabilities (`codync.*` — v2 Base + 13 v2.1 APIs)

#### Base v2 Capabilities

| Capability | Scope | Notes |
| --- | --- | --- |
| `chat.getContext` | `chat:context:read` | Bound `botId` only; sanitized messages (excludes side/removed/thought) |
| `chat.setDraft` | `chat:draft:write` | Bound `botId` only; never sends |
| `attachment.listRecent` | `chat:attachments:read` | Uploads + shared files for bound `botId` |
| `attachment.getHandle` | `chat:attachments:read` | Returns short-lived streaming URL — **no Base64** |
| `settings.get` / `settings.set` | `plugin:storage:read` / `write` | Reserved `_settings` KV namespace (schema-validated on `set`) |
| `ui.getState` / `ui.setState` | — | ≤ 64 KiB per plugin slot key (`MAX_UI_STATE_BYTES`) |
| `events.on` | matching scope | `bots`, `plugins`, `theme`, `theme:changed`, `conversation:changed`, `attachment:selected`, `settings:changed`, `command:invoked`, `workspace:changed` |
| `ui.sendMessage` | — | **403 for v2** (hard-blocked) |
| `ui.draftMessage` | `chat:draft:write` | Scope enforced (v1 + v2) |

#### Wave 5 · v2.1 Capabilities (13 APIs)

| # | API | Scope | Quotas / Security / Behavior |
| --- | --- | --- | --- |
| 1 | `codync.ui.expandToPreview(params)` | `ui:preview` | Resolves `ui://<pluginId>/...` or `entry` (≤ same plugin); optionally persists `state` (≤ 64 KiB); opens target entry inside `RightWorkbenchPane`. |
| 2 | `codync.ui.openPreview(params)` | `ui:preview` + (`chat:attachments:read` or `workspace:read`) | Opens attachment (`attachmentId`/`sharedFileId`) or workspace file (`path`) inside native `PreviewPanel` with optional anchor (`line`, `sheet`, `row`, `column`, `page`). Rejects directories (`400`) and non-existent paths (`404`). |
| 3 | `codync.ui.showContextMenu(items, point?)` | `ui:context-menu` | Requires unforgeable Main native Chromium `contextmenu` gesture recorded on `webContents.id` via `input-event` / `before-input-event` / `context-menu` (TTL `<= 2000ms`, single-use `remaining = 1`; Main ignores iframe `issuedAt`/`token`, with `event.isTrusted` as first-line fast-fail). Total items `<= 32` across all levels, submenu depth `<= 2`, types `normal \| separator \| checkbox`, labels stripped of control chars (`1..120` chars). Optional iframe-relative `point { x, y }` translated by `getBoundingClientRect()`. Returns `{ clicked: true, itemId }` or `{ clicked: false, cancelled: true }`. Never exposes Electron `Menu` objects. |
| 4 | `codync.ui.openSlot(params)` / `codync.ui.closeSlot(params)` | Declared slot in manifest | `openSlot({ slot, entry?, resourceUri?, title?, width?, height?, state?, toolContext? })` opens `'floating-window' \| 'fullscreen' \| 'pip' \| 'chat-right-panel'` (`403` if slot not declared in manifest); `closeSlot({ slot? })` closes matching slot(s). |
| 5 | `codync.clipboard.writeText(text)` | `clipboard:write` | Requires unforgeable Main native Chromium `activation` gesture recorded on `webContents.id` via `input-event` / `before-input-event` / `context-menu` (TTL `<= 2000ms`, single-use `remaining = 1`; Main ignores iframe `issuedAt`/`token`, with `event.isTrusted` fast-fail). UTF-8 string `<= 256 KiB` (`413` if exceeded). |
| 6 | `codync.clipboard.writeImage(pngBase64)` | `clipboard:write` | Requires unforgeable Main native Chromium `activation` gesture recorded on `webContents.id` via `input-event` / `before-input-event` / `context-menu` (TTL `<= 2000ms`, single-use `remaining = 1`; Main ignores iframe `issuedAt`/`token`, with `event.isTrusted` fast-fail). Accepts raw base64 or `data:image/png;base64,`; decoded `<= 4 MiB` (`413`); validates 8-byte PNG magic (`89 50 4E 47 0D 0A 1A 0A`), non-empty `nativeImage`, dimensions `<= 16384`. |
| 7 | `codync.chat.searchMessages(params)` | `chat:context:read` | Searches bound conversation (`query`, `limit`, `beforeTs`, `afterTs`). Excludes `side`, `removed`, system, and non-matching bots. |
| 8 | `codync.chat.jumpToMessage(params)` | `chat:context:read` | Verifies `messageId` belongs to bound `botId` (`403`/`404` otherwise), then scrolls transcript (loading older pages as needed). |
| 9 | `codync.chat.annotations.{list,save,delete}` | `chat:annotations:read` / `write` | Conversation-scoped PDF/preview annotation persistence keyed by `(botId, fileId)`. |
| 10 | `codync.group.{getContext,listMembers,listSharedFiles}` | `group:read` (+ `chat:attachments:read` for shared files) | Group metadata, member list (without bot secrets/envs), and shared files restricted to bound group conversation. |
| 11 | `codync.workspace.{stat,watch,unwatch}` | `workspace:read` | Host workspace metadata & filtered fs watcher (`debounceMs >= 250`, hard cap `<= 4` watchers per plugin returning `409` on overflow). Blocks path traversal & secrets/`.git`. SSE `plugins.workspaceChanged` events are delivered **only** to active frames matching strict `boundBotId` AND `watchId ∈ watchIdsRef`. Unmount / reload / eviction automatically unwatches all active `watchId`s. |
| 12 | `codync.attachment.exportFile(params)` | `chat:attachments:export` (+ `chat:attachments:read` when `handleUrl`) | `params: { filename?, handleUrl?, bytesBase64? }`. Sanitizes filename (strips directory traversal, control chars, unsafe chars, Windows reserved device names, `<= 180` chars preserving extension). Shows OS native Save dialog (`dialog.showSaveDialog`). Streams `handleUrl` via host `attachment.readChunk` (`<= 32 MiB`) or decodes `bytesBase64` (`<= 16 MiB`, `413` if exceeded). Refuses overwriting symlinks (`lstat` + `O_NOFOLLOW`). Returns `{ saved: true, filename, bytes }` or `{ saved: false, cancelled: true }`. |
| 13 | `codync.routines.{list,getLastRun}` | `routines:read` | `routines.list({ botId? })` enforces token `boundBotId` (`403` on cross-bot query), excludes deleted routines and `webhookKey`. `routines.getLastRun({ routineId })` enforces ownership (`403` cross-bot, `404` missing/deleted) and returns `{ run: { runId, routineId, botId, status, createdAt, startedAt, finishedAt, attempt, detail } \| null }` — excludes raw `event`, `deliveryId`, `webhookKey`, redacts Bearer/API tokens, strips control chars, and truncates `detail` to `<= 1024` chars. |

### Exact v2.1 Parameter & Return Shapes

```ts
// 1. Context menu (ui:context-menu)
codync.ui.showContextMenu(
  items: Array<
    | { type?: 'normal' | 'checkbox'; id: string; label: string; enabled?: boolean; checked?: boolean; submenu?: ... }
    | { type: 'separator'; id?: string }
  >,
  point?: { x: number; y: number }
): Promise<{ clicked: boolean; itemId?: string; cancelled?: boolean }>

// 2. Clipboard (clipboard:write)
codync.clipboard.writeText(text: string): Promise<{ ok: boolean }>
codync.clipboard.writeImage(pngBase64: string): Promise<{ ok: boolean }>

// 3. Attachment export (chat:attachments:export [+ chat:attachments:read for handleUrl])
codync.attachment.exportFile(params: {
  filename?: string
  handleUrl?: string   // must be codync-plugin://<thisPluginId>/_codync/attachment/<token>
  bytesBase64?: string // <= 16 MiB decoded
}): Promise<{ saved: boolean; cancelled?: boolean; filename?: string; bytes?: number }>

// 4. Routines (routines:read)
codync.routines.list(params?: { botId?: string } | string): Promise<{ routines: RoutinePublic[] }>
codync.routines.getLastRun(params: { routineId: string } | string): Promise<{
  run: {
    runId: string
    routineId: string
    botId: string
    status: string
    createdAt: number
    startedAt: number | null
    finishedAt: number | null
    attempt: number
    detail: string | null
  } | null
}>

// 5. Slots (declared in manifest)
codync.ui.openSlot(params: {
  slot: 'floating-window' | 'fullscreen' | 'pip' | 'chat-right-panel'
  entry?: string
  resourceUri?: string
  title?: string
  width?: number
  height?: number
  state?: unknown
  toolContext?: unknown
}): Promise<{ ok: boolean; slot: string; entry: string }>

codync.ui.closeSlot(params?: {
  slot?: 'floating-window' | 'fullscreen' | 'pip' | 'chat-right-panel'
}): Promise<{ ok: boolean }>
```

### Host Settings RPC (Host-native form, no iframe)

Desktop Settings renders `contributes.settings` natively without mounting an iframe and
calls local-only Host RPC methods directly:

- `pluginGetSettings({ pluginId })` → reads reserved `_settings` KV entry and returns `{ pluginId, value, schema }`.
- `pluginSetSettings({ pluginId, value })` → validates `value` against `contributes.settings` JSON Schema (`boolean`, `string`, `number`, `integer`, `enum`, `minimum`/`maximum`, `minLength`/`maxLength`, `required`, `additionalProperties`), persists in reserved `_settings`, and emits `settings:changed` to active plugin iframes.
- Direct plugin KV calls (`storage.set` / `storage.remove` on `_settings`) remain forbidden.

### Attachment streaming URL

```
codync-plugin://<pluginId>/_codync/attachment/<ephemeralToken>
```

- Issued by Main (`attachment.issueHandle` / `attachment.getHandle`)
- Response headers forced to `application/octet-stream` + `Content-Disposition: attachment`
  + `X-Content-Type-Options: nosniff` + `Content-Security-Policy: default-src 'none'; sandbox`
- Frame navigation to any `/_codync/*` path is blocked (pathname is
  percent-decoded + lowercased before the check)
- Body streamed via host `attachment.readChunk` (384 KiB chunks, 32 MiB cap); offsets
  advance only from decoded `byteLength`

Also served: `codync-plugin://<pluginId>/_codync/base.css` (theme-aligned base styles).

## Slots & Quotas

### All Supported v2 Slots (10 slots)

| Slot / contribute | Desktop surface | Notes |
| --- | --- | --- |
| `message-card` | `ChatRows` (+ tool `_meta.ui.resourceUri`) | Collapsible; unmount when folded; LRU ≤ 4 |
| `message-actions` | Message context menu | Static `when` filter; opens slots (`chat-right-panel`, `floating-window`, `fullscreen`, `pip`) or drafts |
| `attachment-viewer` | `Attachments` / `FileDownloadCard` → `RightWorkbenchPane` | Arbitrator + switcher + 5s fallback |
| `chat-right-panel` | `PanelBarButtons` + `RightWorkbenchPane` | Hide destroys iframe; includes pop-out buttons if plugin declares `floating-window`/`fullscreen` |
| `commands` | `/` in Composer | Native grouped list; supports `slotTarget` routing + never overrides built-ins |
| `settings` | `PluginsSettingsView` | Host-native JSON Schema form → `pluginGetSettings` / `pluginSetSettings` + `settings:changed` |
| `group-details-tab` | `DetailsPanel` (Group conversations) | Filtered by `when` expression; mounts `PluginSlotFrame` inside group details |
| `floating-window` | `PluginFloatingHost` (`ChatView`) | Draggable titlebar, corner resize, viewport-clamped (`floating-window` geom) |
| `pip` | `PluginFloatingHost` (`ChatView`) | Compact Picture-in-Picture window (`min 260x180`, default `320x220`) |
| `fullscreen` | `PluginFullscreenOverlay` (`ChatView`) | Full-viewport modal overlay with top bar and close control |

### Quotas & Window Management

- **Global active iframe pool**: `MAX_ACTIVE_FRAMES = 4` (LRU eviction via `pluginFramePool`).
- **Floating + PiP shared quota**: `MAX_FLOATING_AND_PIP_WINDOWS = 2` (`floating-window + pip <= 2`; opening a 3rd evicts the oldest window FIFO and unmounts its iframe).
- **Fullscreen quota**: `MAX_FULLSCREEN_OVERLAYS = 1` (opening a fullscreen overlay replaces any previous fullscreen slot).
- **Drag & Resize (`floating-window` / `pip`)**:
  - Top titlebar blank area uses pointer capture without `data-no-drag`; interactive controls (`button`, `[data-no-drag]`) are ignored by `startsWindowGesture('move', target)`.
  - Bottom-right resize handle initiates `'resize'` via `startsWindowGesture('resize', target)`.
  - Active pointer gestures add `.is-gesturing` on `.plugin-floating-window`, setting `pointer-events: none` on `.plugin-floating-body` so the `<iframe>` cannot swallow pointer move/up events.
- **`Esc` Contract**:
  - IME safety: `!event.isComposing` checked on both host `keydown` and iframe `bridge.js` `keydown` (`ui:escape` postMessage).
  - Priority order: active `PluginFullscreenOverlay` intercepts `Esc` first (`escapeDisabled={fullscreenSlot !== null}` on `PluginFloatingHost`); when no fullscreen overlay is open, `Esc` closes the topmost `floating-window` / `pip` slot and unmounts its iframe.
- Hidden slots destroy the iframe DOM; `ui.getState` / `ui.setState` restore ≤ 64 KiB.
- Chat slots bind `boundBotId`; mismatched `botId` → `403`.

### Attachment viewer arbitration

1. User preference (`localStorage` key `codync.attachmentViewer.<ext>`)
2. Highest `priority` among matching v2 editors (tie → `pluginId` localeCompare)
3. Built-in `PreviewPanel`
4. Download

Matching: file extension and/or MIME; empty filters match all. Load timeout:
`ATTACHMENT_VIEWER_LOAD_TIMEOUT_MS` (5000). Crash / timeout → one-click native
preview or download.

### Static `when` evaluator

Deterministic recursive-descent parser (no `eval`, no `new Function`) on both Host
manifest validation and Desktop `evaluateWhen(expr, ctx)`:

- Context keys: `chatKind`, `conversation.isGroup`, `messageRole` / `message.role`,
  `hasSelection` / `selection.nonEmpty`, `message.hasAttachments`,
  `fileExt` / `attachment.ext`, `attachment.mime`, `botId`, `platform`
- Operators: `==` `!=` `&&` `||` `!` `(` `)`
- Literals: quoted strings, numbers, `true` / `false`
- Depth limit `MAX_WHEN_DEPTH = 32`, length limit `MAX_WHEN_LENGTH = 512`; fails closed.

## Anti-goals

- Plugin icons / entries in `NavRail`
- Parallel private UI bridge replacing MCP Apps
- Silent auto-send from v2 plugins
- Large Base64 payloads over `postMessage`
- Retaining many hidden iframes or cross-conversation SSE/state leaks

## Minimal runnable examples

### 1. Exporting an edited file safely with context menu & clipboard

```js
// Inside a v2 plugin iframe (requires ui:context-menu, clipboard:write, chat:attachments:export)
button.addEventListener('click', async () => {
  const pngBase64 = canvas.toDataURL('image/png')
  await window.codync.clipboard.writeImage(pngBase64)
  await window.codync.attachment.exportFile({
    filename: 'chart-export.png',
    bytesBase64: pngBase64.replace(/^data:image\/png;base64,/, ''),
  })
})

canvas.addEventListener('contextmenu', async (ev) => {
  ev.preventDefault()
  const pick = await window.codync.ui.showContextMenu(
    [
      { id: 'copy', label: 'Copy Image' },
      { id: 'pop', label: 'Pop Out Window' },
      { type: 'separator' },
      { id: 'full', label: 'Fullscreen' },
    ],
    { x: ev.clientX, y: ev.clientY },
  )
  if (pick.clicked && pick.itemId === 'pop') {
    await window.codync.ui.openSlot({ slot: 'floating-window', title: 'Chart Pad' })
  } else if (pick.clicked && pick.itemId === 'full') {
    await window.codync.ui.openSlot({ slot: 'fullscreen', title: 'Chart Studio' })
  }
})
```

### 2. Reading bot routines & watching workspace files

```js
const { routines } = await window.codync.routines.list()
if (routines[0]) {
  const { run } = await window.codync.routines.getLastRun({ routineId: routines[0].id })
  console.log(run?.status, run?.detail)
}

const unwatch = await window.codync.workspace.watch({ debounceMs: 500 }, (ev) => {
  console.log('changed files:', ev.events)
})
```

## Source map

| Concern | Path |
| --- | --- |
| Slot parsing / when / arbitrator | `apps/desktop/src/shared/plugin-slots.ts` |
| Bridge + CSP + SDK + Escape validation | `apps/desktop/src/shared/plugin-bridge.ts` |
| v2.1 gesture gate, menu, clipboard & export sanitizers | `apps/desktop/src/shared/plugin-v21.ts` |
| Attachment proxy / navigation | `apps/desktop/src/shared/plugin-attachment.ts`, `apps/desktop/src/main/plugins.ts` |
| Slot iframe host, sandbox view & LRU | `apps/desktop/src/renderer/views/PluginSlotFrame.tsx`, `apps/desktop/src/renderer/views/PluginSandboxView.tsx`, `apps/desktop/src/renderer/views/plugin-sandbox.ts` |
| Floating / PiP / Fullscreen slots & quotas | `apps/desktop/src/renderer/views/chat/plugin-floating-state.ts`, `apps/desktop/src/renderer/views/chat/PluginFloatingHost.tsx`, `apps/desktop/src/renderer/views/chat/PluginFullscreenOverlay.tsx`, `apps/desktop/src/renderer/views/chat/plugin-floating.css` |
| Chat `message-card` / `message-actions` | `apps/desktop/src/renderer/views/chat/ChatRows.tsx` |
| Chat `attachment-viewer` / `chat-right-panel` | `apps/desktop/src/renderer/views/chat/Attachments.tsx`, `apps/desktop/src/renderer/views/chat/FileDownloadCard.tsx`, `apps/desktop/src/renderer/views/chat/PluginWorkbenchPanel.tsx`, `apps/desktop/src/renderer/views/chat/RightWorkbenchPane.tsx`, `apps/desktop/src/renderer/views/chat/ChatView.tsx` |
| Composer `commands` (`/`) | `apps/desktop/src/renderer/views/chat/slash-commands.ts`, `apps/desktop/src/renderer/views/chat/ComposerMenu.tsx`, `apps/desktop/src/renderer/views/chat/Composer.tsx` |
| Host-native `settings` form | `apps/desktop/src/renderer/views/settings/plugin-settings-form.ts`, `apps/desktop/src/renderer/views/settings/PluginSettingsForm.tsx`, `apps/desktop/src/renderer/views/settings/PluginsSettingsView.tsx` |
| Host kernel (manifest, bridge, routines, chunks) | `host/src/plugins/manifest.rs`, `host/src/plugins/bridge.rs`, `host/src/plugins/mod.rs`, `host/src/routines/mod.rs`, `host/src/api/plugins.rs`, `host/src/api/devices.rs` |
