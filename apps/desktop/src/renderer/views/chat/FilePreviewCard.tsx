import { useEffect, useRef, useState, type ReactNode, type RefObject } from 'react'
import { Icon } from '../../components/Icon'
import { HStack, VStack } from '../../components/Stack'
import { Text } from '../../components/Text'
import { buildFileCardSnippetFromBytes } from './attachment-preview'
import {
  classifySheetCell,
  colLetter,
  fileFormatBadge,
  formatFileCardMeta,
  isSpreadsheetFileName,
  type DocSnippet,
  type FileCardSnippet,
  type MiniSheetSnippet,
} from './file-preview-snippet'

const MAX_INLINE_SNIPPET_BYTES = 4 * 1024 * 1024
const snippetCache = new Map<string, FileCardSnippet>()
const pendingSnippetReads = new Map<string, Promise<FileCardSnippet | null>>()

export function useFilePreviewSnippet({
  cardRef,
  cacheKey,
  fileName,
  size,
  enabled,
  readBytes,
}: {
  cardRef: RefObject<HTMLElement | null>
  cacheKey: string
  fileName: string
  size: number
  enabled: boolean
  readBytes: () => Promise<Uint8Array | null>
}): FileCardSnippet | null {
  const [snippet, setSnippet] = useState<FileCardSnippet | null>(() => snippetCache.get(cacheKey) ?? null)
  const [visible, setVisible] = useState(() => typeof IntersectionObserver === 'undefined')
  const readBytesRef = useRef(readBytes)
  readBytesRef.current = readBytes

  useEffect(() => {
    setSnippet(snippetCache.get(cacheKey) ?? null)
  }, [cacheKey])

  useEffect(() => {
    if (!enabled || visible) return
    const el = cardRef.current
    if (!el || typeof IntersectionObserver === 'undefined') {
      setVisible(true)
      return
    }
    const observer = new IntersectionObserver(
      (entries) => {
        if (entries.some((entry) => entry.isIntersecting)) {
          setVisible(true)
          observer.disconnect()
        }
      },
      { rootMargin: '240px' },
    )
    observer.observe(el)
    return () => observer.disconnect()
  }, [cardRef, enabled, visible])

  useEffect(() => {
    if (!enabled || !visible) return
    if (snippetCache.has(cacheKey)) {
      setSnippet(snippetCache.get(cacheKey) ?? null)
      return
    }
    if (size > MAX_INLINE_SNIPPET_BYTES) return
    let alive = true
    let task = pendingSnippetReads.get(cacheKey)
    if (!task) {
      task = readBytesRef.current()
        .then((data) => (data ? buildFileCardSnippetFromBytes(fileName, data) : null))
        .then((built) => {
          if (built) snippetCache.set(cacheKey, built)
          return built
        })
        .catch(() => null)
        .finally(() => {
          pendingSnippetReads.delete(cacheKey)
        })
      pendingSnippetReads.set(cacheKey, task)
    }
    void task.then((result) => {
      if (alive && result) setSnippet(result)
    })
    return () => {
      alive = false
    }
  }, [cacheKey, enabled, fileName, size, visible])

  return snippet
}

function SheetSnippetPane({ fileName, snippet }: { fileName: string; snippet: MiniSheetSnippet | null }) {
  const tabs = snippet?.sheetNames.length ? snippet.sheetNames.slice(0, 4) : [fileName.replace(/\.[^.]+$/, '') || 'Sheet1']
  const rows = snippet?.rows ?? []
  const colCount = 4
  const displayRows = rows.length > 0 ? rows : [[], []]

  return (
    <div className="file-preview-snippet-sheet" aria-hidden>
      <div className="file-preview-mini-tabs">
        {tabs.map((tab, index) => (
          <span key={`${tab}-${index}`} className={`file-preview-mini-tab ${index === 0 ? 'active' : ''}`}>
            {tab}
          </span>
        ))}
      </div>
      <div className="file-preview-mini-grid">
        <span className="mini-head" />
        {Array.from({ length: colCount }, (_, colIndex) => (
          <span key={`col-${colIndex}`} className="mini-head mini-col">{colLetter(colIndex)}</span>
        ))}
        {displayRows.slice(0, 3).map((row, rowIndex) => (
          <div key={`row-${rowIndex}`} className="file-preview-mini-row">
            <span className="mini-head mini-row-num">{rowIndex + 1}</span>
            {Array.from({ length: colCount }, (_, colIndex) => {
              const value = row[colIndex] ?? ''
              const kind = classifySheetCell(value)
              return (
                <span
                  key={`cell-${rowIndex}-${colIndex}`}
                  className={`mini-cell ${rowIndex === 0 && rows.length > 0 ? 'mini-first-row' : ''} ${kind === 'number' ? 'num' : ''}`}
                >
                  {rows.length === 0 ? <i className="file-preview-skeleton-bar" /> : (value || '\u00a0')}
                </span>
              )
            })}
          </div>
        ))}
      </div>
    </div>
  )
}

function DocSnippetPane({ fileName, snippet }: { fileName: string; snippet: DocSnippet | null }) {
  const badge = snippet?.badge ?? fileFormatBadge(fileName)
  const heading = snippet?.heading ?? fileName
  const lines = snippet?.lines ?? []

  return (
    <div className="file-preview-snippet-doc" aria-hidden>
      <div className="file-preview-snippet-doc-head">
        <span className="file-preview-snippet-badge">{badge}</span>
        {snippet?.pageCount && snippet.pageCount > 0 ? (
          <span className="file-preview-snippet-pages">{`${snippet.pageCount}p`}</span>
        ) : null}
      </div>
      <div className="file-preview-snippet-title">{heading}</div>
      {lines.length > 0 ? (
        <div className="file-preview-snippet-lines">
          {lines.slice(0, 3).map((line, index) => (
            <p key={index} className="file-preview-snippet-line">{line}</p>
          ))}
        </div>
      ) : (
        <div className="file-preview-snippet-skeleton" aria-hidden>
          <i className="w-85" />
          <i className="w-70" />
          <i className="w-55" />
        </div>
      )}
    </div>
  )
}

export function FilePreviewCardSurface({
  fileName,
  sizeLabel,
  iconName,
  detail,
  failed = false,
  snippet,
  trailing,
}: {
  fileName: string
  sizeLabel: string
  iconName: string
  detail?: string
  failed?: boolean
  snippet: FileCardSnippet | null
  trailing?: ReactNode
}) {
  const isSheet = isSpreadsheetFileName(fileName)
  const metaText = formatFileCardMeta({
    sizeLabel,
    fileName,
    detail,
    snippet,
  })

  return (
    <>
      <div className="file-preview-card-stage">
        {isSheet ? (
          <SheetSnippetPane fileName={fileName} snippet={snippet?.kind === 'sheet' ? snippet : null} />
        ) : (
          <DocSnippetPane fileName={fileName} snippet={snippet?.kind === 'doc' ? snippet : null} />
        )}
      </div>
      <HStack gap={12} className="file-preview-card-footer" aria-hidden>
        <span className="file-preview-card-icon">
          <Icon name={iconName} size={22} color="var(--secondary)" />
        </span>
        <VStack grow shrink>
          <Text as="div" size="subheadline" weight="semibold" truncate title={fileName}>{fileName}</Text>
          <Text as="div" size="caption2" tone={failed ? 'danger' : 'secondary'} truncate className="file-card-detail">
            {metaText}
          </Text>
        </VStack>
        {trailing}
      </HStack>
    </>
  )
}
