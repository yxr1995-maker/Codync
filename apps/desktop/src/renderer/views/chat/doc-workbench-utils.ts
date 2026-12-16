import type { PreviewDocxParagraph } from '@shared/preview'
import { isTemplateWorkspacePath, type DocumentRole, type PreviewDocument } from './preview-workbench.ts'

/** Sanitizes a user-chosen `.docx` template leaf filename, ensuring a non-empty `.docx` name without path separators. */
export function sanitizeDocxLeafName(rawName: string): string | null {
  const leaf = rawName.trim().split(/[\\/]/).at(-1)?.trim() ?? ''
  if (!leaf || leaf === '.' || leaf === '..') return null
  const normalized = /\.docx$/i.test(leaf) ? leaf : `${leaf}.docx`
  return normalized.toLowerCase() === '.docx' ? null : normalized
}

/** Suggests a non-colliding template `.docx` filename against existing workspace paths (case-insensitively). */
export function suggestUniqueTemplateName(desiredLeaf: string, existingPaths: Iterable<string>): string {
  const baseLeaf = sanitizeDocxLeafName(desiredLeaf) ?? 'template.docx'
  const usedNames = new Set<string>()
  for (const raw of existingPaths) {
    const cleaned = raw.trim().replace(/^\.\//, '').replace(/\\/g, '/')
    if (!cleaned) continue
    if (!cleaned.includes('/') || isTemplateWorkspacePath(cleaned)) {
      const leaf = cleaned.split('/').at(-1)?.trim()
      if (leaf) usedNames.add(leaf.toLowerCase())
    }
  }
  if (!usedNames.has(baseLeaf.toLowerCase())) return baseLeaf

  const stemRaw = baseLeaf.replace(/\.docx$/i, '')
  const numbered = /^(.*)-(\d+)$/.exec(stemRaw)
  const stem = numbered?.[1] && numbered[1].length > 0 ? numbered[1] : stemRaw
  let suffix = numbered ? Math.max(2, Number(numbered[2]) + 1) : 2
  while (usedNames.has(`${stem}-${suffix}.docx`.toLowerCase())) {
    suffix += 1
  }
  return `${stem}-${suffix}.docx`
}

/** Returns true when `previewImportDocx` failed because a locked template or document already exists at that path. */
export function isTemplateImportConflictError(err: unknown): boolean {
  const status = typeof err === 'object' && err !== null && 'status' in err ? (err as { status?: unknown }).status : null
  const message = err instanceof Error
    ? err.message
    : typeof err === 'object' && err !== null && 'message' in err && typeof err.message === 'string'
      ? err.message
      : String(err)
  if (status === 409) return true
  if (status === 403 && /already exists/i.test(message)) return true
  return /locked template already exists|document already exists/i.test(message)
}

function normalizeSpaces(text: string): string {
  return text.replace(/\s+/g, ' ').trim()
}

/** Matches a selected DOCX excerpt back to its surgical `<w:p>` index for localized patching. */
export function findMatchingDocxParagraphIndex(
  paragraphs: readonly PreviewDocxParagraph[],
  selectedText: string,
  nearbyText?: string,
): number | null {
  const needle = normalizeSpaces(selectedText)
  if (!needle) return null

  const candidates = paragraphs.filter((p) => {
    const norm = normalizeSpaces(p.text)
    return norm.length > 0 && (norm === needle || norm.includes(needle) || needle.includes(norm))
  })
  if (candidates.length === 0) return null
  if (candidates.length === 1) return candidates[0]!.index

  const exact = candidates.find((p) => normalizeSpaces(p.text) === needle)
  if (exact) return exact.index

  if (nearbyText) {
    const near = normalizeSpaces(nearbyText)
    const withContext = candidates.find((p) => {
      const norm = normalizeSpaces(p.text)
      return near.includes(norm) || norm.includes(near)
    })
    if (withContext) return withContext.index
  }
  return candidates[0]!.index
}

/** Replaces a single line (1-based) or an exact excerpt inside a UTF-8 document without touching other sections. */
export function applyLocalTextRewrite(params: {
  content: string
  lineNumber?: number
  selectedText: string
  replacement: string
}): string | null {
  const { content, lineNumber, selectedText, replacement } = params
  if (typeof lineNumber === 'number' && lineNumber >= 1) {
    const lines = content.split('\n')
    const idx = lineNumber - 1
    const existing = lines[idx]
    if (existing !== undefined) {
      if (selectedText && existing.includes(selectedText) && existing !== selectedText) {
        lines[idx] = existing.replace(selectedText, replacement)
      } else {
        lines[idx] = replacement
      }
      return lines.join('\n')
    }
  }
  if (!selectedText) return null
  const at = content.indexOf(selectedText)
  if (at >= 0) {
    return `${content.slice(0, at)}${replacement}${content.slice(at + selectedText.length)}`
  }
  return null
}

/**
 * Replaces a selected excerpt inside a `.docx` paragraph, tolerating DOM whitespace differences
 * (newlines / NBSP / collapsed spaces) so short selections never clobber surrounding text.
 */
export function applyDocxSelectionReplacement(paragraphText: string, selectedText: string, replacement: string): string {
  if (!selectedText) return replacement
  if (paragraphText.includes(selectedText) && paragraphText !== selectedText) {
    return paragraphText.replace(selectedText, replacement)
  }
  const normPara = normalizeSpaces(paragraphText)
  const normSel = normalizeSpaces(selectedText)
  if (!normSel || normPara === normSel) return replacement

  const escapedParts = normSel.split(' ').map((part) => part.replace(/[.*+?^${}()|[\]\\]/g, '\\$&'))
  const pattern = new RegExp(escapedParts.join('\\s+'))
  const match = pattern.exec(paragraphText)
  if (match && match.index >= 0) {
    return `${paragraphText.slice(0, match.index)}${replacement}${paragraphText.slice(match.index + match[0].length)}`
  }
  return replacement
}

/** Formats a clickable `codync-preview:` Markdown citation link pointing back to the exact source location. */
export function buildSourceAnchorLink(params: {
  relativePath: string
  line?: number
  paragraph?: number
  page?: number
  query?: string
  label?: string
}): string {
  const qs = new URLSearchParams()
  if (typeof params.line === 'number' && params.line > 0) qs.set('line', String(params.line))
  if (typeof params.paragraph === 'number' && params.paragraph > 0) qs.set('para', String(params.paragraph))
  if (typeof params.page === 'number' && params.page > 0) qs.set('page', String(params.page))
  if (params.query?.trim()) qs.set('q', params.query.trim().slice(0, 80))
  const name = params.relativePath.split(/[\\/]/).at(-1) ?? params.relativePath
  const loc = params.paragraph
    ? `P${params.paragraph}`
    : params.line
      ? `L${params.line}`
      : params.page
        ? `p.${params.page}`
        : ''
  const label = (params.label?.trim() || (loc ? `${name} · ${loc}` : name)).replace(/[[\]]/g, '')
  const queryStr = qs.toString()
  const href = queryStr ? `codync-preview:${encodeURIComponent(params.relativePath)}?${queryStr}` : encodeURIComponent(params.relativePath)
  return `[${label}](${href})`
}

/** Picks the opposite-role document (Reference <-> Active Draft) or a specifically chosen partner for side-by-side comparison. */
export function findReferenceComparePartner(
  documents: readonly PreviewDocument[],
  currentId: string | null,
  getRole: (id: string) => DocumentRole | null,
  preferredId?: string | null,
): PreviewDocument | null {
  if (!currentId) return null
  if (preferredId && preferredId !== currentId) {
    const exact = documents.find((doc) => doc.id === preferredId)
    if (exact) return exact
  }
  const currentRole = getRole(currentId)
  if (currentRole === 'reference') {
    return documents.find((doc) => doc.id !== currentId && getRole(doc.id) === 'draft')
      ?? documents.find((doc) => doc.id !== currentId && doc.source === 'workspace')
      ?? null
  }
  return documents.find((doc) => doc.id !== currentId && getRole(doc.id) === 'reference')
    ?? documents.find((doc) => doc.id !== currentId && doc.source !== 'visual')
    ?? null
}
