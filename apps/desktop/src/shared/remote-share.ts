import { isUnknownMethodError } from './host-error.ts'
import type { Network } from './network.ts'

export const MAX_ALLOWED_PEERS = 64
export const MAX_SHARED_SERVERS = 64
export const MAX_TOOLS_PER_RULE = 128
export const MAX_SHARED_SKILLS = 128

export const MAX_PEER_ID_LEN = 128
export const MAX_SERVER_ID_LEN = 128
export const MAX_TOOL_NAME_LEN = 256
export const MAX_SKILL_ID_LEN = 64

export interface SharedMcpServerRule {
  serverId: string
  allowedTools: string[]
  readOnlyTools: string[]
}

export interface RemoteSharePolicy {
  enabled: boolean
  allowedPeers: string[]
  sharedMcpServers: SharedMcpServerRule[]
  sharedSkills: string[]
}

export interface SetRemoteSharePolicyPatch {
  enabled?: boolean
  allowedPeers?: string[]
  sharedMcpServers?: SharedMcpServerRule[]
  sharedSkills?: string[]
}

export interface SkillMirrorMeta {
  skillId: string
  computer: string
  virtualId: string
  name: string
  description: string
  source: string
  sha256: string
  sizeBytes: number
  fetchedAtMs: number
  localCollision: boolean
}

export interface CachedRemoteSkill extends SkillMirrorMeta {
  markdown: string
  body: string
}

export interface RemoteSharePolicyResponse {
  policy: RemoteSharePolicy
  mirrors: SkillMirrorMeta[]
  cachedSkills: CachedRemoteSkill[]
}

export interface SetRemoteSharePolicyResponse {
  policy: RemoteSharePolicy
}

export interface SharedMcpToolAnnotations {
  readOnlyHint: boolean
  destructiveHint: boolean
  idempotentHint?: boolean
  openWorldHint?: boolean
}

export interface SharedMcpToolListing {
  virtualName: string
  virtualToolName: string
  serverId: string
  computer: string
  name: string
  description: string
  inputSchema: Record<string, unknown>
  annotations: SharedMcpToolAnnotations
}

export interface SharedMcpServerListing {
  virtualName: string
  serverId: string
  computer: string
  name: string
  description: string
  tools: SharedMcpToolListing[]
}

export interface SkippedPeer {
  computer: string
  error: string
}

export interface RemoteSharedMcpToolsResponse {
  servers: SharedMcpServerListing[]
  tools: SharedMcpToolListing[]
  skippedPeers: SkippedPeer[]
}

export interface SharedSkillListing {
  id: string
  virtualId: string
  computer: string
  name: string
  description: string
  source: string
  sha256: string
  sizeBytes: number
  localCollision: boolean
  readOnly: boolean
}

export interface RemoteSharedSkillsResponse {
  skills: SharedSkillListing[]
  skippedPeers: SkippedPeer[]
}

export interface RemoteSharedSkillContent {
  id: string
  virtualId: string
  computer: string
  name: string
  description: string
  source: string
  sha256: string
  sizeBytes: number
  markdown: string
  body: string
  redacted: boolean
  cached: boolean
  localCollision: boolean
  readOnly: boolean
}

export interface RemoteShareAuditEntry {
  atMs: number
  peerId: string
  peerName: string
  callerAgent: string
  op: string
  serverId?: string
  toolName?: string
  skillId?: string
  outcome: string
  errorCode?: string
  durationMs: number
  redacted: boolean
}

export interface RemoteShareAuditResponse {
  entries: RemoteShareAuditEntry[]
}

export type ValidationErrorCode =
  | 'empty'
  | 'tooLong'
  | 'invalidChars'
  | 'pathTraversal'
  | 'limitExceeded'

export type ValidationResult<T> =
  | { ok: true; value: T }
  | { ok: false; code: ValidationErrorCode; detail?: string }

export interface NetworkPeerChoice {
  id: string
  name: string
  networkName: string | null
  online: boolean
  selected: boolean
  configuredOnly: boolean
}

export interface ShareableConnectorCandidate {
  id: string
  name: string
  kind: string
  auth?: string | null
}

export interface SharedMcpServerRow {
  serverId: string
  name: string
  detail: string
  installed: boolean
  signedOut: boolean
  rule: SharedMcpServerRule | null
}

export interface RemoteShareAsyncChannels {
  computerId: string
  policyLoadSeq: number
  policySaveSeq: number
  catalogSeq: number
  browseSeq: number
  previewSeq: number
  auditSeq: number
}

export type RemoteShareAsyncChannel =
  | 'policyLoadSeq'
  | 'policySaveSeq'
  | 'catalogSeq'
  | 'browseSeq'
  | 'previewSeq'
  | 'auditSeq'

export interface RemoteShareOpToken {
  computerId: string
  seq: number
}

const utf8Encoder = new TextEncoder()

/** Returns UTF-8 encoded byte length matching Rust `str::len()`. */
export function utf8ByteLength(value: string): number {
  return utf8Encoder.encode(value).byteLength
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === 'object' && value !== null && !Array.isArray(value)
}

function nonNegInt(value: unknown): number | null {
  return typeof value === 'number' && Number.isFinite(value) && value >= 0 ? Math.trunc(value) : null
}

function finiteInt(value: unknown): number | null {
  return typeof value === 'number' && Number.isFinite(value) ? Math.trunc(value) : null
}

function optionalString(value: unknown): string | undefined | null {
  if (value === undefined || value === null) return undefined
  return typeof value === 'string' ? value : null
}

function optionalBool(value: unknown): boolean | undefined | null {
  if (value === undefined || value === null) return undefined
  return typeof value === 'boolean' ? value : null
}

function parseStringArray(value: unknown): string[] | null {
  if (!Array.isArray(value)) return null
  const out: string[] = []
  for (const item of value) {
    if (typeof item !== 'string') return null
    out.push(item)
  }
  return out
}

function hasControlOrNull(value: string): boolean {
  for (let i = 0; i < value.length; i++) {
    const code = value.charCodeAt(i)
    if (code <= 0x1f || (code >= 0x7f && code <= 0x9f)) {
      return true
    }
  }
  return false
}

function hasPathEscapeOrSlash(value: string): boolean {
  return value.includes('..') || value.includes('/') || value.includes('\\')
}

function parseSharedMcpServerRule(raw: unknown): SharedMcpServerRule | null {
  if (!isRecord(raw) || typeof raw.serverId !== 'string') return null
  const allowedTools = raw.allowedTools === undefined ? [] : parseStringArray(raw.allowedTools)
  const readOnlyTools = raw.readOnlyTools === undefined ? [] : parseStringArray(raw.readOnlyTools)
  if (!allowedTools || !readOnlyTools) return null
  return {
    serverId: raw.serverId,
    allowedTools,
    readOnlyTools,
  }
}

function parseSkillMirrorMeta(raw: unknown): SkillMirrorMeta | null {
  if (!isRecord(raw)) return null
  const sizeBytes = nonNegInt(raw.sizeBytes)
  const fetchedAtMs = finiteInt(raw.fetchedAtMs)
  if (
    typeof raw.skillId !== 'string' ||
    typeof raw.computer !== 'string' ||
    typeof raw.virtualId !== 'string' ||
    typeof raw.name !== 'string' ||
    typeof raw.description !== 'string' ||
    typeof raw.source !== 'string' ||
    typeof raw.sha256 !== 'string' ||
    sizeBytes === null ||
    fetchedAtMs === null ||
    typeof raw.localCollision !== 'boolean'
  ) {
    return null
  }
  return {
    skillId: raw.skillId,
    computer: raw.computer,
    virtualId: raw.virtualId,
    name: raw.name,
    description: raw.description,
    source: raw.source,
    sha256: raw.sha256,
    sizeBytes,
    fetchedAtMs,
    localCollision: raw.localCollision,
  }
}

function parseCachedRemoteSkill(raw: unknown): CachedRemoteSkill | null {
  const meta = parseSkillMirrorMeta(raw)
  if (!meta || !isRecord(raw)) return null
  if (typeof raw.markdown !== 'string' || typeof raw.body !== 'string') return null
  return {
    ...meta,
    markdown: raw.markdown,
    body: raw.body,
  }
}

function parseSkippedPeer(raw: unknown): SkippedPeer | null {
  if (!isRecord(raw)) return null
  if (typeof raw.computer !== 'string' || typeof raw.error !== 'string') return null
  return { computer: raw.computer, error: raw.error }
}

function parseToolAnnotations(raw: unknown): SharedMcpToolAnnotations | null {
  if (!isRecord(raw)) return null
  if (typeof raw.readOnlyHint !== 'boolean' || typeof raw.destructiveHint !== 'boolean') return null
  const idempotentHint = optionalBool(raw.idempotentHint)
  const openWorldHint = optionalBool(raw.openWorldHint)
  if (idempotentHint === null || openWorldHint === null) return null
  return {
    readOnlyHint: raw.readOnlyHint,
    destructiveHint: raw.destructiveHint,
    ...(idempotentHint !== undefined ? { idempotentHint } : {}),
    ...(openWorldHint !== undefined ? { openWorldHint } : {}),
  }
}

function parseSharedMcpToolListing(raw: unknown): SharedMcpToolListing | null {
  if (!isRecord(raw)) return null
  if (
    typeof raw.virtualName !== 'string' ||
    typeof raw.virtualToolName !== 'string' ||
    typeof raw.serverId !== 'string' ||
    typeof raw.computer !== 'string' ||
    typeof raw.name !== 'string' ||
    typeof raw.description !== 'string'
  ) {
    return null
  }
  const annotations = parseToolAnnotations(raw.annotations)
  if (!annotations) return null
  let inputSchema: Record<string, unknown> = {}
  if (raw.inputSchema !== undefined && raw.inputSchema !== null) {
    if (!isRecord(raw.inputSchema)) return null
    inputSchema = raw.inputSchema
  }
  return {
    virtualName: raw.virtualName,
    virtualToolName: raw.virtualToolName,
    serverId: raw.serverId,
    computer: raw.computer,
    name: raw.name,
    description: raw.description,
    inputSchema,
    annotations,
  }
}

function parseSharedMcpServerListing(raw: unknown): SharedMcpServerListing | null {
  if (!isRecord(raw)) return null
  if (
    typeof raw.virtualName !== 'string' ||
    typeof raw.serverId !== 'string' ||
    typeof raw.computer !== 'string' ||
    typeof raw.name !== 'string' ||
    typeof raw.description !== 'string' ||
    !Array.isArray(raw.tools)
  ) {
    return null
  }
  const tools: SharedMcpToolListing[] = []
  for (const entry of raw.tools) {
    const parsed = parseSharedMcpToolListing(entry)
    if (!parsed) return null
    tools.push(parsed)
  }
  return {
    virtualName: raw.virtualName,
    serverId: raw.serverId,
    computer: raw.computer,
    name: raw.name,
    description: raw.description,
    tools,
  }
}

function parseSharedSkillListing(raw: unknown): SharedSkillListing | null {
  if (!isRecord(raw)) return null
  const sizeBytes = nonNegInt(raw.sizeBytes)
  if (
    typeof raw.id !== 'string' ||
    typeof raw.virtualId !== 'string' ||
    typeof raw.computer !== 'string' ||
    typeof raw.name !== 'string' ||
    typeof raw.description !== 'string' ||
    typeof raw.source !== 'string' ||
    typeof raw.sha256 !== 'string' ||
    sizeBytes === null ||
    typeof raw.localCollision !== 'boolean' ||
    typeof raw.readOnly !== 'boolean'
  ) {
    return null
  }
  return {
    id: raw.id,
    virtualId: raw.virtualId,
    computer: raw.computer,
    name: raw.name,
    description: raw.description,
    source: raw.source,
    sha256: raw.sha256,
    sizeBytes,
    localCollision: raw.localCollision,
    readOnly: raw.readOnly,
  }
}

function parseAuditEntry(raw: unknown): RemoteShareAuditEntry | null {
  if (!isRecord(raw)) return null
  const atMs = nonNegInt(raw.atMs)
  const durationMs = nonNegInt(raw.durationMs)
  const serverId = optionalString(raw.serverId)
  const toolName = optionalString(raw.toolName)
  const skillId = optionalString(raw.skillId)
  const errorCode = optionalString(raw.errorCode)
  if (
    atMs === null ||
    durationMs === null ||
    typeof raw.peerId !== 'string' ||
    typeof raw.peerName !== 'string' ||
    typeof raw.callerAgent !== 'string' ||
    typeof raw.op !== 'string' ||
    typeof raw.outcome !== 'string' ||
    typeof raw.redacted !== 'boolean' ||
    serverId === null ||
    toolName === null ||
    skillId === null ||
    errorCode === null
  ) {
    return null
  }
  return {
    atMs,
    peerId: raw.peerId,
    peerName: raw.peerName,
    callerAgent: raw.callerAgent,
    op: raw.op,
    ...(serverId !== undefined ? { serverId } : {}),
    ...(toolName !== undefined ? { toolName } : {}),
    ...(skillId !== undefined ? { skillId } : {}),
    outcome: raw.outcome,
    ...(errorCode !== undefined ? { errorCode } : {}),
    durationMs,
    redacted: raw.redacted,
  }
}

export function defaultRemoteSharePolicy(): RemoteSharePolicy {
  return {
    enabled: false,
    allowedPeers: [],
    sharedMcpServers: [],
    sharedSkills: [],
  }
}

/** Validates and normalizes a `RemoteSharePolicy` object from the host. */
export function parseRemoteSharePolicy(raw: unknown): RemoteSharePolicy | null {
  if (!isRecord(raw) || typeof raw.enabled !== 'boolean') return null
  const allowedPeers = parseStringArray(raw.allowedPeers)
  const sharedSkills = parseStringArray(raw.sharedSkills)
  if (!allowedPeers || !sharedSkills || !Array.isArray(raw.sharedMcpServers)) return null
  const sharedMcpServers: SharedMcpServerRule[] = []
  for (const item of raw.sharedMcpServers) {
    const parsed = parseSharedMcpServerRule(item)
    if (!parsed) return null
    sharedMcpServers.push(parsed)
  }
  return {
    enabled: raw.enabled,
    allowedPeers,
    sharedMcpServers,
    sharedSkills,
  }
}

/** Validates and normalizes a `remoteSharePolicy` response from the host. */
export function parseRemoteSharePolicyResponse(raw: unknown): RemoteSharePolicyResponse | null {
  if (!isRecord(raw)) return null
  const policy = parseRemoteSharePolicy(raw.policy)
  if (!policy || !Array.isArray(raw.mirrors) || !Array.isArray(raw.cachedSkills)) return null
  const mirrors: SkillMirrorMeta[] = []
  for (const item of raw.mirrors) {
    const parsed = parseSkillMirrorMeta(item)
    if (!parsed) return null
    mirrors.push(parsed)
  }
  const cachedSkills: CachedRemoteSkill[] = []
  for (const item of raw.cachedSkills) {
    const parsed = parseCachedRemoteSkill(item)
    if (!parsed) return null
    cachedSkills.push(parsed)
  }
  return { policy, mirrors, cachedSkills }
}

/** Validates and normalizes a `setRemoteSharePolicy` response from the host. */
export function parseSetRemoteSharePolicyResponse(raw: unknown): SetRemoteSharePolicyResponse | null {
  if (!isRecord(raw)) return null
  const policy = parseRemoteSharePolicy(raw.policy)
  return policy ? { policy } : null
}

/** Validates and normalizes a `remoteSharedMcpTools` response from the host. */
export function parseRemoteSharedMcpToolsResponse(raw: unknown): RemoteSharedMcpToolsResponse | null {
  if (!isRecord(raw)) return null
  if (!Array.isArray(raw.servers) || !Array.isArray(raw.tools) || !Array.isArray(raw.skippedPeers)) return null
  const servers: SharedMcpServerListing[] = []
  for (const item of raw.servers) {
    const parsed = parseSharedMcpServerListing(item)
    if (!parsed) return null
    servers.push(parsed)
  }
  const tools: SharedMcpToolListing[] = []
  for (const item of raw.tools) {
    const parsed = parseSharedMcpToolListing(item)
    if (!parsed) return null
    tools.push(parsed)
  }
  const skippedPeers: SkippedPeer[] = []
  for (const item of raw.skippedPeers) {
    const parsed = parseSkippedPeer(item)
    if (!parsed) return null
    skippedPeers.push(parsed)
  }
  return { servers, tools, skippedPeers }
}

/** Validates and normalizes a `remoteSharedSkills` response from the host. */
export function parseRemoteSharedSkillsResponse(raw: unknown): RemoteSharedSkillsResponse | null {
  if (!isRecord(raw) || !Array.isArray(raw.skills) || !Array.isArray(raw.skippedPeers)) return null
  const skills: SharedSkillListing[] = []
  for (const item of raw.skills) {
    const parsed = parseSharedSkillListing(item)
    if (!parsed) return null
    skills.push(parsed)
  }
  const skippedPeers: SkippedPeer[] = []
  for (const item of raw.skippedPeers) {
    const parsed = parseSkippedPeer(item)
    if (!parsed) return null
    skippedPeers.push(parsed)
  }
  return { skills, skippedPeers }
}

/** Validates and normalizes a `remoteSharedSkillRead` response from the host. */
export function parseRemoteSharedSkillContent(raw: unknown): RemoteSharedSkillContent | null {
  if (!isRecord(raw)) return null
  const sizeBytes = nonNegInt(raw.sizeBytes)
  if (
    typeof raw.id !== 'string' ||
    typeof raw.virtualId !== 'string' ||
    typeof raw.computer !== 'string' ||
    typeof raw.name !== 'string' ||
    typeof raw.description !== 'string' ||
    typeof raw.source !== 'string' ||
    typeof raw.sha256 !== 'string' ||
    sizeBytes === null ||
    typeof raw.markdown !== 'string' ||
    typeof raw.body !== 'string' ||
    typeof raw.redacted !== 'boolean' ||
    typeof raw.cached !== 'boolean' ||
    typeof raw.localCollision !== 'boolean' ||
    typeof raw.readOnly !== 'boolean'
  ) {
    return null
  }
  return {
    id: raw.id,
    virtualId: raw.virtualId,
    computer: raw.computer,
    name: raw.name,
    description: raw.description,
    source: raw.source,
    sha256: raw.sha256,
    sizeBytes,
    markdown: raw.markdown,
    body: raw.body,
    redacted: raw.redacted,
    cached: raw.cached,
    localCollision: raw.localCollision,
    readOnly: raw.readOnly,
  }
}

/** Validates and normalizes a `remoteShareAudit` response from the host. */
export function parseRemoteShareAuditResponse(raw: unknown): RemoteShareAuditResponse | null {
  if (!isRecord(raw) || !Array.isArray(raw.entries)) return null
  const entries: RemoteShareAuditEntry[] = []
  for (const item of raw.entries) {
    const parsed = parseAuditEntry(item)
    if (!parsed) return null
    entries.push(parsed)
  }
  return { entries }
}

/** Validates a peer identifier matching backend `parse_allowed_peers` rules. */
export function validatePeerIdentifier(raw: string): ValidationResult<string> {
  if (hasControlOrNull(raw)) return { ok: false, code: 'invalidChars', detail: raw }
  const trimmed = raw.trim()
  if (!trimmed) return { ok: false, code: 'empty' }
  if (utf8ByteLength(trimmed) > MAX_PEER_ID_LEN) return { ok: false, code: 'tooLong', detail: trimmed }
  if (hasPathEscapeOrSlash(trimmed)) return { ok: false, code: 'pathTraversal', detail: trimmed }
  if (trimmed.includes('@') || /\s/.test(trimmed)) return { ok: false, code: 'invalidChars', detail: trimmed }
  return { ok: true, value: trimmed }
}

/** Validates an MCP server ID matching backend `validate_server_id_str` plus `@` rejection. */
export function validateServerId(raw: string): ValidationResult<string> {
  if (hasControlOrNull(raw)) return { ok: false, code: 'invalidChars', detail: raw }
  const trimmed = raw.trim()
  if (!trimmed) return { ok: false, code: 'empty' }
  if (utf8ByteLength(trimmed) > MAX_SERVER_ID_LEN) return { ok: false, code: 'tooLong', detail: trimmed }
  if (hasPathEscapeOrSlash(trimmed)) return { ok: false, code: 'pathTraversal', detail: trimmed }
  if (trimmed.includes('@')) return { ok: false, code: 'invalidChars', detail: trimmed }
  return { ok: true, value: trimmed }
}

/** Validates an MCP tool name matching backend `parse_tool_list` (rejects empty, control chars/`\0`, and >256 UTF-8 bytes; allows `/` and `@`). */
export function validateToolName(raw: string): ValidationResult<string> {
  if (hasControlOrNull(raw)) return { ok: false, code: 'invalidChars', detail: raw }
  const trimmed = raw.trim()
  if (!trimmed) return { ok: false, code: 'empty' }
  if (utf8ByteLength(trimmed) > MAX_TOOL_NAME_LEN) return { ok: false, code: 'tooLong', detail: trimmed }
  return { ok: true, value: trimmed }
}

/** Validates a skill ID matching backend `market::validate_skill_id` and path confinement rules. */
export function validateSkillId(raw: string): ValidationResult<string> {
  if (hasControlOrNull(raw)) return { ok: false, code: 'invalidChars', detail: raw }
  const trimmed = raw.trim()
  if (!trimmed) return { ok: false, code: 'empty' }
  if (utf8ByteLength(trimmed) > MAX_SKILL_ID_LEN) return { ok: false, code: 'tooLong', detail: trimmed }
  if (hasPathEscapeOrSlash(trimmed)) return { ok: false, code: 'pathTraversal', detail: trimmed }
  if (trimmed.includes('@') || !/^[a-z0-9_][a-z0-9_-]*$/.test(trimmed)) {
    return { ok: false, code: 'invalidChars', detail: trimmed }
  }
  return { ok: true, value: trimmed }
}

/** Validates, deduplicates (case-insensitively), and caps `allowedPeers` at `MAX_ALLOWED_PEERS`. */
export function normalizeAllowedPeers(peers: readonly string[]): ValidationResult<string[]> {
  const out: string[] = []
  const seen = new Set<string>()
  for (const raw of peers) {
    const check = validatePeerIdentifier(raw)
    if (!check.ok) return check
    const key = check.value.toLowerCase()
    if (!seen.has(key)) {
      if (out.length >= MAX_ALLOWED_PEERS) {
        return { ok: false, code: 'limitExceeded', detail: String(MAX_ALLOWED_PEERS) }
      }
      seen.add(key)
      out.push(check.value)
    }
  }
  return { ok: true, value: out }
}

/** Validates, deduplicates, and caps a tool allowlist at `MAX_TOOLS_PER_RULE`. */
export function normalizeToolNameList(tools: readonly string[]): ValidationResult<string[]> {
  const out: string[] = []
  const seen = new Set<string>()
  for (const raw of tools) {
    const check = validateToolName(raw)
    if (!check.ok) return check
    if (!seen.has(check.value)) {
      if (out.length >= MAX_TOOLS_PER_RULE) {
        return { ok: false, code: 'limitExceeded', detail: String(MAX_TOOLS_PER_RULE) }
      }
      seen.add(check.value)
      out.push(check.value)
    }
  }
  return { ok: true, value: out }
}

/** Parses comma-, semicolon-, or newline-separated tool names with strict validation and dedup. */
export function parseToolNameListInput(text: string): ValidationResult<string[]> {
  const tokens = text
    .split(/[,\r\n;]+/)
    .map((segment) => segment.trim())
    .filter((segment) => segment.length > 0)
  return normalizeToolNameList(tokens)
}

export function formatToolNameList(tools: readonly string[]): string {
  return tools.join(', ')
}

/** Validates, deduplicates, and caps `sharedMcpServers` at `MAX_SHARED_SERVERS`. */
export function normalizeSharedMcpServers(rules: readonly SharedMcpServerRule[]): ValidationResult<SharedMcpServerRule[]> {
  const out: SharedMcpServerRule[] = []
  const seen = new Set<string>()
  for (const rule of rules) {
    const idCheck = validateServerId(rule.serverId)
    if (!idCheck.ok) return idCheck
    if (seen.has(idCheck.value)) continue
    if (out.length >= MAX_SHARED_SERVERS) {
      return { ok: false, code: 'limitExceeded', detail: String(MAX_SHARED_SERVERS) }
    }
    const allowedCheck = normalizeToolNameList(rule.allowedTools)
    if (!allowedCheck.ok) return allowedCheck
    const readOnlyCheck = normalizeToolNameList(rule.readOnlyTools)
    if (!readOnlyCheck.ok) return readOnlyCheck
    seen.add(idCheck.value)
    out.push({
      serverId: idCheck.value,
      allowedTools: allowedCheck.value,
      readOnlyTools: readOnlyCheck.value,
    })
  }
  return { ok: true, value: out }
}

/** Validates, deduplicates, and caps `sharedSkills` at `MAX_SHARED_SKILLS`. */
export function normalizeSharedSkills(skills: readonly string[]): ValidationResult<string[]> {
  const out: string[] = []
  const seen = new Set<string>()
  for (const raw of skills) {
    const check = validateSkillId(raw)
    if (!check.ok) return check
    if (!seen.has(check.value)) {
      if (out.length >= MAX_SHARED_SKILLS) {
        return { ok: false, code: 'limitExceeded', detail: String(MAX_SHARED_SKILLS) }
      }
      seen.add(check.value)
      out.push(check.value)
    }
  }
  return { ok: true, value: out }
}

export function setPolicyEnabled(policy: RemoteSharePolicy, enabled: boolean): RemoteSharePolicy {
  return { ...policy, enabled }
}

export function toggleAllowedPeer(policy: RemoteSharePolicy, peer: string): ValidationResult<RemoteSharePolicy> {
  const trimmed = peer.trim()
  const lower = trimmed.toLowerCase()
  const matches = (entry: string) =>
    entry === peer || (trimmed.length > 0 && entry.trim().toLowerCase() === lower)
  if (policy.allowedPeers.some(matches)) {
    return {
      ok: true,
      value: {
        ...policy,
        allowedPeers: policy.allowedPeers.filter((entry) => !matches(entry)),
      },
    }
  }
  return addAllowedPeer(policy, peer)
}

export function addAllowedPeer(policy: RemoteSharePolicy, peer: string): ValidationResult<RemoteSharePolicy> {
  const check = validatePeerIdentifier(peer)
  if (!check.ok) return check
  const key = check.value.toLowerCase()
  if (policy.allowedPeers.some((entry) => entry.trim().toLowerCase() === key)) {
    return { ok: true, value: policy }
  }
  if (policy.allowedPeers.length >= MAX_ALLOWED_PEERS) {
    return { ok: false, code: 'limitExceeded', detail: String(MAX_ALLOWED_PEERS) }
  }
  return {
    ok: true,
    value: {
      ...policy,
      allowedPeers: [...policy.allowedPeers, check.value],
    },
  }
}

export function removeAllowedPeer(policy: RemoteSharePolicy, peer: string): RemoteSharePolicy {
  const trimmed = peer.trim()
  const lower = trimmed.toLowerCase()
  return {
    ...policy,
    allowedPeers: policy.allowedPeers.filter(
      (entry) => entry !== peer && !(trimmed.length > 0 && entry.trim().toLowerCase() === lower),
    ),
  }
}

export function toggleSharedMcpServer(policy: RemoteSharePolicy, serverId: string): ValidationResult<RemoteSharePolicy> {
  const trimmed = serverId.trim()
  const matches = (rule: SharedMcpServerRule) =>
    rule.serverId === serverId || (trimmed.length > 0 && rule.serverId === trimmed)
  if (policy.sharedMcpServers.some(matches)) {
    return {
      ok: true,
      value: {
        ...policy,
        sharedMcpServers: policy.sharedMcpServers.filter((rule) => !matches(rule)),
      },
    }
  }
  const check = validateServerId(serverId)
  if (!check.ok) return check
  if (policy.sharedMcpServers.length >= MAX_SHARED_SERVERS) {
    return { ok: false, code: 'limitExceeded', detail: String(MAX_SHARED_SERVERS) }
  }
  return {
    ok: true,
    value: {
      ...policy,
      sharedMcpServers: [
        ...policy.sharedMcpServers,
        { serverId: check.value, allowedTools: [], readOnlyTools: [] },
      ],
    },
  }
}

export function updateSharedMcpServerRule(
  policy: RemoteSharePolicy,
  serverId: string,
  patch: { allowedTools?: readonly string[]; readOnlyTools?: readonly string[] },
): ValidationResult<RemoteSharePolicy> {
  const idCheck = validateServerId(serverId)
  if (!idCheck.ok) return idCheck
  const current = policy.sharedMcpServers.find((rule) => rule.serverId === idCheck.value)
  if (!current) {
    return { ok: false, code: 'empty', detail: idCheck.value }
  }
  const allowedCheck = patch.allowedTools !== undefined
    ? normalizeToolNameList(patch.allowedTools)
    : { ok: true as const, value: current.allowedTools }
  if (!allowedCheck.ok) return allowedCheck
  const readOnlyCheck = patch.readOnlyTools !== undefined
    ? normalizeToolNameList(patch.readOnlyTools)
    : { ok: true as const, value: current.readOnlyTools }
  if (!readOnlyCheck.ok) return readOnlyCheck

  const nextRule: SharedMcpServerRule = {
    serverId: idCheck.value,
    allowedTools: allowedCheck.value,
    readOnlyTools: readOnlyCheck.value,
  }
  return {
    ok: true,
    value: {
      ...policy,
      sharedMcpServers: policy.sharedMcpServers.map((rule) => (rule.serverId === idCheck.value ? nextRule : rule)),
    },
  }
}

export function toggleSharedSkill(policy: RemoteSharePolicy, skillId: string): ValidationResult<RemoteSharePolicy> {
  const trimmed = skillId.trim()
  const matches = (id: string) => id === skillId || (trimmed.length > 0 && id === trimmed)
  if (policy.sharedSkills.some(matches)) {
    return {
      ok: true,
      value: {
        ...policy,
        sharedSkills: policy.sharedSkills.filter((id) => !matches(id)),
      },
    }
  }
  const check = validateSkillId(skillId)
  if (!check.ok) return check
  if (policy.sharedSkills.length >= MAX_SHARED_SKILLS) {
    return { ok: false, code: 'limitExceeded', detail: String(MAX_SHARED_SKILLS) }
  }
  return {
    ok: true,
    value: {
      ...policy,
      sharedSkills: [...policy.sharedSkills, check.value],
    },
  }
}

export function hasConfiguredRemoteShareEntries(policy: RemoteSharePolicy): boolean {
  return (
    policy.allowedPeers.length > 0 ||
    policy.sharedMcpServers.length > 0 ||
    policy.sharedSkills.length > 0
  )
}

export function shouldExpandRemoteShareConfig(policy: RemoteSharePolicy): boolean {
  return policy.enabled || hasConfiguredRemoteShareEntries(policy)
}

/** Ensures an async response still belongs to the currently active computer and request sequence. */
export function isRemoteShareTargetMatch(
  expectedComputerId: string,
  currentComputerId: string,
  expectedSeq: number,
  currentSeq: number,
): boolean {
  return expectedComputerId === currentComputerId && expectedSeq === currentSeq
}

export function createRemoteShareAsyncChannels(computerId: string): RemoteShareAsyncChannels {
  return {
    computerId,
    policyLoadSeq: 0,
    policySaveSeq: 0,
    catalogSeq: 0,
    browseSeq: 0,
    previewSeq: 0,
    auditSeq: 0,
  }
}

/** Increments one independent channel sequence without invalidating other concurrent channels. */
export function beginRemoteShareOp(
  channels: RemoteShareAsyncChannels,
  channel: RemoteShareAsyncChannel,
): RemoteShareOpToken {
  const seq = channels[channel] + 1
  channels[channel] = seq
  return { computerId: channels.computerId, seq }
}

/** Invalidates every in-flight channel (e.g. on computer switch, transport change, or `!manageable`). */
export function invalidateAllRemoteShareOps(
  channels: RemoteShareAsyncChannels,
  nextComputerId?: string,
): void {
  if (nextComputerId !== undefined) {
    channels.computerId = nextComputerId
  }
  channels.policyLoadSeq += 1
  channels.policySaveSeq += 1
  channels.catalogSeq += 1
  channels.browseSeq += 1
  channels.previewSeq += 1
  channels.auditSeq += 1
}

export function isRemoteShareOpCurrent(
  channels: RemoteShareAsyncChannels,
  channel: RemoteShareAsyncChannel,
  token: RemoteShareOpToken,
  manageable = true,
): boolean {
  return manageable && isRemoteShareTargetMatch(token.computerId, channels.computerId, token.seq, channels[channel])
}

/**
 * Builds selectable MCP server rows for `RemoteShareCard`:
 * - Excludes `composio` connectors because host `load_connectors_for_share` only loads `market::connectors`.
 * - Preserves any already-saved rule missing from local shareable connectors so the user can still uncheck it.
 */
export function buildSharedMcpServerRows(
  connectors: readonly ShareableConnectorCandidate[],
  sharedMcpServers: readonly SharedMcpServerRule[],
): SharedMcpServerRow[] {
  const rulesById = new Map(sharedMcpServers.map((rule) => [rule.serverId, rule]))
  const seen = new Set<string>()
  const rows: SharedMcpServerRow[] = []

  for (const connector of connectors) {
    if (connector.kind.toLowerCase() === 'composio') continue
    seen.add(connector.id)
    rows.push({
      serverId: connector.id,
      name: connector.name,
      detail: `${connector.id} · ${connector.kind}`,
      installed: true,
      signedOut: connector.auth === 'signedOut',
      rule: rulesById.get(connector.id) ?? null,
    })
  }

  for (const rule of sharedMcpServers) {
    if (seen.has(rule.serverId)) continue
    rows.push({
      serverId: rule.serverId,
      name: rule.serverId,
      detail: rule.serverId,
      installed: false,
      signedOut: false,
      rule,
    })
  }

  return rows
}

/** Whether a computer's section in Settings → Network should render visible heading/cards. */
export function shouldShowManagedNetworkSection(params: {
  isManaged: boolean
  ownNetworksCount: number
  assistantsCount: number
  joined: boolean
  remoteShareVisible: boolean
}): boolean {
  if (!params.isManaged) return true
  return params.ownNetworksCount > 0 || params.assistantsCount > 0 || (params.joined && params.remoteShareVisible)
}

export function isForbiddenError(error: unknown): boolean {
  if (!error || typeof error !== 'object') return false
  return 'status' in error && error.status === 403
}

/** True when `remoteShareAudit` is unavailable (non-local caller 403 or pre-feature host 404). */
export function isAuditUnavailableError(error: unknown): boolean {
  return isUnknownMethodError(error) || isForbiddenError(error)
}

/** Enumerates paired peer choices matching backend `peer_display_name`, keeping unknown saved entries removable. */
export function listNetworkPeerChoices(
  networks: readonly Network[],
  allowedPeers: readonly string[],
): NetworkPeerChoice[] {
  const multiNetwork = networks.length > 1
  const allowedLower = new Set(allowedPeers.map((entry) => entry.toLowerCase()))
  const seenIds = new Set<string>()
  const choices: NetworkPeerChoice[] = []

  for (const net of networks) {
    for (const computer of net.computers) {
      if (computer.me) continue
      const qualified = multiNetwork || computer.name.toLowerCase() === 'cloud'
      const id = qualified ? `${computer.name}.${net.name}` : computer.name
      const key = id.toLowerCase()
      if (seenIds.has(key)) continue
      seenIds.add(key)
      choices.push({
        id,
        name: computer.name,
        networkName: net.name,
        online: computer.online,
        selected: allowedLower.has(key),
        configuredOnly: false,
      })
    }
  }

  for (const saved of allowedPeers) {
    const key = saved.toLowerCase()
    if (seenIds.has(key)) continue
    seenIds.add(key)
    choices.push({
      id: saved,
      name: saved,
      networkName: null,
      online: false,
      selected: true,
      configuredOnly: true,
    })
  }

  return choices
}

/** Merges skipped-peer notices across discovery calls without duplicate computer entries. */
export function mergeSkippedPeers(...lists: readonly (readonly SkippedPeer[])[]): SkippedPeer[] {
  const seen = new Set<string>()
  const out: SkippedPeer[] = []
  for (const list of lists) {
    for (const entry of list) {
      const key = entry.computer.toLowerCase()
      if (seen.has(key)) continue
      seen.add(key)
      out.push(entry)
    }
  }
  return out
}

/** Maps a client-side `ValidationErrorCode` to a localized user-facing message key. */
export function validationErrorPhrase(code: ValidationErrorCode): string {
  switch (code) {
    case 'empty':
      return 'Value cannot be empty.'
    case 'tooLong':
      return 'Value is too long.'
    case 'pathTraversal':
      return "Value cannot contain path separators or '..'."
    case 'invalidChars':
      return 'Value contains invalid characters.'
    case 'limitExceeded':
      return 'Maximum limit reached.'
  }
}
