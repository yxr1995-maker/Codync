import { memo, useMemo, type DragEvent, type ReactNode } from 'react'
import { isWebLink } from '@shared/links'
import type { Bot, VerifiedWorkspaceFile } from '@shared/models'
import { parseMarkdown, type Block } from './markdown-blocks.ts'
import { boldMarkerBesideCode, parseInline, type Inline } from './markdown-inline.ts'
import { splitInlineBotMentions } from './bot-mentions.ts'
import { findVerifiedFileForToken } from './drag-out.ts'
import { FileChip } from './FileChip'
import { BotAvatar } from '../../components/Avatar'
import { botAccentStyle } from '../../lib/bot-theme'
import { openLink, reportMarkdownMarker } from '../../store/analytics'
import { Hairline } from '../../components/Controls'
import { HStack, VStack } from '../../components/Stack'
import { Text } from '../../components/Text'
import './markdown.css'

export interface MarkdownRenderContext {
  verifiedFiles?: readonly VerifiedWorkspaceFile[]
  mentionBots?: readonly Bot[]
  onOpenPreview?: (target: string) => void
  onOpenVerifiedFile?: (file: VerifiedWorkspaceFile) => void
  onDragVerifiedFile?: (file: VerifiedWorkspaceFile, event: DragEvent<HTMLButtonElement>) => void
}

/** Inline Markdown (`markdown-inline.ts`): `code` (tinted or verified `<FileChip>`), **bold**, *italic*, ~~strike~~,
 * `@bot` mentions with each bot's icon + accent ink, and [links](url) when they open on the web or in mail. */
export function inline(text: string, key = 'i', ctx?: MarkdownRenderContext): ReactNode[] {
  const pieces = parseInline(text)
  if (boldMarkerBesideCode(pieces)) reportMarkdownMarker()
  return pieces.map((piece, i) => draw(piece, `${key}${i}`, ctx))
}

function drawTextWithMentions(text: string, key: string, mentionBots?: readonly Bot[], allowMentions = true): ReactNode {
  if (!allowMentions || !mentionBots?.length) return text
  const segments = splitInlineBotMentions(text, mentionBots)
  if (segments.length === 1 && segments[0]?.kind === 'text') return text
  return segments.map((seg, idx) =>
    seg.kind === 'text' ? (
      seg.text
    ) : (
      <span
        key={`${key}-m-${idx}`}
        className="md-bot-mention has-bot-accent"
        style={botAccentStyle(seg.bot)}
      >
        <BotAvatar bot={seg.bot} size={13} animated={false} />
        <span>{seg.at ? `@${seg.label}` : seg.label}</span>
      </span>
    ),
  )
}

function draw(piece: Inline, key: string, ctx?: MarkdownRenderContext, allowMentions = true): ReactNode {
  if (typeof piece === 'string') return drawTextWithMentions(piece, key, ctx?.mentionBots, allowMentions)
  if (piece.kind === 'code') {
    const hit = findVerifiedFileForToken(piece.text, ctx?.verifiedFiles)
    if (hit) {
      return (
        <FileChip
          key={key}
          file={hit}
          draggable={Boolean(ctx?.onDragVerifiedFile)}
          onOpen={() => ctx?.onOpenVerifiedFile?.(hit)}
          onDragStart={ctx?.onDragVerifiedFile ? (_f, event) => ctx.onDragVerifiedFile?.(hit, event) : undefined}
        />
      )
    }
    return (
      <code key={key} className="md-code-span">
        {piece.text}
      </code>
    )
  }
  const children = piece.children.map((child, i) => draw(child, `${key}-${i}`, ctx, piece.kind !== 'link' && allowMentions))
  switch (piece.kind) {
    case 'strong':
      return (
        <strong key={key} className="md-strong">
          {children}
        </strong>
      )
    case 'em':
      return <em key={key}>{children}</em>
    case 'strike':
      return <s key={key}>{children}</s>
    case 'link': {
      const url = piece.url
      if (url.startsWith('codync-preview:') && ctx?.onOpenPreview) {
        return (
          <a
            key={key}
            href={url}
            title={url}
            className="md-link"
            onClick={(e) => {
              e.preventDefault()
              ctx.onOpenPreview?.(url)
            }}
          >
            {children}
          </a>
        )
      }
      const hit = findVerifiedFileForToken(url, ctx?.verifiedFiles)
      if (hit && ctx?.onOpenVerifiedFile) {
        return (
          <FileChip
            key={key}
            file={hit}
            draggable={Boolean(ctx?.onDragVerifiedFile)}
            onOpen={() => ctx.onOpenVerifiedFile?.(hit)}
            onDragStart={ctx.onDragVerifiedFile ? (_f, event) => ctx.onDragVerifiedFile?.(hit, event) : undefined}
          />
        )
      }
      // A path or other address on the computer can't open from here: its label stays plain text.
      return isWebLink(url) ? (
        <a key={key} href={url} title={url} className="md-link" onClick={(e) => { e.preventDefault(); openLink(url, 'markdown') }}>
          {children}
        </a>
      ) : (
        <span key={key}>{children}</span>
      )
    }
  }
}

const MarkdownBlock = memo(function MarkdownBlock({ block, ctx }: { block: Block; ctx?: MarkdownRenderContext }) {
  switch (block.kind) {
    case 'paragraph':
      return <div className="md-text md-spaced md-body">{inline(block.text, 'p', ctx)}</div>
    case 'heading':
      return (
        <div className={`md-text md-spaced md-heading-${Math.min(block.level, 3)}`}>
          {inline(block.text, 'h', ctx)}
        </div>
      )
    case 'bullet':
      return (
        <HStack align="baseline" gap={6} className="md-spaced md-body" style={{ paddingLeft: block.depth * 16 }}>
          <Text tone="secondary" className="md-marker">{block.marker}</Text>
          <span className="md-text md-bullet-text">{inline(block.text, 'b', ctx)}</span>
        </HStack>
      )
    case 'rule':
      return <Hairline className="md-rule" />
    case 'table': {
      const columns = Math.max(block.header.length, ...block.rows.map((r) => r.length))
      const cols = Array.from({ length: columns }, (_, i) => i)
      return (
        <div className="md-table-scroll">
          {/* Each cell is its own block to find in: a match never runs from one cell into the next. */}
          <div className="md-table md-body" style={{ gridTemplateColumns: `repeat(${columns}, max-content)` }}>
            {cols.map((i) => (
              <Text key={`h${i}`} weight="semibold" data-find-block>{inline(block.header[i] ?? '', `h${i}`, ctx)}</Text>
            ))}
            {block.rows.map((row, r) => [
              <Hairline key={`l${r}`} style={{ gridColumn: `1 / span ${columns}` }} />,
              ...cols.map((i) => <span key={`${r}-${i}`} data-find-block>{inline(row[i] ?? '', `${r}-${i}`, ctx)}</span>),
            ])}
          </div>
        </div>
      )
    }
    case 'quote':
      return <div className="md-text md-spaced md-body md-quote">{inline(block.text, 'q', ctx)}</div>
    case 'code':
      return (
        <div className="md-code">
          <pre className="md-code-text">{block.text}</pre>
        </div>
      )
  }
}, (a, b) => JSON.stringify(a.block) === JSON.stringify(b.block) && a.ctx === b.ctx)

/** The desktop's Markdown for messages; a block that didn't change keeps its rendering. */
/** `findable`: a message's text, which find in the conversation searches. */
export const MarkdownText = memo(function MarkdownText({
  text,
  findable = false,
  verifiedFiles,
  mentionBots,
  onOpenPreview,
  onOpenVerifiedFile,
  onDragVerifiedFile,
}: {
  text: string
  findable?: boolean
  verifiedFiles?: readonly VerifiedWorkspaceFile[]
  mentionBots?: readonly Bot[]
  onOpenPreview?: (target: string) => void
  onOpenVerifiedFile?: (file: VerifiedWorkspaceFile) => void
  onDragVerifiedFile?: (file: VerifiedWorkspaceFile, event: DragEvent<HTMLButtonElement>) => void
}) {
  const blocks = parseMarkdown(text)
  const ctx = useMemo<MarkdownRenderContext | undefined>(
    () =>
      (verifiedFiles?.length || mentionBots?.length || onOpenPreview || onOpenVerifiedFile || onDragVerifiedFile)
        ? { verifiedFiles, mentionBots, onOpenPreview, onOpenVerifiedFile, onDragVerifiedFile }
        : undefined,
    [mentionBots, onDragVerifiedFile, onOpenPreview, onOpenVerifiedFile, verifiedFiles],
  )
  return (
    <VStack gap={10} shrink className="markdown selectable" data-find-text={findable || undefined}>
      {blocks.map((b, i) => (
        <MarkdownBlock key={i} block={b} ctx={ctx} />
      ))}
    </VStack>
  )
})
