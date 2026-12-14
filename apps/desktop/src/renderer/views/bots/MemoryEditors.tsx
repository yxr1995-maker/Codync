import { useEffect, useMemo, useRef, useState } from 'react'
import type { DiffLine, LineDiffResult } from '../../../shared/line-diff'
import { Button, CardForm, CardSection, IconButton, Spinner } from '../../components/Controls'
import { Icon } from '../../components/Icon'
import { AnchoredMenu, type MenuItem } from '../../components/Menu'
import { ModalHeader, SheetPage, useDismiss } from '../../components/Overlay'
import { HStack, VStack } from '../../components/Stack'
import { Text } from '../../components/Text'
import { errorText } from '../../lib/error-text'
import { useTr } from '../../lib/use-language'
import { useStore } from '../../store/context'
import { type MemoryEditResult, type MemoryFileDetail, type MemoryStore, versionLabel } from '../../store/memory-store'
import { relativeTime } from '../chat/chat-items'
import { ErrorText, Field, useBusyAction } from '../marketplace/pieces'
import { NOTE_CAP, noteTokens } from './memory-edits'
import { buildRollbackPreview, defaultSelectedVersionId, isRestorableVersion, type RollbackPreview } from './memory-history'

/** What the memory screen's form sheet is doing. */
export type Editing =
  | { kind: 'new'; shared: boolean }
  | { kind: 'history'; shared: boolean; name: string }
  | { kind: 'import' }

type Done = (result: MemoryEditResult) => void

/** The always-visible `⋯` that opens a row's or a heading's menu. */
export function MoreButton({ items }: { items: () => MenuItem[] }) {
  const [open, setOpen] = useState(false)
  const ref = useRef<HTMLButtonElement>(null)
  return <>
    <IconButton title="More" icon="ellipsis" size={24} buttonRef={ref} menuOpen={open} onClick={() => setOpen(true)} />
    <AnchoredMenu open={open} onClose={() => setOpen(false)} anchor={ref} items={items} />
  </>
}

/** Save: a spinner while it saves. */
export function SaveButton({ busy, disabled, onClick }: { busy: boolean; disabled: boolean; onClick: () => void }) {
  return busy ? <Spinner /> : <IconButton title="Save" icon="checkmark" disabled={disabled} onClick={onClick} />
}

/** A memory file that changed while the user was editing it: how it is now, to take or to write over. */
export function ConflictBox({ content, busy, theirs, mine }: { content: string | null; busy: boolean; theirs: () => void; mine: () => void }) {
  const tr = useTr()
  return <VStack gap={8}>
    <Text weight="semibold">{tr('Changed meanwhile')}</Text>
    <pre className="memory-file-text">{content ?? tr('Deleted.')}</pre>
    <HStack gap={8} justify="flex-end">
      <Button kind="secondary" onClick={theirs}>Use theirs</Button>
      {busy ? <Spinner /> : <Button onClick={mine}>Save mine</Button>}
    </HStack>
  </VStack>
}

/** A new note: its name, description, body and size. When one of that name exists, it shows, to keep or write over. */
export function NewNoteEditor({ memory, shared, onDone, onClose }: { memory: MemoryStore; shared: boolean; onDone: Done; onClose: () => void }) {
  const tr = useTr()
  const [draft, setDraft] = useState({ name: '', description: '', body: '' })
  const [conflict, setConflict] = useState<{ content: string | null; hash: string | null } | null>(null)
  const { busy, error, run } = useBusyAction()
  const set = (patch: Partial<typeof draft>) => setDraft({ ...draft, ...patch })
  const save = async (base: string | null) => {
    const change = { file: draft.name.trim(), base, description: draft.description, body: draft.body }
    const result = await run('save', () => memory.edit('saveMemoryFile', shared, change))
    if (!result) return
    if (result.conflict) setConflict(result.conflict)
    else onDone(result)
  }
  const tokens = noteTokens(draft.description, draft.body)
  const incomplete = !draft.name.trim() || !draft.description.trim()

  return <SheetPage>
    <ModalHeader icon="doc.text" title={tr('New note')}
      trailing={conflict ? null : <SaveButton busy={busy !== null} disabled={incomplete} onClick={() => void save(null)} />} />
    <CardForm>
      {conflict ? <CardSection><ConflictBox content={conflict.content} busy={busy !== null} theirs={onClose} mine={() => void save(conflict.hash)} /></CardSection> : null}
      {error ? <CardSection><ErrorText text={error} /></CardSection> : null}
      <CardSection>
        <Field value={draft.name} onChange={(name) => set({ name })} label="Name" placeholder="topic/name.md" mono />
      </CardSection>
      <CardSection>
        <Field value={draft.description} onChange={(description) => set({ description })} label="Description" placeholder="When the bot should read it" />
      </CardSection>
      <CardSection footer={<Text size="caption" tone={tokens > NOTE_CAP ? 'attention' : 'secondary'} tabular>
        {tr('{count} / 2,000 tokens').replaceAll('{count}', () => tokens.toLocaleString())}
      </Text>}>
        <Field value={draft.body} onChange={(body) => set({ body })} label="Body" lines={[10, 28]} mono />
      </CardSection>
    </CardForm>
  </SheetPage>
}

const LOAD_ERROR_FALLBACK = "Couldn't load version history."

/** A note's recent versions with line-by-line diff preview before restoring. */
export function NoteHistory({ memory, shared, name, onDone }: { memory: MemoryStore; shared: boolean; name: string; onDone: Done }) {
  const host = useStore()
  const tr = useTr()
  const dismiss = useDismiss()
  const [detail, setDetail] = useState<MemoryFileDetail | null>(null)
  const [loading, setLoading] = useState(true)
  const [loadError, setLoadError] = useState<string | null>(null)
  const [selectedId, setSelectedId] = useState<number | null>(null)
  const [busyVersionId, setBusyVersionId] = useState<number | null>(null)
  const [submitError, setSubmitError] = useState<string | null>(null)

  const mountedRef = useRef(true)
  const loadSeqRef = useRef(0)
  const submittingRef = useRef(false)

  useEffect(() => {
    mountedRef.current = true
    return () => { mountedRef.current = false }
  }, [])

  useEffect(() => {
    const seq = ++loadSeqRef.current
    submittingRef.current = false
    setLoading(true)
    setDetail(null)
    setLoadError(null)
    setSubmitError(null)
    setSelectedId(null)
    setBusyVersionId(null)

    void memory.file(name, shared).then(
      (next) => {
        if (!mountedRef.current || loadSeqRef.current !== seq) return
        setLoading(false)
        if (!next) {
          setLoadError(memory.error ?? LOAD_ERROR_FALLBACK)
          return
        }
        setDetail(next)
        setSelectedId(defaultSelectedVersionId(next))
      },
      (err: unknown) => {
        if (!mountedRef.current || loadSeqRef.current !== seq) return
        setLoading(false)
        setLoadError(errorText(err))
      },
    )
  }, [memory, name, shared])

  const selectedVersion = useMemo(() => {
    if (!detail || selectedId === null) return null
    return detail.versions.find((version) => version.id === selectedId) ?? null
  }, [detail, selectedId])

  const preview: RollbackPreview = useMemo(
    () => (detail ? buildRollbackPreview(detail.content, selectedVersion) : { kind: 'none' }),
    [detail, selectedVersion],
  )

  const selectVersion = (id: number) => {
    if (submittingRef.current || busyVersionId !== null) return
    setSelectedId(id)
    setSubmitError(null)
  }

  const confirmRestore = async () => {
    if (
      submittingRef.current ||
      busyVersionId !== null ||
      !detail ||
      preview.kind !== 'ready' ||
      !preview.canRestore
    ) {
      return
    }
    const seq = loadSeqRef.current
    const versionId = preview.version.id
    submittingRef.current = true
    setBusyVersionId(versionId)
    setSubmitError(null)
    try {
      const result = await memory.edit('restoreMemoryFile', shared, { file: name, version: versionId })
      if (!mountedRef.current || loadSeqRef.current !== seq) return
      onDone(result)
    } catch (e: unknown) {
      if (!mountedRef.current || loadSeqRef.current !== seq) return
      setSubmitError(errorText(e))
    } finally {
      if (loadSeqRef.current === seq) {
        submittingRef.current = false
        if (mountedRef.current) setBusyVersionId(null)
      }
    }
  }

  const shownError = submitError ?? (loadError === LOAD_ERROR_FALLBACK ? tr("Couldn't load version history.") : loadError)

  return <SheetPage>
    <ModalHeader icon="clock.arrow.circlepath" title={name} subtitle={tr('History')} />
    <CardForm>
      {shownError ? <CardSection><ErrorText text={shownError} /></CardSection> : null}
      {loading ? <CardSection><p className="memory-muted">{tr('Loading…')}</p></CardSection> : null}
      {!loading && detail && detail.versions.length === 0 ? (
        <CardSection><p className="memory-muted">{tr('No previous versions yet.')}</p></CardSection>
      ) : null}
      {!loading && detail && detail.versions.length > 0 ? <>
        <CardSection footer={<Text size="caption" tone="secondary">{tr('Select a version to preview changes before restoring.')}</Text>}>
          <div className="memory-version-list">
            {detail.versions.map((version) => {
              const isCurrent = version.content !== null && version.content === detail.content
              const isDeleted = version.content === null
              const restorable = isRestorableVersion(version, detail.content)
              const isSelected = version.id === selectedVersion?.id
              return (
                <button
                  key={version.id}
                  type="button"
                  className={`memory-version-row${isSelected ? ' selected' : ''}`}
                  aria-pressed={isSelected}
                  disabled={busyVersionId !== null}
                  onClick={() => selectVersion(version.id)}
                >
                  <VStack gap={4} grow>
                    <HStack gap={8} align="center" wrap>
                      <Text>{versionLabel(version, (id) => host.authorName(id))}</Text>
                      {isCurrent ? <Text size="caption" className="memory-version-tag">{tr('Current version')}</Text> : null}
                      {isDeleted ? <Text size="caption" className="memory-version-tag">{tr('Deleted version')}</Text> : null}
                    </HStack>
                    <Text size="caption" tone="secondary">{relativeTime.separator(version.at, tr)}</Text>
                  </VStack>
                  {isSelected
                    ? <Icon name="checkmark" size={12} weight="semibold" color="var(--text)" />
                    : restorable ? <Icon name="chevron.right" size={11} color="var(--tertiary)" /> : null}
                </button>
              )
            })}
          </div>
        </CardSection>
        {preview.kind !== 'none' ? (
          <CardSection
            title={tr('Diff preview')}
            accessory={preview.kind === 'ready' && preview.diff.kind === 'diff' ? (
              <HStack gap={8} align="center">
                <Text size="caption" tone="added" weight="semibold" tabular>+{preview.diff.added}</Text>
                <Text size="caption" tone="removed" weight="semibold" tabular>−{preview.diff.removed}</Text>
              </HStack>
            ) : undefined}
          >
            <VStack gap={12}>
              {preview.kind === 'deleted' ? (
                <p className="memory-muted">{tr('This version deleted the note and cannot be restored.')}</p>
              ) : <>
                <div className="memory-diff-meta">
                  <Text size="caption" weight="semibold" tone="secondary">{tr('Current → Selected version')}</Text>
                  <Text size="caption" tone="tertiary">
                    {versionLabel(preview.version, (id) => host.authorName(id))} · {relativeTime.separator(preview.version.at, tr)}
                  </Text>
                </div>
                <DiffPreviewBody diff={preview.diff} />
                {preview.canRestore ? (
                  <HStack gap={8} justify="flex-end" className="memory-diff-actions">
                    <Button kind="secondary" disabled={busyVersionId !== null} onClick={dismiss}>Cancel</Button>
                    {busyVersionId !== null
                      ? <Spinner />
                      : <Button onClick={() => void confirmRestore()}>Bring back this version</Button>}
                  </HStack>
                ) : null}
              </>}
            </VStack>
          </CardSection>
        ) : null}
      </> : null}
    </CardForm>
  </SheetPage>
}

function DiffPreviewBody({ diff }: { diff: LineDiffResult }) {
  const tr = useTr()
  switch (diff.kind) {
    case 'identical':
      return (
        <p className="memory-muted">
          {diff.lineEndingDiffOnly
            ? tr('Only line endings differ from the current version.')
            : tr('No differences from the current version.')}
        </p>
      )
    case 'too-large':
      return (
        <p className="memory-attention">
          {tr('Diff preview unavailable: this note is too large to compare line by line ({current} vs {target} lines).')
            .replaceAll('{current}', () => String(diff.currentLines))
            .replaceAll('{target}', () => String(diff.targetLines))}
        </p>
      )
    case 'diff': {
      const shown = diff.hunks.reduce((sum, hunk) => sum + hunk.lines.length, 0)
      return (
        <VStack gap={8}>
          <div className="memory-diff-box" role="region" aria-label={tr('Diff preview')}>
            <div className="memory-diff-lines">
              {diff.hunks.map((hunk, hunkIdx) => (
                <div key={`hunk-${hunkIdx}`}>
                  {hunk.omittedBefore > 0 ? <FoldNotice count={hunk.omittedBefore} /> : null}
                  {hunk.lines.map((line, lineIdx) => <DiffLineRow key={`line-${hunkIdx}-${lineIdx}`} line={line} />)}
                </div>
              ))}
              {diff.omittedAfter > 0 ? <FoldNotice count={diff.omittedAfter} /> : null}
            </div>
          </div>
          {diff.truncated ? (
            <Text size="caption" tone="secondary">
              {tr('Showing first {shown} diff lines ({omitted} more omitted).')
                .replaceAll('{shown}', () => String(shown))
                .replaceAll('{omitted}', () => String(diff.omittedDisplayLines))}
            </Text>
          ) : null}
        </VStack>
      )
    }
    default: {
      const _exhaustive: never = diff
      return _exhaustive
    }
  }
}

function FoldNotice({ count }: { count: number }) {
  const tr = useTr()
  const label = count === 1
    ? tr('1 unchanged line hidden')
    : tr('{count} unchanged lines hidden').replaceAll('{count}', () => String(count))
  return <div className="memory-diff-fold">{label}</div>
}

function DiffLineRow({ line }: { line: DiffLine }) {
  const sign = line.kind === 'add' ? '+' : line.kind === 'remove' ? '−' : ' '
  return (
    <div className={`memory-diff-line ${line.kind}`}>
      <span className="memory-diff-num" aria-hidden>{line.oldLine ?? ''}</span>
      <span className="memory-diff-num" aria-hidden>{line.newLine ?? ''}</span>
      <span className="memory-diff-sign" aria-hidden>{sign}</span>
      <span className="memory-diff-text">{line.text}</span>
    </div>
  )
}
