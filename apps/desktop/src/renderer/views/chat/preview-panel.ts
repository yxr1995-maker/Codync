import type { AttachmentPreviewTarget, PreviewContent, PreviewSheet } from '@shared/preview'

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
