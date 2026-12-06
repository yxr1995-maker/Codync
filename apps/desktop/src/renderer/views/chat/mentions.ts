// The composer's `@` list: who or which workspace file it offers, and what picking one writes.
// The rules for who a message reaches are the host's: docs/features/groups-and-replies.md.
import type { Bot } from '../../../shared/models.ts'
import type { PreviewFile } from '../../../shared/preview.ts'
import { parseRemoteAddress } from '../../lib/remote-members.ts'

const MAX_QUERY = 80
export const MAX_FILE_MENTION_SUGGESTIONS = 30

export interface AtTrigger {
  start: number
  end: number
  rawQuery: string
  memberQuery: string | null
  fileQuery: string | null
}

export type AtSuggestion =
  | { kind: 'member'; member: Bot }
  | { kind: 'file'; file: PreviewFile }

/** How picking `member` writes its `@` token: `@name` unless another member shares the name and it has a remote address. */
export function mentionToken(member: Bot, members: Bot[] = []): string {
  const lower = member.name.trim().toLowerCase()
  const duplicate = members.some((m) => m.id !== member.id && m.name.trim().toLowerCase() === lower)
  if ((duplicate || /\s/.test(member.name.trim())) && parseRemoteAddress(member.id)) {
    return member.id
  }
  return member.name
}

/**
 * The active `@` trigger ending at `caret`, if any:
 * - begins at start of line/draft or immediately after whitespace (never `mail@host`);
 * - never begins with whitespace (`@ ` is ordinary text) and never crosses lines (`\n`);
 * - for files, unquoted queries stop on whitespace while quoted `@"my doc` matches paths with spaces until closed.
 */
export function atTrigger(draft: string, caret: number, members: Bot[] = []): AtTrigger | null {
  if (caret < 1 || caret > draft.length) return null
  if (/\S/.test(draft[caret] ?? ' ')) return null
  const before = draft.slice(0, caret)
  const lineStart = before.lastIndexOf('\n') + 1
  const line = before.slice(lineStart)
  let atInLine = -1
  for (const m of line.matchAll(/(?:^|\s)@/g)) {
    atInLine = (m.index ?? 0) + (m[0].length - 1)
  }
  if (atInLine < 0) return null
  const start = lineStart + atInLine
  const raw = before.slice(start + 1)
  if (/^\s|\n/.test(raw) || raw.length > MAX_QUERY) return null
  const lower = raw.toLowerCase()
  const closedByMember = members.some((m) => lower === `${m.name.toLowerCase()} ` || lower === `${m.id.toLowerCase()} `)
  const memberQuery = members.length > 0 && !closedByMember ? lower : null
  let fileQuery: string | null = null
  if (raw.startsWith('"')) {
    const inner = raw.slice(1)
    if (!inner.includes('"')) fileQuery = inner.toLowerCase()
  } else if (!/\s/.test(raw)) {
    fileQuery = lower
  }
  if (memberQuery === null && fileQuery === null) return null
  return { start, end: caret, rawQuery: raw, memberQuery, fileQuery }
}

/**
 * The `@partial` being typed at the end of the draft, lowercased, if any. A member's full name (or `@id`) and
 * its space end it, so the next Return sends instead of offering a longer name that holds this one.
 */
function mentionQuery(draft: string, members: Bot[]): string | null {
  return atTrigger(draft, draft.length, members)?.memberQuery ?? null
}

function matchingMembers(query: string, members: Bot[]): Bot[] {
  return members.filter((m) => {
    if (m.name.toLowerCase().includes(query)) return true
    return parseRemoteAddress(m.id) !== null && m.id.toLowerCase().includes(query)
  })
}

/** The group's `members` whose name or remote address holds the `@partial` at the end of the draft. */
export function mentionSuggestions(draft: string, members: Bot[]): Bot[] {
  const query = mentionQuery(draft, members)
  if (query === null) return []
  return matchingMembers(query, members)
}

/**
 * Workspace files matching `query`, ranked strictly by:
 * 0. filename prefix,
 * 1. filename contains,
 * 2. relative path contains,
 * capped at `limit` (default 30).
 */
export function fileSuggestions(
  files: readonly PreviewFile[],
  query: string,
  limit = MAX_FILE_MENTION_SUGGESTIONS,
): PreviewFile[] {
  if (limit <= 0 || files.length === 0) return []
  const q = query.trim().toLowerCase()
  const ranked: Array<{ tier: number; nameLower: string; pathLower: string; file: PreviewFile }> = []
  for (const file of files) {
    const nameLower = file.name.toLowerCase()
    const pathLower = file.relativePath.toLowerCase()
    let tier = -1
    if (!q || nameLower.startsWith(q)) tier = 0
    else if (nameLower.includes(q)) tier = 1
    else if (pathLower.includes(q)) tier = 2
    if (tier >= 0) ranked.push({ tier, nameLower, pathLower, file })
  }
  ranked.sort((a, b) => {
    if (a.tier !== b.tier) return a.tier - b.tier
    if (a.nameLower !== b.nameLower) return a.nameLower < b.nameLower ? -1 : 1
    if (a.pathLower !== b.pathLower) return a.pathLower < b.pathLower ? -1 : 1
    return 0
  })
  return ranked.slice(0, limit).map((item) => item.file)
}

export function atSuggestionsForTrigger(
  trigger: AtTrigger | null,
  members: Bot[],
  files: readonly PreviewFile[],
): AtSuggestion[] {
  if (!trigger) return []
  const suggestions: AtSuggestion[] = []
  if (trigger.memberQuery !== null) {
    for (const member of matchingMembers(trigger.memberQuery, members)) {
      suggestions.push({ kind: 'member', member })
    }
  }
  if (trigger.fileQuery !== null) {
    for (const file of fileSuggestions(files, trigger.fileQuery)) {
      suggestions.push({ kind: 'file', file })
    }
  }
  return suggestions
}

/** Combined `@` suggestions at `caret`: group members first, then matching workspace files below. */
export function atSuggestions(
  draft: string,
  caret: number,
  members: Bot[],
  files: readonly PreviewFile[],
): AtSuggestion[] {
  return atSuggestionsForTrigger(atTrigger(draft, caret, members), members, files)
}

/** The draft with the `@partial` at its end replaced by `member`'s mention token, ready for the message. */
export function withMention(draft: string, member: Bot, members: Bot[] = []): string {
  return `${draft.slice(0, draft.lastIndexOf('@'))}@${mentionToken(member, members)} `
}

export function memberMentionInsert(
  draft: string,
  trigger: Pick<AtTrigger, 'end'>,
  member: Bot,
  members: Bot[] = [],
): string {
  const token = `@${mentionToken(member, members)}`
  return draft[trigger.end] === ' ' ? token : `${token} `
}

/** How picking `relativePath` formats its `@` token: `@"path with spaces"` when needed, otherwise `@path`. */
export function fileMentionToken(relativePath: string): string {
  return /\s/.test(relativePath) ? `@"${relativePath}"` : `@${relativePath}`
}

/** Text inserted for `trigger` when picking `relativePath`: adds a trailing space unless a single space already follows. */
export function fileMentionInsert(
  draft: string,
  trigger: Pick<AtTrigger, 'end'>,
  relativePath: string,
): string {
  const token = fileMentionToken(relativePath)
  return draft[trigger.end] === ' ' ? token : `${token} `
}

export function withFileMention(
  draft: string,
  trigger: Pick<AtTrigger, 'start' | 'end'>,
  relativePath: string,
): string {
  return `${draft.slice(0, trigger.start)}${fileMentionInsert(draft, trigger, relativePath)}${draft.slice(trigger.end)}`
}

export function withAtSuggestion(
  draft: string,
  trigger: Pick<AtTrigger, 'start' | 'end'>,
  picked: AtSuggestion,
  members: Bot[] = [],
): string {
  const inserted = picked.kind === 'file'
    ? fileMentionInsert(draft, trigger, picked.file.relativePath)
    : memberMentionInsert(draft, trigger, picked.member, members)
  return `${draft.slice(0, trigger.start)}${inserted}${draft.slice(trigger.end)}`
}

export function workspaceFileDir(relativePath: string): string {
  const slash = relativePath.lastIndexOf('/')
  return slash > 0 ? relativePath.slice(0, slash) : ''
}

export function workspaceFileIcon(kind: PreviewFile['kind']): string {
  switch (kind) {
    case 'image':
      return 'photo'
    case 'sheet':
      return 'square.grid.3x3'
    case 'html':
      return 'globe'
    case 'code':
      return 'doc.plaintext'
    default:
      return 'doc.text'
  }
}

/**
 * What Return does with a member highlighted: pick it, except on a whole `@all` or `@everyone`,
 * which the list doesn't offer and which sends to the room.
 */
export function returnMentions(_picked: Bot, draft: string): boolean {
  return !/(^|\s)@(all|everyone)\s*$/i.test(draft)
}

export function returnAtSuggestion(_picked: AtSuggestion, draftPrefix: string): boolean {
  return !/(^|\s)@(all|everyone)\s*$/i.test(draftPrefix)
}

function handles(name: string): string[] {
  const lower = name.trim().toLowerCase()
  const out = [lower, lower.replace(/\s+/g, '')]
  const first = lower.split(/\s+/)[0]
  if (first) out.push(first)
  return [...new Set(out.filter(Boolean))]
}

function mentionsHandle(text: string, handle: string, bareOnly = false): boolean {
  if (!handle) return false
  const lower = text.toLowerCase()
  const needle = `@${handle.toLowerCase()}`
  const hasAt = handle.includes('@')
  let from = 0
  while (from <= lower.length - needle.length) {
    const i = lower.indexOf(needle, from)
    if (i < 0) return false
    const prev = i > 0 ? lower[i - 1]! : ''
    const after = lower.slice(i + needle.length)
    const next = after[0] ?? ''
    const boundaryBefore = i === 0 || !/[a-z0-9_.]/i.test(prev)
    const memberBoundary = next === '' || (hasAt ? !/[a-z0-9_.]/i.test(next) : !/[a-z0-9_@]/i.test(next))
    // A path or extension after the handle is a file reference, not a member mention.
    const fileBoundary = next !== '/' && next !== '\\' && !(next === '.' && /^[a-z0-9]/i.test(after[1] ?? ''))
    if (boundaryBefore && memberBoundary && fileBoundary && (!bareOnly || !hasAt)) return true
    from = i + needle.length
  }
  return false
}

/**
 * Extracts explicit group member mentions from a message draft so the host can route strictly (`directed: true`),
 * leaving `@all` / `@everyone` and plain messages undirected.
 */
export function extractMentions(text: string, members: Bot[]): { mentions: string[]; directed: boolean } {
  if (!text.trim() || members.length === 0) return { mentions: [], directed: false }
  if (mentionsHandle(text, 'all') || mentionsHandle(text, 'everyone')) {
    return { mentions: [], directed: false }
  }
  const mentions: string[] = []
  for (const member of members) {
    const remote = parseRemoteAddress(member.id)
    const matched = remote
      ? mentionsHandle(text, member.id)
        || mentionsHandle(text, remote.agent, true)
        || handles(member.name).some((h) => mentionsHandle(text, h, true))
      : handles(member.name).some((h) => mentionsHandle(text, h))
    if (matched && !mentions.includes(member.id)) {
      mentions.push(member.id)
    }
  }
  return mentions.length > 0 ? { mentions, directed: true } : { mentions: [], directed: false }
}
