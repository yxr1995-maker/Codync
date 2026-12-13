import { isPreviewableName, type AttachmentPreviewTarget, type PreviewContent, type PreviewSheet } from '../../../shared/preview.ts'
import type { Entry } from '../../../shared/models.ts'
import { attachmentPreviewKind } from './attachment-preview.ts'

/** Identifies the attachment a read belongs to, so a read of the previous one is never drawn under the new title. */
export function attachmentKeyOf(attachment: AttachmentPreviewTarget | null): string {
  return attachment
    ? [attachment.botId, attachment.shared?.entryId ?? '', attachment.uploadId, attachment.name].join('|')
    : ''
}

/**
 * What the right pane draws. An attachment owns the body from the moment it opens: until that attachment's own
 * bytes arrive — not a workspace document, and not a previously opened attachment — nothing is drawn.
 */
export function shownPreview(
  attachment: AttachmentPreviewTarget | null,
  key: string,
  stored: { key: string; content: PreviewContent } | null,
  workspace: PreviewContent | null,
): PreviewContent | null {
  if (!attachment) return workspace
  return stored && stored.key === key ? stored.content : null
}

/**
 * The sheet the pane draws. Switching from a workbook with several sheets to one with fewer must not leave the pane
 * on a sheet that no longer exists (blank table, no tab to get back).
 */
export function shownSheet(sheets: PreviewSheet[], index: number): PreviewSheet | undefined {
  return sheets[index] ?? sheets[0]
}

/**
 * The preview links a bot wrote on purpose in a message. A file name in the text is not one — the file usually isn't
 * in this computer's workspace — and a bracketed link (`[codync-preview:…]`) ends at the bracket.
 */
export function previewLinks(text: string): { target: string; label: string }[] {
  return [...text.match(/codync-preview:[^\s)\]]+/g) ?? []]
    .map((target) => {
      const path = target.slice('codync-preview:'.length).split('?')[0]
      let label = path
      try {
        label = decodeURIComponent(path)
      } catch {
        label = path.replace(/%(?![0-9A-Fa-f]{2})/g, '%25')
      }
      return { target, label }
    })
    .filter((item, index, all) => all.findIndex((other) => other.target === item.target) === index)
}

/** Whether a failed host call means "this computer's host has no workspace view for this bot", not a real failure. */
export function isUnknownMethodError(reason: unknown): boolean {
  const status = typeof reason === 'object' && reason !== null && 'status' in reason ? (reason as { status?: unknown }).status : null
  const message = reason instanceof Error
    ? reason.message
    : typeof reason === 'object' && reason !== null && 'message' in reason && typeof reason.message === 'string'
      ? reason.message
      : String(reason)
  return /unknown method|unknown bot|has no bound project workspace/i.test(message)
    || (status === 404 && !/not found|no such|missing/i.test(message))
}

/**
 * What the preview shows when its computer's host has no workspace view (an older host, or a bot on another
 * computer): every file this chat can already open — what the user attached, and what the bot shared — newest first.
 */
export function chatPreviewTargets(
  entries: Entry[],
  botId: string,
  options?: { includeImages?: boolean },
): AttachmentPreviewTarget[] {
  const includeImages = Boolean(options?.includeImages)
  const canTarget = (name: string) => isPreviewableName(name) || (includeImages && attachmentPreviewKind(name) === 'image')
  const targets: AttachmentPreviewTarget[] = []
  for (const entry of entries) {
    if (entry.kind === 'user') {
      for (const file of entry.data.attachments ?? []) {
        if (canTarget(file.name)) targets.push({ botId, uploadId: file.id, name: file.name })
      }
    } else if (entry.kind === 'agent') {
      for (const file of entry.data.files ?? []) {
        if (!canTarget(file.name)) continue
        targets.push({ botId, uploadId: file.id, name: file.name, shared: { entryId: entry.id, size: file.size, sha256: file.sha256 } })
      }
    }
  }
  // Newest first, and one row per name: a bot that shares the same file in two messages is still one file to open.
  const seen = new Set<string>()
  return targets.reverse().filter((target) => !seen.has(target.name) && seen.add(target.name))
}

/**
 * Matches a `codync-preview:` relative path back to a chat attachment or shared file (including images).
 * Only a bare filename may fall back to a same-named attachment, so a workspace path cannot be hijacked
 * by an unrelated uploaded file with the same leaf name.
 */
export function findChatPreviewAttachment(
  entries: Entry[],
  botId: string,
  relativePath: string,
): AttachmentPreviewTarget | undefined {
  const fileName = relativePath.split(/[\\/]/).at(-1) ?? relativePath
  const targets = chatPreviewTargets(entries, botId, { includeImages: true })
  return targets.find((item) => item.name === relativePath)
    ?? (relativePath === fileName ? targets.find((item) => item.name === fileName) : undefined)
}

export type EmptyPreviewBodyState = 'picker' | 'loading' | 'empty' | 'none'

/**
 * What the preview scroll body shows when no attachment or workspace file is open.
 * Never falls through to "no previewable files" while an error banner is showing.
 */
export function emptyPreviewBodyState(params: {
  hasTarget: boolean
  hasFile: boolean
  error: string
  loading: boolean
  canPickFile: boolean
  fileCount: number
}): EmptyPreviewBodyState {
  if (params.hasTarget || params.hasFile) return 'none'
  if (params.error) return 'none'
  if (params.canPickFile && params.fileCount > 0) return 'picker'
  if (params.loading) return 'loading'
  return 'empty'
}

/** Whether a newly mounted PreviewPanel needs to load the workspace file list before rendering an empty state. */
export function initialPreviewFilesLoading(params: {
  attachment: AttachmentPreviewTarget | null | undefined
  initialPath: string | null | undefined
}): boolean {
  return !params.attachment && !params.initialPath
}
