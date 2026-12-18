/** The group's reply routing, stored in the host's `group_meta:` record. */
export const REPLY_POLICIES = ['auto', 'admin', 'mention'] as const
export type ReplyPolicy = (typeof REPLY_POLICIES)[number]

export interface GroupMeta {
  revision: number
  replyPolicy: ReplyPolicy
  adminId: string
  /** `null` or absent means the host chooses from its own hardware limit. */
  maxConcurrency?: number | null
  /** Pauses automatic group chatter ("停聊推进") while background work continues. */
  chatPaused?: boolean
  /** Read-only hint from the host: static safe ceiling for this computer. */
  hostMaxConcurrency?: number
  /** Read-only hint from the host: concurrency after live memory backpressure. */
  effectiveConcurrency?: number
}

export const emptyGroupMeta = (): GroupMeta => ({ revision: 1, replyPolicy: 'auto', adminId: '' })

export function isChatPaused(meta?: Pick<GroupMeta, 'chatPaused'> | null): boolean {
  return meta?.chatPaused === true
}

function asString(value: unknown): string {
  return typeof value === 'string' ? value : ''
}

function positiveInt(value: unknown): number | null {
  return typeof value === 'number' && Number.isSafeInteger(value) && value > 0 ? value : null
}

/** A host answer is data: an unknown policy or a non-positive revision falls back to the default. */
export function parseGroupMeta(value: unknown): GroupMeta {
  if (!value || typeof value !== 'object') return emptyGroupMeta()
  const raw = value as Record<string, unknown>
  const revision = typeof raw.revision === 'number' && Number.isSafeInteger(raw.revision) && raw.revision >= 1
    ? raw.revision
    : 1
  const maxConcurrency = positiveInt(raw.maxConcurrency)
  const hostMaxConcurrency = positiveInt(raw.hostMaxConcurrency)
  const effectiveConcurrency = positiveInt(raw.effectiveConcurrency)
  const chatPaused = typeof raw.chatPaused === 'boolean' ? raw.chatPaused : undefined
  return {
    revision,
    replyPolicy: (REPLY_POLICIES as readonly string[]).includes(asString(raw.replyPolicy))
      ? asString(raw.replyPolicy) as ReplyPolicy
      : 'auto',
    adminId: asString(raw.adminId),
    ...(maxConcurrency === null ? (raw.maxConcurrency === null ? { maxConcurrency: null } : {}) : { maxConcurrency }),
    ...(chatPaused === undefined ? {} : { chatPaused }),
    ...(hostMaxConcurrency === null ? {} : { hostMaxConcurrency }),
    ...(effectiveConcurrency === null ? {} : { effectiveConcurrency }),
  }
}

/** Read-only host hints must never be sent back as part of a CAS write. */
export function groupMetaForSave(meta: GroupMeta): GroupMeta {
  return {
    revision: meta.revision,
    replyPolicy: meta.replyPolicy,
    adminId: meta.adminId,
    maxConcurrency: positiveInt(meta.maxConcurrency) ?? null,
    ...(typeof meta.chatPaused === 'boolean' ? { chatPaused: meta.chatPaused } : {}),
  }
}
