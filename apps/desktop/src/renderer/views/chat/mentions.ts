// The composer's `@` list in a group: who it offers, and what picking one writes. The rules for who
// a message reaches are the host's: docs/features/groups-and-replies.md.
import type { Bot } from '../../../shared/models.ts'
import { parseRemoteAddress } from '../../lib/remote-members.ts'

const MAX_QUERY = 80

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
 * The `@partial` being typed at the end of the draft, lowercased, if any. A member's full name (or `@id`) and
 * its space end it, so the next Return sends instead of offering a longer name that holds this one.
 */
function mentionQuery(draft: string, members: Bot[]): string | null {
  const at = draft.lastIndexOf('@')
  if (at < 0 || (at > 0 && !/\s/.test(draft[at - 1]!))) return null
  const query = draft.slice(at + 1).toLowerCase()
  if (/^\s|\n/.test(query) || query.length > MAX_QUERY) return null
  return members.some((m) => query === `${m.name.toLowerCase()} ` || query === `${m.id.toLowerCase()} `) ? null : query
}

/** The group's `members` whose name or remote address holds the `@partial` at the end of the draft. */
export function mentionSuggestions(draft: string, members: Bot[]): Bot[] {
  const query = mentionQuery(draft, members)
  if (query === null) return []
  return members.filter((m) => {
    if (m.name.toLowerCase().includes(query)) return true
    return parseRemoteAddress(m.id) !== null && m.id.toLowerCase().includes(query)
  })
}

/** The draft with the `@partial` at its end replaced by `member`'s mention token, ready for the message. */
export function withMention(draft: string, member: Bot, members: Bot[] = []): string {
  return `${draft.slice(0, draft.lastIndexOf('@'))}@${mentionToken(member, members)} `
}

/**
 * What Return does with a member highlighted: pick it, except on a whole `@all` or `@everyone`,
 * which the list doesn't offer and which sends to the room.
 */
export function returnMentions(_picked: Bot, draft: string): boolean {
  return !/(^|\s)@(all|everyone)\s*$/i.test(draft)
}
