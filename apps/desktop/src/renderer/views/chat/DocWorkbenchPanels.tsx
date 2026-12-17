import { useCallback, useEffect, useMemo, useRef, useState } from 'react'
import type {
  DocLayoutCheckResult,
  DocRevisionRecord,
  DocTemplateInspectResult,
  PreviewDocxComment,
  PreviewDocxRevision,
  PreviewLayoutIssue,
} from '@shared/preview'
import { sideContext, type SideQuote } from '@shared/side-ask'
import { Button, ChoicePicker, IconButton, Spinner } from '../../components/Controls'
import { Icon } from '../../components/Icon'
import { ModalHeader, Sheet, SheetPage } from '../../components/Overlay'
import { Text } from '../../components/Text'
import { useTr } from '../../lib/use-language'
import { useStore } from '../../store/context'
import { diffInlineText, diffLines, diffStats } from './doc-diff'
import type { RectBoxPx } from './preview-doc-utils'
import { computeCommentEditorPosition } from './preview-doc-utils'
import type { DocumentRole, PreviewDocument } from './preview-workbench'

export function DocDiffView({
  revisions,
  selectedRevisionId,
  onSelectRevision,
  currentText,
  docxComments = [],
  docxRevisions = [],
  canRestore,
  restoring,
  savingBaseline,
  onSaveBaseline,
  onRestoreRevision,
}: {
  revisions: readonly DocRevisionRecord[]
  selectedRevisionId: string
  onSelectRevision: (id: string) => void
  currentText: string
  docxComments?: readonly PreviewDocxComment[]
  docxRevisions?: readonly PreviewDocxRevision[]
  canRestore: boolean
  restoring: boolean
  savingBaseline: boolean
  onSaveBaseline: () => void
  onRestoreRevision: (id: string) => void
}) {
  const tr = useTr()
  const activeRevision = useMemo(
    () => revisions.find((r) => r.id === selectedRevisionId) ?? revisions[0] ?? null,
    [revisions, selectedRevisionId],
  )
  const lines = useMemo(
    () => (activeRevision ? diffLines(activeRevision.text, currentText) : []),
    [activeRevision, currentText],
  )
  const stats = useMemo(() => diffStats(lines), [lines])

  const options = useMemo(
    () =>
      revisions.map((rev) => ({
        id: rev.id,
        label: rev.label,
        detail: `${new Date(rev.createdAt).toLocaleTimeString([], { hour: '2-digit', minute: '2-digit' })} · ${rev.bytes} B`,
      })),
    [revisions],
  )

  return (
    <div className="doc-diff-stage">
      <div className="doc-diff-bar">
        <div className="doc-diff-bar-left">
          <Text size="caption" tone="secondary">
            {tr('Compare baseline')}
          </Text>
          {options.length > 0 && activeRevision ? (
            <ChoicePicker
              selection={activeRevision.id}
              options={options}
              onChange={onSelectRevision}
            />
          ) : null}
          {activeRevision ? (
            <span className="doc-diff-stats">
              <span className="doc-diff-stat-add">{`+${stats.added}`}</span>
              <span className="doc-diff-stat-del">{`-${stats.removed}`}</span>
            </span>
          ) : null}
        </div>
        <div className="doc-diff-bar-actions">
          <Button kind="secondary" disabled={savingBaseline} onClick={onSaveBaseline}>
            {savingBaseline ? tr('Saving…') : tr('Save baseline')}
          </Button>
          {canRestore && activeRevision && stats.changedLines > 0 ? (
            <Button
              kind="secondary"
              disabled={restoring}
              onClick={() => onRestoreRevision(activeRevision.id)}
            >
              {restoring ? tr('Restoring…') : tr('Restore baseline')}
            </Button>
          ) : null}
        </div>
      </div>

      {!activeRevision ? (
        <div className="preview-empty">{tr('No revision baselines recorded yet.')}</div>
      ) : stats.changedLines === 0 ? (
        <div className="doc-diff-clean">
          <Icon name="checkmark.circle" size={16} color="var(--secondary)" />
          <span>{tr('Matches selected baseline with no differences.')}</span>
        </div>
      ) : (
        <div className="doc-diff-lines">
          {lines.map((line, index) => (
            <div key={index} className={`doc-diff-row kind-${line.kind}`}>
              <span className="doc-diff-ln">{line.oldLineNo ?? ''}</span>
              <span className="doc-diff-ln">{line.newLineNo ?? ''}</span>
              <div className="doc-diff-code">
                {line.kind === 'modify' ? (
                  <>
                    <div className="doc-diff-old-line">
                      {(line.oldSpans ?? [{ kind: 'delete' as const, text: line.oldText }]).map((span, idx) => (
                        <span key={idx} className={span.kind === 'delete' ? 'doc-diff-del' : undefined}>
                          {span.text}
                        </span>
                      ))}
                    </div>
                    <div className="doc-diff-new-line">
                      {(line.newSpans ?? [{ kind: 'insert' as const, text: line.newText }]).map((span, idx) => (
                        <span key={idx} className={span.kind === 'insert' ? 'doc-diff-ins' : undefined}>
                          {span.text}
                        </span>
                      ))}
                    </div>
                  </>
                ) : line.kind === 'delete' ? (
                  <del className="doc-diff-del">{line.oldText || '\u00a0'}</del>
                ) : line.kind === 'insert' ? (
                  <ins className="doc-diff-ins">{line.newText || '\u00a0'}</ins>
                ) : (
                  <span>{line.newText || '\u00a0'}</span>
                )}
              </div>
            </div>
          ))}
        </div>
      )}
      {docxRevisions.length > 0 || docxComments.length > 0 ? (
        <div className="doc-diff-word-markup">
          <div className="doc-diff-word-markup-head">
            <span>{tr('Word tracked changes & comments')}</span>
            <span>{docxRevisions.length + docxComments.length}</span>
          </div>
          <div className="doc-diff-word-markup-list">
            {docxRevisions.map((rev, idx) => (
              <div key={`wrev-${rev.id}-${idx}`} className={`doc-diff-word-item kind-${rev.kind}`}>
                <span className="doc-diff-word-kind">
                  {rev.kind === 'insert' ? tr('Inserted') : tr('Deleted')}
                  {rev.author ? ` · ${rev.author}` : ''}
                </span>
                <span className={rev.kind === 'insert' ? 'doc-diff-ins' : 'doc-diff-del'}>{rev.text}</span>
              </div>
            ))}
            {docxComments.map((comment, idx) => (
              <div key={`wc-${comment.id}-${idx}`} className="doc-diff-word-item kind-comment">
                <span className="doc-diff-word-kind">
                  {tr('Comment')}
                  {comment.author ? ` · ${comment.author}` : ''}
                </span>
                <span>{comment.text}</span>
              </div>
            ))}
          </div>
        </div>
      ) : null}
    </div>
  )
}

export function DocLayoutCheckPanel({
  issues,
  hostResult,
  checking,
  onRecheck,
  onJumpToPage,
  onClose,
}: {
  issues: readonly PreviewLayoutIssue[]
  hostResult: DocLayoutCheckResult | null
  checking: boolean
  onRecheck: () => void
  onJumpToPage?: (page: number) => void
  onClose: () => void
}) {
  const tr = useTr()
  const merged = useMemo(() => {
    const seen = new Set<string>()
    const out: PreviewLayoutIssue[] = []
    for (const item of [...issues, ...(hostResult?.issues ?? [])]) {
      const key = `${item.code}:${item.page ?? ''}:${item.message}`
      if (seen.has(key)) continue
      seen.add(key)
      out.push(item)
    }
    return out
  }, [hostResult?.issues, issues])

  return (
    <aside className="docx-comments-drawer doc-layout-drawer" aria-label={tr('Layout check')}>
      <div className="docx-comments-drawer-head">
        <span>{tr('Layout check')}</span>
        <div className="doc-drawer-head-actions">
          <IconButton title="Re-check layout" icon="arrow.clockwise" size={22} disabled={checking} onClick={onRecheck} />
          <IconButton title="Collapse" icon="xmark" size={22} onClick={onClose} />
        </div>
      </div>
      <div className="docx-comments-drawer-list">
        {checking ? (
          <div className="doc-layout-status">
            <Spinner size={12} />
            <span>{tr('Checking pagination & margins…')}</span>
          </div>
        ) : null}
        {hostResult ? (
          <div className="doc-layout-summary">
            {hostResult.sofficeUsed
              ? tr('Verified {count} rendered PDF pages').replace('{count}', String(hostResult.pageCount))
              : tr('Structural OOXML & DOM check')}
          </div>
        ) : null}
        {merged.length === 0 && !checking ? (
          <div className="doc-layout-pass">
            <Icon name="checkmark.circle.fill" size={14} color="var(--secondary)" />
            <span>{tr('No overflow, blank pages, or trailing orphans found.')}</span>
          </div>
        ) : (
          merged.map((issue, idx) => (
            <div key={`${issue.code}-${idx}`} className={`docx-comment-card doc-issue-${issue.severity}`}>
              <div className="doc-issue-head">
                <Icon
                  name={issue.severity === 'error' ? 'xmark.circle' : 'exclamationmark.triangle'}
                  size={12}
                  color="var(--secondary)"
                />
                <span className="docx-comment-author">
                  {issue.page ? tr('Page {page}').replace('{page}', String(issue.page)) : tr('Document')}
                </span>
              </div>
              <p className="docx-comment-body">{issue.message}</p>
              {issue.page && onJumpToPage ? (
                <button
                  type="button"
                  className="doc-issue-jump"
                  onClick={() => onJumpToPage(issue.page!)}
                >
                  {tr('Locate')}
                </button>
              ) : null}
            </div>
          ))
        )}
      </div>
    </aside>
  )
}

export function DocContextRail({
  activeDraft,
  currentDocId,
  canPinCurrentAsDraft,
  references,
  templates,
  comparePartnerId,
  compareOpen,
  onSelectDoc,
  onCompareDoc,
  onPinCurrentAsDraft,
  onImportTemplate,
  getRole,
}: {
  activeDraft: PreviewDocument | null
  currentDocId: string | null
  canPinCurrentAsDraft: boolean
  references: readonly PreviewDocument[]
  templates: readonly PreviewDocument[]
  comparePartnerId: string | null
  compareOpen: boolean
  onSelectDoc: (doc: PreviewDocument) => void
  onCompareDoc: (doc: PreviewDocument) => void
  onPinCurrentAsDraft: () => void
  onImportTemplate?: () => void
  getRole: (id: string) => DocumentRole | null
}) {
  const tr = useTr()
  const hasItems = Boolean(activeDraft || references.length || templates.length || canPinCurrentAsDraft || onImportTemplate)
  if (!hasItems) return null

  return (
    <div className="doc-context-rail" aria-label={tr('Draft & references')}>
      <div className="doc-context-slot">
        <span className="doc-context-slot-label">{tr('Draft slot')}</span>
        {activeDraft ? (
          <button
            type="button"
            className={`doc-context-chip draft ${activeDraft.id === currentDocId ? 'active' : ''}`}
            title={activeDraft.path}
            onClick={() => onSelectDoc(activeDraft)}
          >
            <Icon name="pencil" size={11} />
            <span>{activeDraft.path.split(/[\\/]/).at(-1) ?? activeDraft.path}</span>
          </button>
        ) : canPinCurrentAsDraft ? (
          <button
            type="button"
            className="doc-context-chip ghost"
            onClick={onPinCurrentAsDraft}
          >
            <Icon name="pin" size={11} />
            <span>{tr('Pin as Active Draft')}</span>
          </button>
        ) : (
          <span className="doc-context-empty">{tr('No active draft')}</span>
        )}
      </div>

      {references.length > 0 || templates.length > 0 ? (
        <div className="doc-context-refs" role="list" aria-label={tr('Reference shelf')}>
          <span className="doc-context-slot-label">{tr('References')}</span>
          {references.map((doc) => {
            const name = doc.path.split(/[\\/]/).at(-1) ?? doc.path
            const isCurrent = doc.id === currentDocId
            const isComparing = compareOpen && comparePartnerId === doc.id
            return (
              <div key={doc.id} role="listitem" className={`doc-context-ref-group ${isCurrent ? 'active' : ''}`}>
                <button
                  type="button"
                  className="doc-context-chip ref"
                  title={`${doc.path} (${tr('Read-only')})`}
                  onClick={() => onSelectDoc(doc)}
                >
                  <Icon name="book" size={11} />
                  <span>{name}</span>
                </button>
                {!isCurrent ? (
                  <button
                    type="button"
                    className={`doc-context-compare-btn ${isComparing ? 'active' : ''}`}
                    title={tr('Compare side-by-side')}
                    aria-label={tr('Compare side-by-side')}
                    onClick={() => onCompareDoc(doc)}
                  >
                    <Icon name="rectangle.split.1x2" size={11} />
                  </button>
                ) : null}
              </div>
            )
          })}
          {templates.map((doc) => {
            const name = doc.path.split(/[\\/]/).at(-1) ?? doc.path
            const isCurrent = doc.id === currentDocId
            const role = getRole(doc.id)
            return (
              <button
                key={doc.id}
                type="button"
                className={`doc-context-chip template ${isCurrent ? 'active' : ''}`}
                title={`${doc.path} (${role === 'template' ? tr('Locked template') : tr('Template')})`}
                onClick={() => onSelectDoc(doc)}
              >
                <Icon name="lock" size={11} />
                <span>{name}</span>
              </button>
            )
          })}
        </div>
      ) : null}

      {onImportTemplate ? (
        <button
          type="button"
          className="doc-context-chip ghost doc-context-import"
          title={tr('Upload .docx template')}
          onClick={onImportTemplate}
        >
          <Icon name="doc.badge.plus" size={11} />
          <span>{tr('Upload template')}</span>
        </button>
      ) : null}
    </div>
  )
}

export function DocTemplateFillSheet({
  open,
  botId,
  templatePath,
  lockedTemplate = false,
  onClose,
  onFilled,
}: {
  open: boolean
  botId: string
  templatePath: string
  lockedTemplate?: boolean
  onClose: () => void
  onFilled: (outputPath: string) => void
}) {
  const tr = useTr()
  const store = useStore()
  const [inspecting, setInspecting] = useState(false)
  const [info, setInfo] = useState<DocTemplateInspectResult | null>(null)
  const [values, setValues] = useState<Record<string, string>>({})
  const [outputPath, setOutputPath] = useState('')
  const [filling, setFilling] = useState(false)
  const [aiDrafting, setAiDrafting] = useState(false)
  const [error, setError] = useState('')

  const loadedKeyRef = useRef('')

  const loadTemplate = useCallback(async () => {
    setInspecting(true)
    setError('')
    try {
      const client = await store.ready()
      const res = await client.previewTemplateInspect(botId, templatePath)
      setInfo(res)
      const initialValues: Record<string, string> = {}
      for (const field of res.placeholders) initialValues[field] = ''
      setValues(initialValues)
      const defaultOut = templatePath.replace(/\.docx$/i, '-filled.docx')
      setOutputPath(defaultOut === templatePath ? `${templatePath}-filled.docx` : defaultOut)
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err))
    } finally {
      setInspecting(false)
    }
  }, [botId, store, templatePath])

  useEffect(() => {
    if (!open || !templatePath) {
      loadedKeyRef.current = ''
      return
    }
    const key = `${botId}:${templatePath}`
    if (loadedKeyRef.current !== key) {
      loadedKeyRef.current = key
      void loadTemplate()
    }
  }, [open, botId, templatePath, loadTemplate])

  const handleAiSuggest = async () => {
    if (!info?.placeholders.length) return
    setAiDrafting(true)
    setError('')
    try {
      const bot = store.bots.get(botId)
      const ctx = sideContext(store.allEntries(botId), bot?.name ?? '')
      const client = await store.ready()
      const prompt = `Extract values from the conversation for these DOCX template fields: ${info.placeholders.join(', ')}. Reply ONLY with a flat JSON object mapping field names to string values. Leave unknown fields as empty string "".`
      const { answer } = await client.sideAsk(botId, prompt, ctx, [])
      const jsonMatch = answer.match(/\{[\s\S]*\}/)
      if (!jsonMatch) throw new Error(tr('Could not parse suggested field values from AI response.'))
      const parsed = JSON.parse(jsonMatch[0]) as Record<string, unknown>
      setValues((prev) => {
        const next = { ...prev }
        for (const key of info.placeholders) {
          const val = parsed[key]
          if (typeof val === 'string' && val.trim()) next[key] = val.trim()
        }
        return next
      })
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err))
    } finally {
      setAiDrafting(false)
    }
  }

  const normalizedOutput = outputPath.trim().replace(/^\.\//, '')
  const normalizedTemplate = templatePath.trim().replace(/^\.\//, '')
  const wouldOverwriteTemplate = Boolean(normalizedOutput && normalizedOutput === normalizedTemplate)

  const handleFill = async () => {
    if (!normalizedOutput || wouldOverwriteTemplate) return
    setFilling(true)
    setError('')
    try {
      const client = await store.ready()
      const res = await client.previewTemplateFill(botId, templatePath, normalizedOutput, values)
      onFilled(res.relativePath)
      onClose()
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err))
    } finally {
      setFilling(false)
    }
  }

  return (
    <Sheet open={open} onClose={onClose} width={540} maxHeight="82vh">
      <SheetPage>
        <ModalHeader
          icon="doc.text"
          title={tr('Fill DOCX template')}
          subtitle={templatePath}
          onClose={onClose}
        />
        <div className="doc-template-sheet-body">
          {error ? <div className="preview-error-strip">{error}</div> : null}
          {inspecting ? (
            <div className="doc-layout-status">
              <Spinner size={14} />
              <span>{tr('Scanning template placeholders…')}</span>
            </div>
          ) : info ? (
            <>
              <div className="doc-template-meta">
                <span>
                  {tr('{count} placeholders').replace('{count}', String(info.placeholders.length))}
                  {` · ${info.tableCount} ${tr('tables')} · ${info.headerCount + info.footerCount} ${tr('headers/footers')}`}
                </span>
                {info.placeholders.length > 0 ? (
                  <Button kind="secondary" disabled={aiDrafting} onClick={() => void handleAiSuggest()}>
                    {aiDrafting ? tr('Drafting…') : tr('Auto-fill from chat')}
                  </Button>
                ) : null}
              </div>

              {info.placeholders.length === 0 ? (
                <div className="preview-empty">
                  {tr('No {{field}} or 【field】 placeholders found in this template.')}
                </div>
              ) : (
                <div className="doc-template-fields">
                  {info.placeholders.map((field) => (
                    <label key={field} className="doc-template-field">
                      <span className="doc-template-label">{field}</span>
                      <input
                        className="field-box doc-template-input"
                        value={values[field] ?? ''}
                        placeholder={field}
                        onChange={(e) => setValues((prev) => ({ ...prev, [field]: e.target.value }))}
                      />
                    </label>
                  ))}
                </div>
              )}

              <label className="doc-template-field">
                <span className="doc-template-label">
                  {tr('Output file (.docx)')}
                  {lockedTemplate ? ` · ${tr('Template locked')}` : ''}
                </span>
                <input
                  className="field-box doc-template-input"
                  value={outputPath}
                  onChange={(e) => setOutputPath(e.target.value)}
                />
                {wouldOverwriteTemplate ? (
                  <span className="doc-rewrite-error">
                    {tr('Locked template cannot be overwritten; pick a new output path.')}
                  </span>
                ) : null}
              </label>
            </>
          ) : null}
        </div>
        <div className="doc-template-sheet-footer">
          <Button kind="secondary" onClick={onClose}>{tr('Cancel')}</Button>
          <Button
            kind="primary"
            disabled={filling || inspecting || !info || !normalizedOutput || wouldOverwriteTemplate}
            onClick={() => void handleFill()}
          >
            {filling ? tr('Generating…') : tr('Generate filled DOCX')}
          </Button>
        </div>
      </SheetPage>
    </Sheet>
  )
}

export function DocRewritePopover({
  botId,
  selectedText,
  anchorRect,
  containerRect,
  readOnly,
  onApply,
  onSendToSideAsk,
  onClose,
}: {
  botId: string
  selectedText: string
  anchorRect?: RectBoxPx
  containerRect: RectBoxPx
  readOnly: boolean
  onApply: (replacement: string) => Promise<void>
  onSendToSideAsk?: (text: string) => void
  onClose: () => void
}) {
  const tr = useTr()
  const store = useStore()
  const [instruction, setInstruction] = useState('')
  const [proposed, setProposed] = useState('')
  const [generating, setGenerating] = useState(false)
  const [applying, setApplying] = useState(false)
  const [error, setError] = useState('')

  const pos = computeCommentEditorPosition({
    anchorRect,
    containerRect,
    width: 340,
    height: proposed ? 310 : 214,
  })

  const inlineDiff = useMemo(
    () => (proposed ? diffInlineText(selectedText, proposed) : null),
    [proposed, selectedText],
  )

  const runRewrite = async (customPrompt?: string) => {
    const prompt = (customPrompt ?? instruction).trim()
    if (!prompt) return
    setInstruction(prompt)
    setGenerating(true)
    setError('')
    try {
      const bot = store.bots.get(botId)
      const ctx = sideContext(store.allEntries(botId), bot?.name ?? '')
      const quote: SideQuote = { author: 'Document', text: selectedText, part: true }
      const client = await store.ready()
      const res = await client.sideAsk(botId, prompt, ctx, [], quote, 'rewrite')
      setProposed(res.answer.trim())
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err))
    } finally {
      setGenerating(false)
    }
  }

  const handleApply = async () => {
    if (!proposed.trim() || readOnly) return
    setApplying(true)
    setError('')
    try {
      await onApply(proposed)
      onClose()
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err))
    } finally {
      setApplying(false)
    }
  }

  return (
    <div
      className="preview-comment-editor preview-popover doc-rewrite-popover"
      role="dialog"
      aria-label={tr('Rewrite selection')}
      data-placement={pos.placement}
      style={{ left: `${pos.left}px`, top: `${pos.top}px`, width: `${pos.width}px` }}
    >
      <div className="preview-popover-head">
        <strong>{tr('Rewrite selection')}</strong>
        <button type="button" onClick={onClose} aria-label={tr('Close')}>×</button>
      </div>
      <div className="doc-rewrite-excerpt" title={selectedText}>
        {selectedText}
      </div>
      <div className="doc-rewrite-presets">
        {[
          { key: 'Concise', prompt: '精简浓缩这段表述，保留核心信息' },
          { key: 'Formal', prompt: '改为严谨正式的书面公文/合同表述' },
          { key: 'Polish', prompt: '润色语句，修正语法并提升可读性' },
        ].map((preset) => (
          <button
            key={preset.key}
            type="button"
            className="doc-rewrite-chip"
            disabled={generating}
            onClick={() => void runRewrite(preset.prompt)}
          >
            {tr(preset.key)}
          </button>
        ))}
      </div>
      <textarea
        autoFocus
        value={instruction}
        placeholder={tr('How should this paragraph be rewritten?')}
        onChange={(e) => setInstruction(e.target.value)}
        onKeyDown={(e) => {
          if ((e.metaKey || e.ctrlKey) && e.key === 'Enter') {
            e.preventDefault()
            void runRewrite()
          } else if (e.key === 'Escape') {
            e.preventDefault()
            onClose()
          }
        }}
      />
      {error ? <div className="doc-rewrite-error">{error}</div> : null}
      {inlineDiff ? (
        <div className="doc-rewrite-diff">
          <div className="doc-diff-old-line">
            {inlineDiff.oldSpans.map((span, i) => (
              <span key={i} className={span.kind === 'delete' ? 'doc-diff-del' : undefined}>{span.text}</span>
            ))}
          </div>
          <div className="doc-diff-new-line">
            {inlineDiff.newSpans.map((span, i) => (
              <span key={i} className={span.kind === 'insert' ? 'doc-diff-ins' : undefined}>{span.text}</span>
            ))}
          </div>
        </div>
      ) : null}
      <div className="preview-popover-actions">
        {onSendToSideAsk ? (
          <button
            type="button"
            onClick={() => {
              onSendToSideAsk(selectedText)
              onClose()
            }}
          >
            {tr('Side question')}
          </button>
        ) : null}
        <button type="button" disabled={generating || !instruction.trim()} onClick={() => void runRewrite()}>
          {generating ? tr('Rewriting…') : tr('Rewrite')}
        </button>
        {proposed && !readOnly ? (
          <button type="button" className="primary" disabled={applying} onClick={() => void handleApply()}>
            {applying ? tr('Applying…') : tr('Apply to draft')}
          </button>
        ) : null}
      </div>
    </div>
  )
}
