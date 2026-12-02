# Plugin manifest (`plugin.json`)

Every plugin directory is verified by `host/src/plugins/manifest.rs` before it runs. The file is
strict about identity and paths; unknown top-level fields are ignored for forward compatibility.

| Field | Required | Contract |
| --- | --- | --- |
| `id` | yes | Lowercase slug (`^[a-z0-9][a-z0-9._-]{1,62}$`), matching the directory name. |
| `name` | yes | Non-empty display name. |
| `version` | yes | Semver. |
| `apiVersion` | yes | `codync/plugin/v1`. |
| `entry` | yes | Executable path inside the plugin directory. |
| `description` | no | One sentence for the Extensions list. |
| `scopes` | no | Capabilities the host may grant; empty means none. |
| `tools` | no | MCP tools: `name` (unique, `^[a-zA-Z][a-zA-Z0-9_.-]{0,63}$`), non-empty `description`, and an object `inputSchema` whose `type` is `object`. |
| `hooks` | no | `event` plus an optional `timeoutMs` (clamped to 1–3000 ms). |
| `slots` | no | Host UI slots this plugin fills. |
| `ui` | no | `dir`, `entry`, and the `slots` the bundle may mount; all paths stay inside the plugin directory. |

## Tool inputs and `group_id`

The host injects a separate `context` for every tool call: `botId`, `groupId` (the room's group,
or `null` in a direct chat), `isGroup`, and `workspaceRoot` when the plugin has a workspace scope.
The model's `arguments` are independent of that context.

Plugins that expose a `group_id` argument must treat it as a scope assertion, not as a selector:

- Omit it to use `context.groupId` (a group) or `context.botId` (a direct chat).
- If present, it must equal the context's group id, or the bot id in a direct chat. A different id
  is rejected before any state is read or written; it must never address another group's data.
- An empty value is invalid, and a call with no usable context cannot name a target.

The L4 plugins (`project-blackboard`, `data-charts`, `pdf-annotator`) implement this in their
Python entrypoints and repeat it for their UI bridge calls. Their `plugin.json` descriptions use
the same wording so the model sees the rule before it calls a tool.
