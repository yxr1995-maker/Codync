# Plugin UI Protocol v2 (`codync/plugin/v2`)

Developer contract for Codync Desktop plugin UI. This document matches the
shipping Desktop + Host behavior on the Wave 4 branch (Slices 4-1 … 4-3).

## Goals

- Keep MCP Apps (`ui/*`, 2026-01-26) as the conversation / tool-card UI standard.
- Extend Codync capabilities (`codync/bridge/v1` + v2 feature-detect) without a
  parallel private bridge.
- Mount **six Must-Have host slots** only for `apiVersion === "codync/plugin/v2"`.
- Never put plugin icons in `NavRail`. Never Base64 large files through
  `postMessage`. Never silently send chat messages from v2 plugins.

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
      { "command": "charts.open", "title": "Open charts", "slotTarget": "chat-right-panel" }
    ],
    "settings": {
      "type": "object",
      "required": ["theme"],
      "properties": {
        "theme": { "type": "string", "enum": ["auto", "light", "dark"], "default": "auto" },
        "dense": { "type": "boolean", "default": false },
        "maxRows": { "type": "integer", "minimum": 1, "maximum": 5000, "default": 200 }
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
        "when": "messageRole == 'assistant' && chatKind != 'group'",
        "targetSlot": "chat-right-panel"
      }
    ]
  }
}
```

### Compatibility

| `apiVersion` | Host slots (6 Must-Have) | Legacy `main-nav` |
| --- | --- | --- |
| `codync/plugin/v1` | **Not mounted** | Allowed (unchanged) |
| `codync/plugin/v2` | Mounted when running / lazily activatable (`enabled` + UI bundle) | Not required |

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
| `ui.getState` / `ui.setState` | — | ≤ 64 KiB per plugin slot key |
| `events.on` | matching scope | `conversation:changed`, `attachment:selected`, `theme:changed` |
| `ui.sendMessage` | — | **403 for v2** |
| `ui.draftMessage` | `chat:draft:write` | Scope enforced (v1 + v2) |

### Attachment streaming URL

```
codync-plugin://<pluginId>/_codync/attachment/<ephemeralToken>
```

- Issued by Main (`attachment.issueHandle` / `attachment.getHandle`)
- Response headers forced to `application/octet-stream` + `Content-Disposition: attachment`
  + `X-Content-Type-Options: nosniff` + `Content-Security-Policy: default-src 'none'; sandbox`
- Frame navigation to any `/_codync/*` path is blocked (pathname is
  percent-decoded + lowercased before the check)
- Body streamed via host `attachment.readChunk` (384 KiB, 32 MiB cap); offsets
  advance only from decoded `byteLength`

Also served: `codync-plugin://<pluginId>/_codync/base.css` (theme-aligned base styles).

## Must-Have slots

| Slot / contribute | Desktop surface | Notes |
| --- | --- | --- |
| `message-card` | `ChatRows` (+ tool `_meta.ui.resourceUri`) | Collapsible; unmount when folded; LRU ≤ 4 |
| `message-actions` | Message context menu | Static `when` filter; actions open slots or write draft |
| `attachment-viewer` | `Attachments` / `FileDownloadCard` → `RightWorkbenchPane` | Arbitrator + switcher + 5s fallback |
| `chat-right-panel` | `PanelBarButtons` + `RightWorkbenchPane` | Hide destroys iframe |
| `commands` | `/` in Composer | Native list; never overrides built-ins |
| `settings` | `PluginsSettingsView` | Host-native JSON Schema form → `settings.get` / `settings.set` |

### Attachment viewer arbitration

1. User preference (`localStorage` key `codync.attachmentViewer.<ext>`)
2. Highest `priority` among matching v2 editors (tie → `pluginId` localeCompare)
3. Built-in `PreviewPanel`
4. Download

Matching: file extension and/or MIME; empty filters match all. Load timeout:
`ATTACHMENT_VIEWER_LOAD_TIMEOUT_MS` (5000). Crash / timeout → one-click native
preview or download. Shared-file cards keep a `↓` download control with
`stopPropagation`.

### Static `when` evaluator

`evaluateWhen(expr, ctx)` supports only:

- Context keys: `chatKind`, `messageRole`, `hasSelection`, `fileExt`
- Operators: `==` `!=` `&&` `||` `!` and parentheses
- Literals: strings, numbers, `true` / `false`

No `eval`, no `new Function`. Empty expression → `true`; malformed → `false`.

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
2. Place `ui/index.html` (and optional `panel.html`) under the plugin `ui/` tree.
3. In the page, load `_codync/base.css`, listen for MCP Apps `ui/initialize`, and
   feature-detect `codync.chat.setDraft`.
4. Enable the plugin on the host; open Desktop → conversation → right-panel
   button or type `/<command>` in Composer.
5. For attachments, declare `attachmentEditors` with `chat:attachments:read`,
   then `codync.attachment.getHandle` + `fetch(handle.url)`.

## Source map

| Concern | Path |
| --- | --- |
| Slot parsing / when / arbitrator | `apps/desktop/src/shared/plugin-slots.ts` |
| Bridge + CSP + SDK | `apps/desktop/src/shared/plugin-bridge.ts` |
| Attachment proxy / navigation | `apps/desktop/src/shared/plugin-attachment.ts`, `apps/desktop/src/main/plugins.ts` |
| Slot iframe host | `apps/desktop/src/renderer/views/PluginSlotFrame.tsx` |
| Right workbench plugin UI | `apps/desktop/src/renderer/views/chat/PluginWorkbenchPanel.tsx` |
| Settings form | `apps/desktop/src/renderer/views/settings/PluginSettingsForm.tsx` |
| Host kernel (manifest, chunks, settings) | `host/src/plugins/` |
