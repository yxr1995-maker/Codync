/** The group's reply routing, stored in the host's `group_meta:` record. */
export const REPLY_POLICIES = ['auto', 'admin', 'mention'] as const
export type ReplyPolicy = (typeof REPLY_POLICIES)[number]

export interface GroupMeta {
  revision: number
  replyPolicy: ReplyPolicy
  adminId: string
}

export const emptyGroupMeta = (): GroupMeta => ({ revision: 1, replyPolicy: 'auto', adminId: '' })

function asString(value: unknown): string {
  return typeof value === 'string' ? value : ''
}

/** A host answer is data: an unknown policy or a non-positive revision falls back to the default. */
export function parseGroupMeta(value: unknown): GroupMeta {
  if (!value || typeof value !== 'object') return emptyGroupMeta()
  const raw = value as Record<string, unknown>
  const revision = typeof raw.revision === 'number' && Number.isSafeInteger(raw.revision) && raw.revision >= 1
    ? raw.revision
    : 1
  return {
    revision,
    replyPolicy: (REPLY_POLICIES as readonly string[]).includes(asString(raw.replyPolicy))
      ? asString(raw.replyPolicy) as ReplyPolicy
      : 'auto',
    adminId: asString(raw.adminId),
  }
}
