/** A precise place in a workspace file that an annotation refers to. */
export type PreviewAnchor =
  | { line: number; excerpt: string }
  | { sheet: string; row: number; column: number; header: string; value: string }
  | { page: number; excerpt: string }

/** A user's review note. It stays in this client until the user sends the summary to the chat. */
export interface PreviewAnnotation {
  id: string
  fileId: string
  fileName: string
  relativePath: string
  anchor: PreviewAnchor
  body: string
}

export function annotationLocation(annotation: PreviewAnnotation): string {
  const anchor = annotation.anchor
  if ('line' in anchor) return `第 ${anchor.line} 行`
  if ('sheet' in anchor) return `${anchor.sheet}!${anchor.row} 行 ${anchor.column} 列`
  return `第 ${anchor.page} 页`
}

export function annotationMarkdown(annotation: PreviewAnnotation, index: number): string {
  const anchor = annotation.anchor
  const excerpt = 'excerpt' in anchor && anchor.excerpt ? `「${anchor.excerpt}」` : ''
  const detail = 'sheet' in anchor
    ? `表头 ${anchor.header}，原值 ${anchor.value}`
    : excerpt
  return `${index + 1}. [批注 ${index + 1}](${anchorHref(annotation)}) \`${annotation.fileName}\` ${annotationLocation(annotation)}${detail ? ` ${detail}` : ''}：${annotation.body}`
}

/** A stable, clickable anchor on both sides: the message finds the file and the exact row/cell/page. */
export function anchorHref(annotation: PreviewAnnotation): string {
  const anchor = annotation.anchor
  const query = 'line' in anchor
    ? `line=${anchor.line}`
    : 'sheet' in anchor
      ? `sheet=${encodeURIComponent(anchor.sheet)}&row=${anchor.row}&column=${anchor.column}`
      : `page=${anchor.page}`
  return `codync-preview:${encodeURIComponent(annotation.relativePath)}?${query}`
}

/** Adds a note without ever sending it; the user stays in control of the composer and the send button. */
export function addAnnotation(annotations: readonly PreviewAnnotation[], annotation: PreviewAnnotation): PreviewAnnotation[] {
  return [...annotations, annotation]
}

/** How a batch of notes reads when it is placed into the main chat's draft. */
export function draftWithAnnotations(existing: string, annotations: readonly PreviewAnnotation[]): string {
  const lines = annotations.map(annotationMarkdown)
  const message = ['请在当前工作区的预览中处理以下修改意见：', ...lines].join('\n')
  const before = existing.trimEnd()
  return before ? `${before}\n\n${message}` : message
}

/** `codync-preview:<path>?<anchor>` from a chat message, or null for unrelated text. */
export function parsePreviewAnchor(href: string): { relativePath: string; line?: number; sheet?: string; row?: number; column?: number; page?: number } | null {
  const match = /^codync-preview:([^?\s]+)\?([^\s)]+)$/.exec(href)
  if (!match) return null
  const relativePath = decodeURIComponent(match[1])
  const params = new URLSearchParams(match[2])
  const line = Number(params.get('line'))
  const row = Number(params.get('row'))
  const column = Number(params.get('column'))
  const page = Number(params.get('page'))
  return {
    relativePath,
    ...(Number.isSafeInteger(line) && line > 0 ? { line } : {}),
    ...(params.has('sheet') ? { sheet: params.get('sheet') ?? '', row, column } : {}),
    ...(Number.isSafeInteger(page) && page > 0 ? { page } : {}),
  }
}
