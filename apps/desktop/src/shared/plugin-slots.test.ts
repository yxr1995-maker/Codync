import assert from 'node:assert/strict'
import test from 'node:test'
import type { PluginSummary } from './models.ts'
import {
  API_VERSION_V2,
  ATTACHMENT_VIEWER_LOAD_TIMEOUT_MS,
  attachmentViewerPreferenceKey,
  detectMcpAppsUiResource,
  evaluateWhen,
  MAX_WHEN_DEPTH,
  MAX_WHEN_LENGTH,
  extractAttachmentViewers,
  extractChatRightPanelSlots,
  extractFloatingWindowSlots,
  extractFullscreenSlots,
  extractGroupDetailsTabs,
  extractPipSlots,
  pluginSupportsSlot,
  extractMessageActions,
  extractMessageCardSlots,
  extractPluginCommands,
  extractSettingsSchemas,
  isPluginApiV2,
  isPluginSlotMountable,
  listAttachmentViewerChoices,
  listV2MountablePlugins,
  mergeSlashPluginCommands,
  parseSettingsSchema,
  canOpenAttachmentPreview,
  resolveAttachmentViewer,
  validateSettingsValue,
} from './plugin-slots.ts'

function plugin(overrides: Partial<PluginSummary> = {}): PluginSummary {
  return {
    id: 'fixture-charts',
    name: 'Fixture Charts',
    version: '0.1.0',
    apiVersion: API_VERSION_V2,
    state: 'running',
    enabled: true,
    crashCount: 0,
    ui: { bundleHash: 'hash-v2', entry: 'index.html', slots: [] },
    ...overrides,
  }
}

test('API constants and v2 mountability gates', () => {
  assert.equal(API_VERSION_V2, 'codync/plugin/v2')
  assert.equal(ATTACHMENT_VIEWER_LOAD_TIMEOUT_MS, 5000)

  const v2 = plugin()
  const v1 = plugin({ id: 'legacy', apiVersion: 'codync/plugin/v1' })
  const enabledIdle = plugin({
    id: 'lazy-charts',
    state: 'installed',
    enabled: true,
    ui: { bundleHash: 'lazy', entry: 'index.html' },
  })
  const disabled = plugin({ id: 'off', state: 'disabled', enabled: false })

  assert.equal(isPluginApiV2(v2), true)
  assert.equal(isPluginApiV2(v1), false)
  assert.equal(isPluginSlotMountable(v2), true)
  assert.equal(isPluginSlotMountable(v1), false)
  assert.equal(isPluginSlotMountable(enabledIdle), true)
  assert.equal(isPluginSlotMountable(disabled), false)
  assert.deepEqual(
    listV2MountablePlugins([v1, v2, enabledIdle, disabled]).map((p) => p.id),
    ['fixture-charts', 'lazy-charts'],
  )
})

test('slot extractors ignore v1 plugins and match slot name or ui.slots', () => {
  const plugins: PluginSummary[] = [
    plugin({
      id: 'v1-card',
      apiVersion: 'codync/plugin/v1',
      slots: [{ slot: 'message-card', title: 'Nope' }],
      ui: { bundleHash: 'v1', entry: 'index.html', slots: ['message-card'] },
    }),
    plugin({
      id: 'card-plugin',
      slots: [{ slot: 'message-card', title: 'Card', icon: 'square', entry: 'card.html' }],
      ui: { bundleHash: 'card-hash', entry: 'index.html' },
    }),
    plugin({
      id: 'panel-plugin',
      ui: { bundleHash: 'panel-hash', entry: 'panel.html', slots: ['chat-right-panel'] },
    }),
  ]

  assert.deepEqual(extractMessageCardSlots('c1', plugins), [
    {
      key: 'plugin:c1:card-plugin:message-card',
      computerId: 'c1',
      pluginId: 'card-plugin',
      bundleHash: 'card-hash',
      entry: 'card.html',
      title: 'Card',
      icon: 'square',
    },
  ])
  assert.deepEqual(extractChatRightPanelSlots('c1', plugins), [
    {
      key: 'plugin:c1:panel-plugin:chat-right-panel',
      computerId: 'c1',
      pluginId: 'panel-plugin',
      bundleHash: 'panel-hash',
      entry: 'panel.html',
      title: 'Fixture Charts',
      icon: 'puzzlepiece',
    },
  ])
})

test('evaluateWhen supports comparisons, boolean ops, grouping; empty true / malformed false', () => {
  assert.equal(evaluateWhen('', {}), true)
  assert.equal(evaluateWhen(undefined, {}), true)
  assert.equal(evaluateWhen("messageRole == 'agent'", { messageRole: 'agent' }), true)
  assert.equal(evaluateWhen("messageRole != 'user'", { messageRole: 'agent' }), true)
  assert.equal(
    evaluateWhen("chatKind == 'group' && hasSelection", { chatKind: 'group', hasSelection: true }),
    true,
  )
  assert.equal(
    evaluateWhen("chatKind == 'dm' || fileExt == 'csv'", { chatKind: 'group', fileExt: 'csv' }),
    true,
  )
  assert.equal(evaluateWhen('!hasSelection', { hasSelection: false }), true)
  assert.equal(
    evaluateWhen("(messageRole == 'user' || messageRole == 'agent') && fileExt == 'pdf'", {
      messageRole: 'agent',
      fileExt: 'pdf',
    }),
    true,
  )
  assert.equal(evaluateWhen('hasSelection', { hasSelection: true }), true)
  assert.equal(evaluateWhen("messageRole == 'agent'", { messageRole: 'user' }), false)
  assert.equal(
    evaluateWhen("botId == 'b1' && attachment.ext == 'csv' && attachment.mime == 'text/csv' && platform == 'desktop'", {
      botId: 'b1',
      fileExt: 'csv',
      attachmentMime: 'text/csv',
      platform: 'desktop',
    }),
    true,
  )
  assert.equal(evaluateWhen('eval(1)', {}), false)
  assert.equal(evaluateWhen('messageRole ==', { messageRole: 'agent' }), false)
  assert.equal(evaluateWhen('unknownFlag', {}), false)
})

test('attachment viewer arbitrator prefers user pref, then priority, ignores v1, falls back native/download', () => {
  const plugins: PluginSummary[] = [
    plugin({
      id: 'v1-viewer',
      apiVersion: 'codync/plugin/v1',
      contributes: {
        attachmentEditors: [
          { id: 'v1.csv', title: 'V1 CSV', extensions: ['csv'], priority: 100 },
        ],
      },
    }),
    plugin({
      id: 'beta-charts',
      contributes: {
        attachmentEditors: [
          { id: 'beta.csv', title: 'Beta', extensions: ['csv'], mimeTypes: ['text/csv'], priority: 10 },
        ],
      },
      ui: { bundleHash: 'beta', entry: 'index.html' },
    }),
    plugin({
      id: 'alpha-charts',
      contributes: {
        attachmentEditors: [
          { id: 'alpha.csv', title: 'Alpha', extensions: ['csv'], priority: 10 },
        ],
      },
      ui: { bundleHash: 'alpha', entry: 'index.html' },
    }),
    plugin({
      id: 'pdf-tool',
      slots: [{ slot: 'attachment-viewer', title: 'Any', entry: 'viewer.html' }],
      ui: { bundleHash: 'pdf', entry: 'index.html', slots: ['attachment-viewer'] },
    }),
  ]

  const viewers = extractAttachmentViewers('c1', plugins)
  assert.equal(viewers.some((v) => v.pluginId === 'v1-viewer'), false)
  assert.ok(viewers.some((v) => v.pluginId === 'pdf-tool' && v.extensions.length === 0))

  const preferred = resolveAttachmentViewer({
    plugins,
    computerId: 'c1',
    fileName: 'sales.csv',
    mimeType: 'text/csv',
    userPreferencePluginId: 'beta-charts',
  })
  assert.equal(preferred.kind, 'plugin')
  if (preferred.kind === 'plugin') assert.equal(preferred.viewer.pluginId, 'beta-charts')

  const tied = resolveAttachmentViewer({
    plugins,
    computerId: 'c1',
    fileName: 'sales.csv',
    mimeType: 'text/csv',
  })
  assert.equal(tied.kind, 'plugin')
  if (tied.kind === 'plugin') assert.equal(tied.viewer.pluginId, 'alpha-charts')

  assert.deepEqual(
    resolveAttachmentViewer({
      plugins,
      computerId: 'c1',
      fileName: 'notes.pdf',
      preferNative: true,
    }),
    { kind: 'native' },
  )
  assert.deepEqual(
    resolveAttachmentViewer({
      plugins: [],
      computerId: 'c1',
      fileName: 'notes.pdf',
    }),
    { kind: 'native' },
  )
  assert.deepEqual(
    resolveAttachmentViewer({
      plugins: [],
      computerId: 'c1',
      fileName: 'archive.bin',
    }),
    { kind: 'download' },
  )

  const choices = listAttachmentViewerChoices({
    plugins,
    computerId: 'c1',
    fileName: 'sales.csv',
    mimeType: 'text/csv',
  })
  assert.equal(choices[0]?.kind, 'plugin')
  assert.equal(choices.at(-1)?.kind, 'native')
  assert.equal(attachmentViewerPreferenceKey('.CSV'), 'attachmentViewer:csv')
})

test('a plugin with typed attachment editors does not also claim every other file through its slot', () => {
  // The shape fixture-charts ships: a slot declaration for the frame plus typed editors for csv/tsv/xlsx.
  const charts = plugin({
    id: 'fixture-charts',
    slots: [{ slot: 'attachment-viewer', title: 'Chart viewer', entry: 'viewer.html' }],
    contributes: {
      attachmentEditors: [
        { id: 'tabular-chart-viewer', title: 'Chart viewer', extensions: ['csv', 'tsv', 'xlsx', 'xls'] },
      ],
    },
    ui: { bundleHash: 'hash-charts', entry: 'index.html', slots: ['attachment-viewer'] },
  })

  const viewers = extractAttachmentViewers('c1', [charts])
  assert.equal(viewers.length, 1)
  assert.equal(viewers[0]?.id, 'tabular-chart-viewer')

  for (const fileName of ['lease.docx', 'sample.pdf', 'archive.bin']) {
    assert.deepEqual(
      resolveAttachmentViewer({ plugins: [charts], computerId: 'c1', fileName }),
      fileName.endsWith('.bin') ? { kind: 'download' } : { kind: 'native' },
      fileName,
    )
  }
  const csv = resolveAttachmentViewer({ plugins: [charts], computerId: 'c1', fileName: 'sales.csv' })
  assert.equal(csv.kind, 'plugin')
})

test('slash command merge skips reserved names, filters query, and honors when', () => {
  const reserved = new Set(['help', 'clear'])
  const merged = mergeSlashPluginCommands(
    reserved,
    [
      {
        command: 'help',
        title: 'Plugin Help',
        pluginId: 'fixture-charts',
        pluginName: 'Fixture Charts',
      },
      {
        command: 'chart',
        title: 'Open chart',
        detail: 'CSV charts',
        pluginId: 'fixture-charts',
        pluginName: 'Fixture Charts',
        when: "chatKind == 'group'",
      },
      {
        command: 'pin',
        title: 'Pin message',
        pluginId: 'pins',
        pluginName: 'Pins',
        when: "messageRole == 'agent'",
      },
    ],
    'cha',
    { chatKind: 'group', messageRole: 'user' },
  )
  assert.deepEqual(
    merged.map((row) => row.command),
    ['chart'],
  )
})

test('settings schema parse + validate', () => {
  const fields = parseSettingsSchema({
    type: 'object',
    required: ['topN'],
    additionalProperties: false,
    properties: {
      topN: { type: 'integer', title: 'Top N', minimum: 1, maximum: 100, default: 10 },
      palette: { type: 'string', enum: ['default', 'mono'], default: 'default' },
      showLabel: { type: 'boolean', default: true },
    },
  })
  assert.equal(fields.length, 3)
  assert.equal(fields.find((f) => f.key === 'topN')?.required, true)

  assert.equal(validateSettingsValue(fields, { topN: 5, palette: 'mono', showLabel: false }).ok, true)
  const missing = validateSettingsValue(fields, { palette: 'mono' })
  assert.equal(missing.ok, false)
  if (!missing.ok) assert.match(missing.errors[0] ?? '', /topN/)
  const badEnum = validateSettingsValue(fields, { topN: 5, palette: 'neon' })
  assert.equal(badEnum.ok, false)
})

test('detectMcpAppsUiResource walks nested _meta.ui.resourceUri', () => {
  assert.equal(
    detectMcpAppsUiResource({
      content: [{ type: 'text', text: 'summary' }],
      structuredContent: { rows: 3 },
      _meta: { ui: { resourceUri: 'ui://fixture-charts/chart' } },
    }),
    'ui://fixture-charts/chart',
  )
  assert.equal(
    detectMcpAppsUiResource({
      result: {
        nested: {
          tool: {
            _meta: { ui: { resourceUri: 'ui://fixture-pdf/page' } },
          },
        },
      },
    }),
    'ui://fixture-pdf/page',
  )
  assert.equal(detectMcpAppsUiResource({ ok: true }), null)
})

test('extract contributes helpers only surface v2 mountable plugins', () => {
  const plugins: PluginSummary[] = [
    plugin({
      id: 'v1',
      apiVersion: 'codync/plugin/v1',
      contributes: {
        commands: [{ command: 'nope', title: 'Nope' }],
        messageActions: [{ id: 'a', title: 'A' }],
        settings: { type: 'object', properties: { x: { type: 'boolean' } } },
      },
    }),
    plugin({
      id: 'v2',
      contributes: {
        commands: [{ command: 'chart', title: 'Chart' }],
        messageActions: [{ id: 'open', title: 'Open', when: "fileExt == 'csv'" }],
        settings: {
          type: 'object',
          properties: { topN: { type: 'integer', default: 10 } },
          additionalProperties: false,
        },
      },
    }),
  ]
  assert.deepEqual(
    extractPluginCommands(plugins).map((row) => row.command.command),
    ['chart'],
  )
  assert.deepEqual(
    extractMessageActions(plugins).map((row) => row.action.id),
    ['open'],
  )
  assert.deepEqual(
    extractSettingsSchemas(plugins).map((row) => row.pluginId),
    ['v2'],
  )
})


test('when evaluator supports host dotted aliases and command aliases', () => {
  assert.equal(
    evaluateWhen("message.role == 'agent' && message.hasAttachments && !conversation.isGroup && selection.nonEmpty", {
      messageRole: 'agent',
      hasAttachments: true,
      chatKind: 'single',
      hasSelection: true,
    }),
    true,
  )
  assert.equal(
    evaluateWhen("conversation.isGroup", { chatKind: 'group' }),
    true,
  )
  const cmds = extractPluginCommands([
    plugin({
      id: 'alias.cmd',
      name: 'Alias Plugin',
      contributes: {
        commands: [{ name: 'inspect', description: 'Inspect payload', panel: 'chat-right-panel' }],
      },
    }),
  ])
  assert.equal(cmds[0]?.command.command, 'inspect')
  assert.equal(cmds[0]?.command.title, 'inspect')
  assert.equal(cmds[0]?.command.detail, 'Inspect payload')
  assert.equal(cmds[0]?.command.slotTarget, 'chat-right-panel')
})

test('canOpenAttachmentPreview enables preview when a v2 plugin attachment editor claims the extension', () => {
  const jsonViewer = plugin({
    id: 'json.viewer',
    scopes: ['chat:attachments:read'],
    contributes: {
      attachmentEditors: [{ id: 'json', title: 'JSON', extensions: ['json'], priority: 50 }],
    },
  })
  assert.equal(
    canOpenAttachmentPreview({ plugins: [], computerId: 'c1', fileName: 'trace.json' }),
    false,
  )
  assert.equal(
    canOpenAttachmentPreview({ plugins: [jsonViewer], computerId: 'c1', fileName: 'trace.json' }),
    true,
  )
})


test('evaluateWhen fails closed when expression length or nesting depth exceeds limits', () => {
  assert.equal(MAX_WHEN_LENGTH, 512)
  assert.equal(MAX_WHEN_DEPTH, 32)

  const longExpr = `botId == '${'a'.repeat(MAX_WHEN_LENGTH)}'`
  assert.equal(evaluateWhen(longExpr, { botId: 'a'.repeat(MAX_WHEN_LENGTH) }), false)

  const okNested = `${'('.repeat(MAX_WHEN_DEPTH)}chatKind == 'single'${')'.repeat(MAX_WHEN_DEPTH)}`
  assert.equal(evaluateWhen(okNested, { chatKind: 'single' }), true)

  const tooDeepParens = `${'('.repeat(MAX_WHEN_DEPTH + 1)}chatKind == 'single'${')'.repeat(MAX_WHEN_DEPTH + 1)}`
  assert.equal(evaluateWhen(tooDeepParens, { chatKind: 'single' }), false)

  const tooDeepUnary = `${'!'.repeat(MAX_WHEN_DEPTH + 1)}false`
  assert.equal(evaluateWhen(tooDeepUnary, {}), false)
})

test('extractGroupDetailsTabs filters by slot and when expression', () => {
  const grpPlugin = plugin({
    id: 'group-kanban-ext',
    name: 'Group Plugin',
    contributes: {
      groupDetailsTabs: [
        { id: 'overview', title: 'Overview', entry: 'tab.html', when: "chatKind == 'group'" },
        { id: 'hidden', title: 'Hidden', entry: 'hidden.html', when: "chatKind == 'single'" },
        { id: 'wrong-slot', title: 'Wrong', slot: 'main-nav', entry: 'bad.html' },
      ],
    },
  })
  const tabs = extractGroupDetailsTabs('c1', [grpPlugin], { chatKind: 'group', botId: 'g1' })
  assert.equal(tabs.length, 1)
  assert.equal(tabs[0]?.id, 'overview')
  assert.equal(tabs[0]?.entry, 'tab.html')
})

test('extractFloatingWindowSlots, extractFullscreenSlots, extractPipSlots & pluginSupportsSlot work', () => {
  const advPlugin = plugin({
    id: 'floating-tool',
    name: 'Floating Tool',
    ui: { bundleHash: 'h1', entry: 'index.html', slots: ['fullscreen', 'pip'] },
    slots: [{ slot: 'floating-window', title: 'Float Pad', entry: 'float.html', icon: 'macwindow' }],
    contributes: {
      floatingWindows: [
        { id: 'win-1', title: 'Win One', entry: 'win1.html', width: 420, height: 360, when: "chatKind == 'group'" },
      ],
    },
  })

  const groupFloats = extractFloatingWindowSlots('c1', [advPlugin], { chatKind: 'group' })
  assert.equal(groupFloats.length, 1)
  assert.equal(groupFloats[0]?.entry, 'win1.html')
  assert.equal(groupFloats[0]?.width, 420)

  // When when fails for floatingWindows, falls back to declared slot
  const singleFloats = extractFloatingWindowSlots('c1', [advPlugin], { chatKind: 'single' })
  assert.equal(singleFloats.length, 1)
  assert.equal(singleFloats[0]?.entry, 'float.html')

  assert.equal(extractFullscreenSlots('c1', [advPlugin]).length, 1)
  assert.equal(extractPipSlots('c1', [advPlugin]).length, 1)
  assert.equal(pluginSupportsSlot(advPlugin, 'floating-window'), true)
  assert.equal(pluginSupportsSlot(advPlugin, 'fullscreen'), true)
  assert.equal(pluginSupportsSlot(advPlugin, 'pip'), true)
  assert.equal(pluginSupportsSlot(advPlugin, 'chat-right-panel'), false)
})
