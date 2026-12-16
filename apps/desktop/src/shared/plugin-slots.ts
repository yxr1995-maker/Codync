import type {
  PluginAttachmentEditorSpec,
  PluginCommandSpec,
  PluginGroupDetailsTabSpec,
  PluginMessageActionSpec,
  PluginSlot,
  PluginSummary,
} from './models.ts'
import { isPreviewableName } from './preview.ts'
import { isValidPluginId } from './plugin-bridge.ts'

export const API_VERSION_V2 = 'codync/plugin/v2'
export const ATTACHMENT_VIEWER_LOAD_TIMEOUT_MS = 5000

export type WhenContext = {
  chatKind?: string
  messageRole?: string
  hasSelection?: boolean
  hasAttachments?: boolean
  /** File extension without dot; also readable as `attachment.ext`. */
  fileExt?: string
  botId?: string
  platform?: string
  /** MIME type; also readable as `attachment.mime`. */
  attachmentMime?: string
}

export interface PluginUiSlotEntry {
  key: string
  computerId: string
  pluginId: string
  bundleHash: string
  entry: string
  title: string
  icon: string
}

export type PluginAdvancedSlotKind = 'floating-window' | 'fullscreen' | 'pip'

export interface PluginAdvancedSlotEntry extends PluginUiSlotEntry {
  slot: PluginAdvancedSlotKind
  width?: number
  height?: number
}

export interface PluginGroupDetailsTabEntry {
  key: string
  id: string
  computerId: string
  pluginId: string
  bundleHash: string
  entry: string
  title: string
  icon?: string
  when?: string
}

export interface AttachmentViewerEntry {
  id: string
  pluginId: string
  computerId: string
  title: string
  icon?: string
  entry: string
  extensions: string[]
  mimeTypes: string[]
  priority: number
  bundleHash: string
}

export interface ExtractedMessageAction {
  pluginId: string
  pluginName: string
  action: PluginMessageActionSpec
}

export interface ExtractedPluginCommand {
  pluginId: string
  pluginName: string
  command: PluginCommandSpec
}

export interface ExtractedSettingsSchema {
  pluginId: string
  pluginName: string
  schema: Record<string, unknown>
}

export type SettingsFieldType = 'boolean' | 'string' | 'number' | 'integer'

export interface SettingsField {
  key: string
  type: SettingsFieldType
  title?: string
  description?: string
  default?: unknown
  enum?: unknown[]
  minimum?: number
  maximum?: number
  minLength?: number
  maxLength?: number
  format?: string
  required: boolean
}

export type SettingsValidationResult = { ok: true } | { ok: false; errors: string[] }

export type AttachmentViewerResolution =
  | { kind: 'plugin'; viewer: AttachmentViewerEntry }
  | { kind: 'native' }
  | { kind: 'download' }

export type AttachmentViewerChoice =
  | { kind: 'plugin'; viewer: AttachmentViewerEntry }
  | { kind: 'native' }

export interface SlashPluginCommand {
  command: string
  title: string
  detail?: string
  pluginId: string
  pluginName: string
  when?: string
  slotTarget?: string
  icon?: string
}

export function isPluginApiV2(plugin: PluginSummary): boolean {
  return plugin.apiVersion === API_VERSION_V2
}

export function isPluginSlotMountable(plugin: PluginSummary): boolean {
  if (!isPluginApiV2(plugin) || !isValidPluginId(plugin.id)) return false
  if (plugin.state === 'running') return true
  return plugin.enabled && !!plugin.ui?.bundleHash
}

export function listV2MountablePlugins(plugins: readonly PluginSummary[]): PluginSummary[] {
  return plugins.filter(isPluginSlotMountable)
}

export function extractMessageCardSlots(
  computerId: string,
  plugins: readonly PluginSummary[],
): PluginUiSlotEntry[] {
  return extractNamedSlots(computerId, plugins, 'message-card')
}

export function extractChatRightPanelSlots(
  computerId: string,
  plugins: readonly PluginSummary[],
): PluginUiSlotEntry[] {
  return extractNamedSlots(computerId, plugins, 'chat-right-panel')
}

export function extractFloatingWindowSlots(
  computerId: string,
  plugins: readonly PluginSummary[],
  ctx?: WhenContext,
): PluginAdvancedSlotEntry[] {
  return extractAdvancedSlots(computerId, plugins, 'floating-window', ctx)
}

export function extractFullscreenSlots(
  computerId: string,
  plugins: readonly PluginSummary[],
  ctx?: WhenContext,
): PluginAdvancedSlotEntry[] {
  return extractAdvancedSlots(computerId, plugins, 'fullscreen', ctx)
}

export function extractPipSlots(
  computerId: string,
  plugins: readonly PluginSummary[],
  ctx?: WhenContext,
): PluginAdvancedSlotEntry[] {
  return extractAdvancedSlots(computerId, plugins, 'pip', ctx)
}

export function pluginSupportsSlot(plugin: PluginSummary | null | undefined, slotName: string): boolean {
  if (!plugin || !isPluginSlotMountable(plugin)) return false
  if (collectSlotDefs(plugin).some((s) => s.slot === slotName)) return true
  if (plugin.ui?.slots?.includes(slotName)) return true
  if (slotName === 'floating-window' && (plugin.contributes?.floatingWindows?.length ?? 0) > 0) return true
  if (slotName === 'group-details-tab' && (plugin.contributes?.groupDetailsTabs?.length ?? 0) > 0) return true
  return false
}

export function extractGroupDetailsTabs(
  computerId: string,
  plugins: readonly PluginSummary[],
  ctx?: WhenContext,
): PluginGroupDetailsTabEntry[] {
  const out: PluginGroupDetailsTabEntry[] = []
  for (const plugin of listV2MountablePlugins(plugins)) {
    const bundleHash = plugin.ui?.bundleHash
    if (!bundleHash) continue
    const defaultEntry = plugin.ui?.entry || 'index.html'
    const declared: PluginGroupDetailsTabSpec[] = plugin.contributes?.groupDetailsTabs ?? []
    if (declared.length > 0) {
      for (const tab of declared) {
        if (tab.slot && tab.slot !== 'group-details-tab') continue
        if (!evaluateWhen(tab.when, ctx)) continue
        const tabId = (tab.id || tab.title || 'tab').trim()
        const key = `plugin-group-tab:${computerId}:${plugin.id}:${tabId}`
        if (out.some((row) => row.key === key)) continue
        out.push({
          key,
          id: tabId,
          computerId,
          pluginId: plugin.id,
          bundleHash,
          entry: tab.entry || defaultEntry,
          title: tab.title || plugin.name || plugin.id,
          icon: tab.icon,
          when: tab.when,
        })
      }
      continue
    }
    for (const slot of collectSlotDefs(plugin).filter((s) => s.slot === 'group-details-tab')) {
      const key = `plugin-group-tab:${computerId}:${plugin.id}:slot`
      if (out.some((row) => row.key === key)) continue
      out.push({
        key,
        id: plugin.id,
        computerId,
        pluginId: plugin.id,
        bundleHash,
        entry: slot.entry || defaultEntry,
        title: slot.title || plugin.name || plugin.id,
        icon: slot.icon,
      })
    }
  }
  return out
}

export function extractAttachmentViewers(
  computerId: string,
  plugins: readonly PluginSummary[],
): AttachmentViewerEntry[] {
  const out: AttachmentViewerEntry[] = []
  for (const plugin of listV2MountablePlugins(plugins)) {
    const bundleHash = plugin.ui?.bundleHash
    if (!bundleHash) continue
    const defaultEntry = plugin.ui?.entry || 'index.html'
    const editors: PluginAttachmentEditorSpec[] = plugin.contributes?.attachmentEditors ?? []
    for (const editor of editors) {
      out.push({
        id: editor.id,
        pluginId: plugin.id,
        computerId,
        title: editor.title || plugin.name || plugin.id,
        icon: editor.icon,
        entry: editor.entry || defaultEntry,
        extensions: normalizeExtensions(editor.extensions),
        mimeTypes: [...(editor.mimeTypes ?? [])],
        priority: editor.priority ?? 0,
        bundleHash,
      })
    }
    const slotDefs = collectSlotDefs(plugin).filter((slot) => slot.slot === 'attachment-viewer')
    const uiDeclares = plugin.ui?.slots?.includes('attachment-viewer') === true
    // The generic slot declaration is only a fallback for a plugin that names no file types. When the plugin also
    // declares `contributes.attachmentEditors`, those editors carry the filters, and a filter-less slot entry on
    // top of them would claim every attachment (a chart plugin opening PDFs, say).
    if (slotDefs.length > 0 && editors.length === 0) {
      for (const slot of slotDefs) {
        const id = `slot:${plugin.id}:attachment-viewer`
        if (out.some((row) => row.id === id && row.pluginId === plugin.id)) continue
        out.push({
          id,
          pluginId: plugin.id,
          computerId,
          title: slot.title || plugin.name || plugin.id,
          icon: slot.icon,
          entry: slot.entry || defaultEntry,
          extensions: [],
          mimeTypes: [],
          priority: 0,
          bundleHash,
        })
      }
    } else if (uiDeclares && !editors.length) {
      out.push({
        id: `slot:${plugin.id}:attachment-viewer`,
        pluginId: plugin.id,
        computerId,
        title: plugin.name || plugin.id,
        entry: defaultEntry,
        extensions: [],
        mimeTypes: [],
        priority: 0,
        bundleHash,
      })
    }
  }
  return out
}

export function extractMessageActions(plugins: readonly PluginSummary[]): ExtractedMessageAction[] {
  const out: ExtractedMessageAction[] = []
  for (const plugin of listV2MountablePlugins(plugins)) {
    for (const action of plugin.contributes?.messageActions ?? []) {
      out.push({ pluginId: plugin.id, pluginName: plugin.name, action })
    }
  }
  return out
}

export function extractPluginCommands(plugins: readonly PluginSummary[]): ExtractedPluginCommand[] {
  const out: ExtractedPluginCommand[] = []
  for (const plugin of listV2MountablePlugins(plugins)) {
    for (const raw of plugin.contributes?.commands ?? []) {
      const cmdName = (raw.command || raw.name || '').trim()
      if (!cmdName) continue
      const normalized: PluginCommandSpec = {
        ...raw,
        command: cmdName,
        title: raw.title?.trim() ? raw.title : cmdName,
        detail: raw.detail ?? raw.description,
        slotTarget: raw.slotTarget ?? raw.panel ?? raw.slot,
      }
      out.push({ pluginId: plugin.id, pluginName: plugin.name, command: normalized })
    }
  }
  return out
}

export function extractSettingsSchemas(plugins: readonly PluginSummary[]): ExtractedSettingsSchema[] {
  const out: ExtractedSettingsSchema[] = []
  for (const plugin of listV2MountablePlugins(plugins)) {
    const schema = plugin.contributes?.settings
    if (!schema || typeof schema !== 'object' || Array.isArray(schema)) continue
    out.push({
      pluginId: plugin.id,
      pluginName: plugin.name,
      schema: schema as Record<string, unknown>,
    })
  }
  return out
}

export const MAX_WHEN_LENGTH = 512
export const MAX_WHEN_DEPTH = 32

export function evaluateWhen(expr: string | null | undefined, ctx: WhenContext = {}): boolean {
  if (expr == null) return true
  const trimmed = expr.trim()
  if (!trimmed) return true
  if (trimmed.length > MAX_WHEN_LENGTH) return false
  try {
    const tokens = tokenizeWhen(trimmed)
    if (tokens.length === 0) return true
    const parser = new WhenParser(tokens, ctx)
    const value = parser.parseExpression()
    if (!parser.atEnd()) return false
    return value
  } catch {
    return false
  }
}

export function resolveAttachmentViewer(args: {
  plugins: readonly PluginSummary[]
  computerId: string
  fileName: string
  mimeType?: string
  userPreferencePluginId?: string | null
  preferNative?: boolean
}): AttachmentViewerResolution {
  const matching = matchingAttachmentViewers(args)
  if (args.preferNative) {
    return isPreviewableName(args.fileName) ? { kind: 'native' } : { kind: 'download' }
  }
  if (args.userPreferencePluginId) {
    const preferred = matching.find((viewer) => viewer.pluginId === args.userPreferencePluginId)
    if (preferred) return { kind: 'plugin', viewer: preferred }
  }
  if (matching.length > 0) {
    return { kind: 'plugin', viewer: pickHighestPriorityViewer(matching) }
  }
  if (isPreviewableName(args.fileName)) return { kind: 'native' }
  return { kind: 'download' }
}

export function canOpenAttachmentPreview(args: {
  plugins: readonly PluginSummary[]
  computerId: string
  fileName: string
  mimeType?: string
}): boolean {
  if (isPreviewableName(args.fileName)) return true
  return matchingAttachmentViewers(args).length > 0
}

export function listAttachmentViewerChoices(args: {
  plugins: readonly PluginSummary[]
  computerId: string
  fileName: string
  mimeType?: string
}): AttachmentViewerChoice[] {
  const matching = matchingAttachmentViewers(args)
  const sorted = [...matching].sort(compareViewers)
  const choices: AttachmentViewerChoice[] = sorted.map((viewer) => ({ kind: 'plugin', viewer }))
  if (isPreviewableName(args.fileName)) choices.push({ kind: 'native' })
  return choices
}

export function attachmentViewerPreferenceKey(ext: string): string {
  const normalized = normalizeExt(ext)
  return `attachmentViewer:${normalized}`
}

export function detectMcpAppsUiResource(value: unknown): string | null {
  return walkForResourceUri(value, new Set())
}

export function mergeSlashPluginCommands(
  reservedNames: Set<string>,
  commands: Array<SlashPluginCommand>,
  query: string,
  ctx?: WhenContext,
): SlashPluginCommand[] {
  const needle = query.trim().toLowerCase().replace(/^\//, '')
  const out: SlashPluginCommand[] = []
  for (const command of commands) {
    const name = command.command.replace(/^\//, '').toLowerCase()
    if (reservedNames.has(name) || reservedNames.has(command.command)) continue
    if (!evaluateWhen(command.when, ctx)) continue
    if (needle) {
      const haystack = `${command.command} ${command.title} ${command.detail ?? ''} ${command.pluginName}`.toLowerCase()
      if (!haystack.includes(needle) && !name.startsWith(needle)) continue
    }
    out.push(command)
  }
  return out
}

export function parseSettingsSchema(schema: unknown): SettingsField[] {
  if (!schema || typeof schema !== 'object' || Array.isArray(schema)) return []
  const root = schema as Record<string, unknown>
  const properties = root.properties
  if (!properties || typeof properties !== 'object' || Array.isArray(properties)) return []
  const required = new Set(
    Array.isArray(root.required)
      ? root.required.filter((item): item is string => typeof item === 'string')
      : [],
  )
  const fields: SettingsField[] = []
  for (const [key, raw] of Object.entries(properties as Record<string, unknown>)) {
    if (!raw || typeof raw !== 'object' || Array.isArray(raw)) continue
    const property = raw as Record<string, unknown>
    const type = property.type
    if (type !== 'boolean' && type !== 'string' && type !== 'number' && type !== 'integer') continue
    const field: SettingsField = {
      key,
      type,
      required: required.has(key),
    }
    if (typeof property.title === 'string') field.title = property.title
    if (typeof property.description === 'string') field.description = property.description
    if ('default' in property) field.default = property.default
    if (Array.isArray(property.enum)) field.enum = property.enum
    if (typeof property.minimum === 'number') field.minimum = property.minimum
    if (typeof property.maximum === 'number') field.maximum = property.maximum
    if (typeof property.minLength === 'number') field.minLength = property.minLength
    if (typeof property.maxLength === 'number') field.maxLength = property.maxLength
    if (typeof property.format === 'string') field.format = property.format
    fields.push(field)
  }
  return fields
}

export function validateSettingsValue(
  fields: readonly SettingsField[],
  value: unknown,
): SettingsValidationResult {
  if (!value || typeof value !== 'object' || Array.isArray(value)) {
    return { ok: false, errors: ['settings value must be an object'] }
  }
  const obj = value as Record<string, unknown>
  const byKey = new Map(fields.map((field) => [field.key, field]))
  const errors: string[] = []
  for (const field of fields) {
    if (field.required && !(field.key in obj)) {
      errors.push(`required setting \`${field.key}\` is missing`)
    }
  }
  for (const [key, raw] of Object.entries(obj)) {
    const field = byKey.get(key)
    if (!field) {
      errors.push(`unknown setting \`${key}\``)
      continue
    }
    if (!valueMatchesType(field.type, raw)) {
      errors.push(`setting \`${key}\` must be a \`${field.type}\``)
      continue
    }
    if (field.enum && !field.enum.some((item) => Object.is(item, raw))) {
      errors.push(`setting \`${key}\` is not one of the declared enum values`)
    }
    if (typeof raw === 'number') {
      if (typeof field.minimum === 'number' && raw < field.minimum) {
        errors.push(`setting \`${key}\` must be at least ${field.minimum}`)
      }
      if (typeof field.maximum === 'number' && raw > field.maximum) {
        errors.push(`setting \`${key}\` must be at most ${field.maximum}`)
      }
    }
    if (typeof raw === 'string') {
      const length = [...raw].length
      if (typeof field.minLength === 'number' && length < field.minLength) {
        errors.push(`setting \`${key}\` must be at least ${field.minLength} characters`)
      }
      if (typeof field.maxLength === 'number' && length > field.maxLength) {
        errors.push(`setting \`${key}\` must be at most ${field.maxLength} characters`)
      }
    }
  }
  return errors.length === 0 ? { ok: true } : { ok: false, errors }
}

function extractAdvancedSlots(
  computerId: string,
  plugins: readonly PluginSummary[],
  slotName: PluginAdvancedSlotKind,
  ctx?: WhenContext,
): PluginAdvancedSlotEntry[] {
  const out: PluginAdvancedSlotEntry[] = []
  for (const plugin of listV2MountablePlugins(plugins)) {
    const bundleHash = plugin.ui?.bundleHash
    if (!bundleHash) continue
    const defaultEntry = plugin.ui?.entry || 'index.html'
    let matched = false
    if (slotName === 'floating-window') {
      for (const raw of plugin.contributes?.floatingWindows ?? []) {
        if (!raw || typeof raw !== 'object') continue
        const spec = raw as Record<string, unknown>
        if (typeof spec.when === 'string' && !evaluateWhen(spec.when, ctx)) continue
        matched = true
        out.push({
          key: `plugin:${computerId}:${plugin.id}:${slotName}:${typeof spec.id === 'string' && spec.id ? spec.id : 'default'}`,
          computerId,
          pluginId: plugin.id,
          bundleHash,
          slot: slotName,
          entry: (typeof spec.entry === 'string' && spec.entry) || defaultEntry,
          title: (typeof spec.title === 'string' && spec.title) || plugin.name || plugin.id,
          icon: (typeof spec.icon === 'string' && spec.icon) || 'puzzlepiece',
          width: typeof spec.width === 'number' && Number.isFinite(spec.width) ? spec.width : undefined,
          height: typeof spec.height === 'number' && Number.isFinite(spec.height) ? spec.height : undefined,
        })
      }
    }
    if (matched) continue
    const explicit = collectSlotDefs(plugin).filter((slot) => slot.slot === slotName)
    if (explicit.length > 0) {
      for (const slot of explicit) {
        out.push({
          key: `plugin:${computerId}:${plugin.id}:${slotName}`,
          computerId,
          pluginId: plugin.id,
          bundleHash,
          slot: slotName,
          entry: slot.entry || defaultEntry,
          title: slot.title || plugin.name || plugin.id,
          icon: slot.icon || 'puzzlepiece',
        })
      }
      continue
    }
    if (plugin.ui?.slots?.includes(slotName)) {
      out.push({
        key: `plugin:${computerId}:${plugin.id}:${slotName}`,
        computerId,
        pluginId: plugin.id,
        bundleHash,
        slot: slotName,
        entry: defaultEntry,
        title: plugin.name || plugin.id,
        icon: 'puzzlepiece',
      })
    }
  }
  return out
}

function extractNamedSlots(
  computerId: string,
  plugins: readonly PluginSummary[],
  slotName: string,
): PluginUiSlotEntry[] {
  const entries: PluginUiSlotEntry[] = []
  for (const plugin of listV2MountablePlugins(plugins)) {
    const bundleHash = plugin.ui?.bundleHash
    if (!bundleHash) continue
    const explicit = collectSlotDefs(plugin).filter((slot) => slot.slot === slotName)
    if (explicit.length > 0) {
      for (const slot of explicit) {
        entries.push({
          key: `plugin:${computerId}:${plugin.id}:${slotName}`,
          computerId,
          pluginId: plugin.id,
          bundleHash,
          entry: slot.entry || plugin.ui?.entry || 'index.html',
          title: slot.title || plugin.name || plugin.id,
          icon: slot.icon || 'puzzlepiece',
        })
      }
      continue
    }
    if (plugin.ui?.slots?.includes(slotName)) {
      entries.push({
        key: `plugin:${computerId}:${plugin.id}:${slotName}`,
        computerId,
        pluginId: plugin.id,
        bundleHash,
        entry: plugin.ui.entry || 'index.html',
        title: plugin.name || plugin.id,
        icon: 'puzzlepiece',
      })
    }
  }
  return entries
}

function collectSlotDefs(plugin: PluginSummary): PluginSlot[] {
  const out: PluginSlot[] = []
  for (const slot of plugin.slots ?? []) {
    if (slot && typeof slot.slot === 'string') out.push(slot)
  }
  for (const raw of plugin.contributes?.slots ?? []) {
    const slot = coerceSlot(raw)
    if (slot) out.push(slot)
  }
  return out
}

function coerceSlot(raw: PluginSlot | Record<string, unknown>): PluginSlot | null {
  if (!raw || typeof raw !== 'object') return null
  const slot = (raw as { slot?: unknown }).slot
  if (typeof slot !== 'string' || !slot) return null
  const title = (raw as { title?: unknown }).title
  const icon = (raw as { icon?: unknown }).icon
  const entry = (raw as { entry?: unknown }).entry
  return {
    slot,
    title: typeof title === 'string' ? title : undefined,
    icon: typeof icon === 'string' ? icon : undefined,
    entry: typeof entry === 'string' ? entry : undefined,
  }
}

function matchingAttachmentViewers(args: {
  plugins: readonly PluginSummary[]
  computerId: string
  fileName: string
  mimeType?: string
}): AttachmentViewerEntry[] {
  const ext = fileExtension(args.fileName)
  const mime = args.mimeType?.toLowerCase()
  return extractAttachmentViewers(args.computerId, args.plugins).filter((viewer) =>
    viewerMatches(viewer, ext, mime),
  )
}

function viewerMatches(viewer: AttachmentViewerEntry, ext: string, mime: string | undefined): boolean {
  const hasExtFilter = viewer.extensions.length > 0
  const hasMimeFilter = viewer.mimeTypes.length > 0
  if (!hasExtFilter && !hasMimeFilter) return true
  if (hasExtFilter && viewer.extensions.includes(ext)) return true
  if (hasMimeFilter && mime && viewer.mimeTypes.some((item) => item.toLowerCase() === mime)) return true
  return false
}

function pickHighestPriorityViewer(viewers: AttachmentViewerEntry[]): AttachmentViewerEntry {
  return [...viewers].sort(compareViewers)[0]!
}

function compareViewers(a: AttachmentViewerEntry, b: AttachmentViewerEntry): number {
  if (b.priority !== a.priority) return b.priority - a.priority
  return a.pluginId.localeCompare(b.pluginId)
}

function normalizeExtensions(extensions: string[] | undefined): string[] {
  return (extensions ?? []).map(normalizeExt).filter(Boolean)
}

function normalizeExt(ext: string): string {
  return ext.trim().toLowerCase().replace(/^\./, '')
}

function fileExtension(fileName: string): string {
  const base = fileName.split(/[/\\]/).pop() ?? fileName
  const dot = base.lastIndexOf('.')
  if (dot <= 0 || dot === base.length - 1) return ''
  return base.slice(dot + 1).toLowerCase()
}

function valueMatchesType(type: SettingsFieldType, value: unknown): boolean {
  switch (type) {
    case 'boolean':
      return typeof value === 'boolean'
    case 'string':
      return typeof value === 'string'
    case 'number':
      return typeof value === 'number' && Number.isFinite(value)
    case 'integer':
      return typeof value === 'number' && Number.isInteger(value)
    default:
      return false
  }
}

function walkForResourceUri(value: unknown, seen: Set<object>): string | null {
  if (!value || typeof value !== 'object') return null
  if (seen.has(value as object)) return null
  seen.add(value as object)
  if (Array.isArray(value)) {
    for (const item of value) {
      const found = walkForResourceUri(item, seen)
      if (found) return found
    }
    return null
  }
  const obj = value as Record<string, unknown>
  const meta = obj._meta
  if (meta && typeof meta === 'object' && !Array.isArray(meta)) {
    const ui = (meta as Record<string, unknown>).ui
    if (ui && typeof ui === 'object' && !Array.isArray(ui)) {
      const uri = (ui as Record<string, unknown>).resourceUri
      if (typeof uri === 'string' && uri.length > 0) return uri
    }
  }
  for (const nested of Object.values(obj)) {
    const found = walkForResourceUri(nested, seen)
    if (found) return found
  }
  return null
}

type WhenToken =
  | { kind: 'ident'; value: string }
  | { kind: 'string'; value: string }
  | { kind: 'number'; value: number }
  | { kind: 'boolean'; value: boolean }
  | { kind: 'op'; value: '==' | '!=' | '&&' | '||' | '!' | '(' | ')' }

function tokenizeWhen(input: string): WhenToken[] {
  const tokens: WhenToken[] = []
  let i = 0
  while (i < input.length) {
    const ch = input[i]!
    if (/\s/.test(ch)) {
      i += 1
      continue
    }
    if (ch === '(' || ch === ')') {
      tokens.push({ kind: 'op', value: ch })
      i += 1
      continue
    }
    if (ch === '!' && input[i + 1] !== '=') {
      tokens.push({ kind: 'op', value: '!' })
      i += 1
      continue
    }
    if (ch === '=' && input[i + 1] === '=') {
      tokens.push({ kind: 'op', value: '==' })
      i += 2
      continue
    }
    if (ch === '!' && input[i + 1] === '=') {
      tokens.push({ kind: 'op', value: '!=' })
      i += 2
      continue
    }
    if (ch === '&' && input[i + 1] === '&') {
      tokens.push({ kind: 'op', value: '&&' })
      i += 2
      continue
    }
    if (ch === '|' && input[i + 1] === '|') {
      tokens.push({ kind: 'op', value: '||' })
      i += 2
      continue
    }
    if (ch === '"' || ch === "'") {
      const quote = ch
      i += 1
      let value = ''
      while (i < input.length && input[i] !== quote) {
        if (input[i] === '\\' && i + 1 < input.length) {
          value += input[i + 1]
          i += 2
          continue
        }
        value += input[i]
        i += 1
      }
      if (input[i] !== quote) throw new Error('unterminated string')
      i += 1
      tokens.push({ kind: 'string', value })
      continue
    }
    if (/[0-9]/.test(ch) || (ch === '.' && /[0-9]/.test(input[i + 1] ?? ''))) {
      let raw = ''
      while (i < input.length && /[0-9.]/.test(input[i]!)) {
        raw += input[i]
        i += 1
      }
      const value = Number(raw)
      if (!Number.isFinite(value)) throw new Error('bad number')
      tokens.push({ kind: 'number', value })
      continue
    }
    if (/[A-Za-z_]/.test(ch)) {
      let raw = ''
      // Allow dotted context keys such as `attachment.ext` / `attachment.mime`.
      while (i < input.length && /[A-Za-z0-9_.]/.test(input[i]!)) {
        raw += input[i]
        i += 1
      }
      if (raw === 'true') tokens.push({ kind: 'boolean', value: true })
      else if (raw === 'false') tokens.push({ kind: 'boolean', value: false })
      else tokens.push({ kind: 'ident', value: raw })
      continue
    }
    throw new Error(`unexpected character ${ch}`)
  }
  return tokens
}

class WhenParser {
  private index = 0
  private depth = 0
  private readonly tokens: WhenToken[]
  private readonly ctx: WhenContext

  constructor(tokens: WhenToken[], ctx: WhenContext) {
    this.tokens = tokens
    this.ctx = ctx
  }

  private enter(): void {
    this.depth += 1
    if (this.depth > MAX_WHEN_DEPTH) throw new Error('when nesting depth limit exceeded')
  }

  private leave(): void {
    this.depth -= 1
  }

  atEnd(): boolean {
    return this.index >= this.tokens.length
  }

  parseExpression(): boolean {
    return this.parseOr()
  }

  private parseOr(): boolean {
    let left = this.parseAnd()
    while (this.matchOp('||')) {
      const right = this.parseAnd()
      left = left || right
    }
    return left
  }

  private parseAnd(): boolean {
    let left = this.parseUnary()
    while (this.matchOp('&&')) {
      const right = this.parseUnary()
      left = left && right
    }
    return left
  }

  private parseUnary(): boolean {
    if (this.matchOp('!')) {
      this.enter()
      try {
        return !this.parseUnary()
      } finally {
        this.leave()
      }
    }
    return this.parsePrimary()
  }

  private parsePrimary(): boolean {
    if (this.matchOp('(')) {
      this.enter()
      try {
        const value = this.parseExpression()
        if (!this.matchOp(')')) throw new Error('expected )')
        return value
      } finally {
        this.leave()
      }
    }
    const left = this.parseOperand()
    if (this.matchOp('==')) {
      const right = this.parseOperand()
      return Object.is(left, right)
    }
    if (this.matchOp('!=')) {
      const right = this.parseOperand()
      return !Object.is(left, right)
    }
    if (typeof left === 'boolean') return left
    throw new Error('expected comparison')
  }

  private parseOperand(): string | number | boolean | undefined {
    const token = this.tokens[this.index]
    if (!token) throw new Error('unexpected end')
    this.index += 1
    if (token.kind === 'string' || token.kind === 'number' || token.kind === 'boolean') return token.value
    if (token.kind === 'ident') return this.lookup(token.value)
    throw new Error('expected operand')
  }

  private lookup(name: string): string | number | boolean | undefined {
    if (name === 'chatKind') return this.ctx.chatKind
    if (name === 'conversation.isGroup') return this.ctx.chatKind === 'group'
    if (name === 'messageRole' || name === 'message.role') return this.ctx.messageRole
    if (name === 'hasSelection' || name === 'selection.nonEmpty') return Boolean(this.ctx.hasSelection)
    if (name === 'message.hasAttachments') return Boolean(this.ctx.hasAttachments)
    if (name === 'fileExt' || name === 'attachment.ext') return this.ctx.fileExt
    if (name === 'attachment.mime') return this.ctx.attachmentMime
    if (name === 'botId') return this.ctx.botId
    if (name === 'platform') return this.ctx.platform
    throw new Error(`unknown identifier ${name}`)
  }

  private matchOp(op: '==' | '!=' | '&&' | '||' | '!' | '(' | ')'): boolean {
    const token = this.tokens[this.index]
    if (token?.kind === 'op' && token.value === op) {
      this.index += 1
      return true
    }
    return false
  }
}
