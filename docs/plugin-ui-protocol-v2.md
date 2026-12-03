# Codync Plugin UI Protocol v2 (`codync/plugin/v2`)

Developer contract for Codync Desktop plugin UI. This document matches the
shipping Desktop + Host behavior on the Wave 4 branch (Slices 4-1 … 4-3b).

## Goals

- Keep MCP Apps (`ui/*`, 2026-01-26) as the conversation / tool-card UI standard.
- Extend Codync capabilities (`codync/bridge/v1` + v2 feature-detect) without a
  parallel private bridge.
- Mount **six Must-Have host slots** only for `apiVersion === "codync/plugin/v2"`.
- Never put plugin icons in `NavRail`. Never Base64 large files through
  `postMessage`. Never silently send chat messages from v2 plugins.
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
    "chat:attachments:read"
  ],
  "activationEvents": ["onCommand:charts.open"],
  "ui": {
    "dir": "ui",
    "entry": "index.html",
    "slots": ["chat-right-panel", "attachment-viewer", "message-card"]
  },
  "slots": [
    { "slot": "chat-right-panel", "title": "Charts", "icon": "chart.bar", "entry": "panel.html" },
    { "slot": "attachment-viewer", "title": "CSV viewer", "entry": "viewer.html" },
    { "slot": "message-card", "title": "Chart card", "entry": "card.html" }
  ],
  "contributes": {
    "commands": [
      {
        "name": "charts",
        "description": "Open charts",
        "panel": "chat-right-panel",
        "when": "chatKind != 'group'"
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
    ]
  }
}
```

### Command & contribute field aliases

- `contributes.commands[]`:
  - `command` (alias `name`): slash command name without leading `/` (validated against built-ins).
  - `title`: optional human title (falls back to `command` if omitted; cannot be blank if provided).
  - `detail` (alias `description`): concise subtitle shown alongside the plugin name in `/`.
  - `slotTarget` (aliases `panel`, `slot`): e.g. `"chat-right-panel"`; when set, executing `/` opens or activates that slot and delivers a `command:invoked` event with `{ command, args, botId, pluginId, slotTarget }`. When omitted, Desktop dispatches `plugin.call` (`method: "command/invoke"`, `{ command, args, botId }`) and only populates the draft if the plugin returns `{ draft }` (never auto-sending).
  - `when`: optional static predicate expression.

### Compatibility

| `apiVersion` | Host slots (6 Must-Have) | Legacy `main-nav` | iOS |
| --- | --- | --- | --- |
| `codync/plugin/v1` | **Not mounted** | Allowed (unchanged) | Unchanged |
| `codync/plugin/v2` | Mounted when running / lazily activatable (`enabled` + UI bundle) | Not required | Unchanged |

Desktop helpers live in `apps/desktop/src/shared/plugin-slots.ts`.

## Bridge surface

### Transport

- iframe origin: `codync-plugin://<pluginId>`
- `MessageChannel` / `postMessage` with `event.origin` + `event.source` checks
- CSP (`PLUGIN_FRAME_CSP`): `connect-src 'self'`; `script-src 'self' 'wasm-unsafe-eval'`;
  `worker-src 'self' blob:`; `object-src 'none'`

### MCP Apps (`ui/*`)

Supported JSON-RPC methods:

| Method | Host behavior |
| --- | --- |
| `ui/initialize` | Negotiate protocol; push theme tokens |
| `ui/call-tool` | Forward tool call through host |
| `ui/message` | **Draft + focus only** — never auto-send |
| `ui/open-link` | `https:` / `http:` / `mailto:` only |
| `ui/update-model-context` | Update model context snapshot |
| `ui/size-change` | Resize slot chrome |

### Codync capabilities (`codync.*` / bridge v1+v2)

| Capability | Scope | Notes |
| --- | --- | --- |
| `chat.getContext` | `chat:context:read` | Sanitized; no raw/thought/paths |
| `chat.setDraft` | `chat:draft:write` | Bound `botId` only |
| `attachment.listRecent` | `chat:attachments:read` | Uploads + shared files |
| `attachment.getHandle` | `chat:attachments:read` | Returns short-lived URL — **no Base64** |
| `settings.get` / `settings.set` | `plugin:storage:read` / `write` | Plugin-side read/write to reserved `_settings` KV namespace (schema-validated on `set`) |
| `ui.getState` / `ui.setState` | — | ≤ 64 KiB per plugin slot key |
| `events.on` | matching scope | `bots`, `theme`, `theme:changed`, `conversation:changed`, `attachment:selected`, `settings:changed`, `command:invoked` |
| `ui.sendMessage` | — | **403 for v2** |
| `ui.draftMessage` | `chat:draft:write` | Scope enforced (v1 + v2) |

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

## Must-Have slots

| Slot / contribute | Desktop surface | Notes |
| --- | --- | --- |
| `message-card` | `ChatRows` (+ tool `_meta.ui.resourceUri`) | Collapsible; unmount when folded; LRU ≤ 4 |
| `message-actions` | Message context menu | Static `when` filter; actions open slots or write draft |
| `attachment-viewer` | `Attachments` / `FileDownloadCard` → `RightWorkbenchPane` | Arbitrator + switcher + 5s fallback |
| `chat-right-panel` | `PanelBarButtons` + `RightWorkbenchPane` | Hide destroys iframe |
| `commands` | `/` in Composer | Native grouped list; displays name, description, plugin source; never overrides built-ins |
| `settings` | `PluginsSettingsView` | Host-native JSON Schema form → `pluginGetSettings` / `pluginSetSettings` + `settings:changed` |

### Attachment viewer arbitration

1. User preference (`localStorage` key `codync.attachmentViewer.<ext>`)
2. Highest `priority` among matching v2 editors (tie → `pluginId` localeCompare)
3. Built-in `PreviewPanel`
4. Download

Matching: file extension and/or MIME; empty filters match all. Load timeout:
`ATTACHMENT_VIEWER_LOAD_TIMEOUT_MS` (5000). Crash / timeout → one-click native
preview or download. Shared-file cards keep a `↓` download control with
`stopPropagation`. Both message attachments (`Attachments.tsx`) and shared-file
cards (`FileDownloadCard.tsx`) open preview when either built-in preview OR a v2
plugin `attachmentEditors` entry matches.

### Static `when` evaluator

Both Host manifest validation and Desktop `evaluateWhen(expr, ctx)` use a
deterministic recursive-descent parser (no `eval`, no `new Function`) supporting:

- Allowed context identifiers:
  - `chatKind` (`'single'` | `'group'`)
  - `conversation.isGroup` (boolean)
  - `messageRole` / `message.role` (`'user'` | `'agent'`)
  - `hasSelection` / `selection.nonEmpty` (boolean)
  - `message.hasAttachments` (boolean)
  - `fileExt` / `attachment.ext` (lowercase extension)
  - `attachment.mime` (MIME type)
  - `botId`, `platform`
- Operators: `==` `!=` `&&` `||` `!` and parentheses `(` `)`
- Literals: quoted strings, numbers, `true` / `false`

Empty expression → `true`; malformed or unknown identifier → rejected at manifest
validation time on Host and evaluates to `false` on Desktop.

### Lifecycle

- Global active iframe hard cap: `MAX_ACTIVE_FRAMES = 4` (LRU eviction)
- Hidden slots destroy the iframe DOM; `ui.getState` / `ui.setState` restore ≤ 64 KiB
- Chat slots bind `boundBotId`; mismatched `botId` → `403`

## Reserved (not Must-Have)

Schema may declare `group-details-tab`, `floating-window`, `fullscreen`, `pip`,
`input.dock`. Desktop does not mount them in Slice 4-3.

## Anti-goals

- Plugin icons / entries in `NavRail`
- Parallel private UI bridge replacing MCP Apps
- Silent auto-send from v2 plugins
- Large Base64 payloads over `postMessage`
- Retaining many hidden iframes

## Minimal runnable sketch

1. Ship a v2 manifest with `chat-right-panel` + `commands` + `settings`.
2. Place `ui/index.html` (and optional `panel.html`) under the plugin `ui/` directory.
3. In the page, load `_codync/base.css`, listen for MCP Apps `ui/initialize`,
   feature-detect `codync.chat.setDraft`, and subscribe to `settings:changed` /
   `command:invoked`.
4. Enable the plugin on the host; configure options natively in Settings → Plugins;
   open Desktop → conversation → right-panel button or type `/<command>` in Composer.
5. For attachments, declare `attachmentEditors` with `chat:attachments:read`,
   then `codync.attachment.getHandle` + `fetch(handle.url)`.

## Source map

| Concern | Path |
| --- | --- |
| Slot parsing / when / arbitrator | `apps/desktop/src/shared/plugin-slots.ts` |
| Bridge + CSP + SDK | `apps/desktop/src/shared/plugin-bridge.ts` |
| Attachment proxy / navigation | `apps/desktop/src/shared/plugin-attachment.ts`, `apps/desktop/src/main/plugins.ts` |
| Slot iframe host & LRU | `apps/desktop/src/renderer/views/PluginSlotFrame.tsx`, `apps/desktop/src/renderer/views/plugin-sandbox.ts` |
| Chat `message-card` / `message-actions` | `apps/desktop/src/renderer/views/chat/ChatRows.tsx` |
| Chat `attachment-viewer` / `chat-right-panel` | `apps/desktop/src/renderer/views/chat/Attachments.tsx`, `FileDownloadCard.tsx`, `PluginWorkbenchPanel.tsx`, `RightWorkbenchPane.tsx` |
| Composer `commands` (`/`) | `apps/desktop/src/renderer/views/chat/slash-commands.ts`, `ComposerMenu.tsx`, `Composer.tsx`, `ChatView.tsx` |
| Host-native `settings` form | `apps/desktop/src/renderer/views/settings/plugin-settings-form.ts`, `PluginSettingsForm.tsx`, `PluginsSettingsView.tsx` |
| Host kernel (manifest, chunks, settings RPC) | `host/src/plugins/manifest.rs`, `host/src/plugins/mod.rs`, `host/src/api/plugins.rs`, `host/src/api/devices.rs` |
