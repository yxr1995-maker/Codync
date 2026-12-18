import { useEffect, useState } from 'react'
import { fill } from '@shared/fill'
import { pendingWorkflowDrafts, workflowDraftNodeLabel, type WorkflowDraft } from '@shared/distill'
import { Button, CardForm, CardSection, Spinner, ValueRow } from '../../components/Controls'
import { Icon } from '../../components/Icon'
import { ModalHeader, Sheet, SheetPage } from '../../components/Overlay'
import { HStack, VStack } from '../../components/Stack'
import { Text } from '../../components/Text'
import { useModels } from '../../lib/observable'
import { useTr } from '../../lib/use-language'
import type { BotStore } from '../../store/bot-store'
import { errorText } from '../../lib/error-text'
import { ComputerBadge } from '../ComputerBadge'
import { ListSectionHeading } from '../ListSectionHeading'
import { canOpenWorkflows } from './pins'

/** Pending distilled workflow drafts shown at the top of the Workflows list; hidden when empty. */
export function WorkflowDraftsSection({
  stores,
  open,
}: {
  stores: BotStore[]
  open: (computerId: string, workflowId: string) => void
}) {
  const tr = useTr()
  useModels(stores)
  const [folded, setFolded] = useState(false)
  const [selected, setSelected] = useState<{ computerId: string; draft: WorkflowDraft } | null>(null)
  const [busy, setBusy] = useState(false)

  useEffect(() => {
    for (const store of stores) {
      if (canOpenWorkflows(store) && store.connection.kind === 'online' && !store.distillLoaded && !store.distillUnsupported) {
        void store.refreshDistill()
      }
    }
  }, [stores])

  const items = stores.flatMap((store) =>
    store.distillUnsupported || !canOpenWorkflows(store)
      ? []
      : pendingWorkflowDrafts(store.distillWorkflowDrafts).map((draft) => ({ store, draft })),
  )

  const selectedStore = selected ? (stores.find((s) => s.computer.id === selected.computerId) ?? null) : null
  if (items.length === 0 && !selected) return null

  return (
    <>
      {items.length > 0 ? (
        <section className="thread-group" aria-label={tr('Suggested workflow drafts')}>
          <ListSectionHeading
            leading={<Icon name="sparkles" size={14} color="var(--secondary)" />}
            title={fill(tr('Suggested drafts ({count})'), { count: String(items.length) })}
            folded={folded}
            onFold={() => setFolded((f) => !f)}
          />
          <div className={`computer-roster-content ${folded ? 'collapsed' : ''}`} inert={folded} aria-hidden={folded}>
            <div className="thread-group-rows">
              {items.map(({ store, draft }) => (
                <button
                  key={`${store.computer.id}:${draft.id}`}
                  type="button"
                  className="thread-row"
                  title={draft.title}
                  onClick={() => setSelected({ computerId: store.computer.id, draft })}
                >
                  {stores.length > 1 ? <ComputerBadge computer={store.computer} size={14} /> : null}
                  <Text tone="text" truncate grow>
                    {draft.title}
                  </Text>
                  <Text size="caption" tone="tertiary" className="workflow-draft-tag">
                    {tr('Disabled draft')}
                  </Text>
                </button>
              ))}
            </div>
          </div>
        </section>
      ) : null}

      <Sheet
        open={selected !== null && selectedStore !== null}
        onClose={() => {
          if (!busy) setSelected(null)
        }}
        width={560}
        height={600}
      >
        {selected && selectedStore ? (
          <WorkflowDraftSheet
            key={selected.draft.id}
            store={selectedStore}
            draft={selected.draft}
            busy={busy}
            setBusy={setBusy}
            onClose={() => setSelected(null)}
            onApproved={(workflowId) => {
              setSelected(null)
              open(selectedStore.computer.id, workflowId)
            }}
          />
        ) : null}
      </Sheet>
    </>
  )
}

function WorkflowDraftSheet({
  store,
  draft,
  busy,
  setBusy,
  onClose,
  onApproved,
}: {
  store: BotStore
  draft: WorkflowDraft
  busy: boolean
  setBusy: (busy: boolean) => void
  onClose: () => void
  onApproved: (workflowId: string) => void
}) {
  const tr = useTr()
  const [title, setTitle] = useState(draft.title)
  const [error, setError] = useState<string | null>(null)

  const botIds = Array.from(new Set([draft.sourceBotId, ...draft.crossBotIds].filter(Boolean)))
  const botName = (id: string) => store.bots.get(id)?.name ?? id
  const trimmedTitle = title.trim()

  const prunedParts: string[] = []
  if (draft.pruneStats.droppedFailed > 0) {
    prunedParts.push(fill(tr('{count} failed'), { count: String(draft.pruneStats.droppedFailed) }))
  }
  if (draft.pruneStats.droppedRollbacks > 0) {
    prunedParts.push(fill(tr('{count} rollbacks'), { count: String(draft.pruneStats.droppedRollbacks) }))
  }
  if (draft.pruneStats.droppedSuperseded > 0) {
    prunedParts.push(fill(tr('{count} superseded'), { count: String(draft.pruneStats.droppedSuperseded) }))
  }
  if (draft.pruneStats.droppedSkipped > 0) {
    prunedParts.push(fill(tr('{count} skipped'), { count: String(draft.pruneStats.droppedSkipped) }))
  }

  const approveAsDraft = async () => {
    if (busy || !trimmedTitle) return
    setBusy(true)
    setError(null)
    try {
      const res = await store.approveWorkflowDraft({
        id: draft.id,
        title: trimmedTitle,
        enable: false,
      })
      onApproved(res.workflow.id)
    } catch (e) {
      setError(errorText(e))
    } finally {
      setBusy(false)
    }
  }

  const dismiss = async () => {
    if (busy) return
    setBusy(true)
    setError(null)
    try {
      await store.dismissWorkflowDraft(draft.id)
      onClose()
    } catch (e) {
      setError(errorText(e))
    } finally {
      setBusy(false)
    }
  }

  return (
    <SheetPage>
      <ModalHeader
        icon="flowchart"
        title={tr('Suggested workflow draft')}
        trailing={busy ? <Spinner /> : undefined}
      />
      <CardForm>
        <CardSection
          title="Workflow draft"
          footer="Saved disabled by default so you can inspect steps and enable it when ready."
        >
          <ValueRow label="Default state">
            <Text tone="attention" weight="medium">
              {tr('Disabled draft')}
            </Text>
          </ValueRow>
          <input
            className="market-field"
            value={title}
            placeholder={tr('Title')}
            aria-label={tr('Title')}
            spellCheck={false}
            onChange={(e) => setTitle(e.target.value)}
          />
          {draft.description ? (
            <Text size="subheadline" tone="secondary" className="workflow-draft-desc">
              {draft.description}
            </Text>
          ) : null}
        </CardSection>

        <CardSection title="Pruned steps">
          <ValueRow
            label="Kept steps"
            detail={prunedParts.length ? fill(tr('Removed: {details}'), { details: prunedParts.join(', ') }) : null}
          >
            <Text tabular tone="secondary">
              {`${draft.pruneStats.keptSteps} / ${draft.pruneStats.originalSteps}`}
            </Text>
          </ValueRow>
          {draft.graph.nodes.map((node, index) => {
            const nodeTitle = workflowDraftNodeLabel(node, tr)
            const nodeBot = typeof node.fields?.botId === 'string' && node.fields.botId.trim()
              ? botName(node.fields.botId)
              : null
            return (
              <HStack key={node.id} gap={10} align="center" className="workflow-draft-step">
                <Text size="caption" tone="tertiary" tabular>
                  {`${index + 1}.`}
                </Text>
                <VStack gap={2} grow shrink>
                  <Text size="body" tone="text" truncate>
                    {nodeTitle}
                  </Text>
                  <Text size="caption" tone="secondary" truncate>
                    {nodeBot ? `${node.kind} · ${nodeBot}` : node.kind}
                  </Text>
                </VStack>
              </HStack>
            )
          })}
        </CardSection>

        <CardSection title="Involved bots">
          {botIds.length === 0 ? (
            <Text size="subheadline" tone="secondary">
              {tr('None')}
            </Text>
          ) : (
            <div className="workflow-draft-bots">
              {botIds.map((id) => (
                <span key={id} className="workflow-draft-bot-pill">
                  {botName(id)}
                </span>
              ))}
            </div>
          )}
        </CardSection>

        <CardSection title="Approval checkpoints">
          {draft.approvalCheckpoints.length === 0 ? (
            <Text size="subheadline" tone="secondary">
              {tr('No approval checkpoints inserted')}
            </Text>
          ) : (
            draft.approvalCheckpoints.map((cp) => (
              <VStack key={cp.nodeId} gap={4} className="workflow-draft-checkpoint">
                <HStack gap={8} align="center">
                  <Text size="body" weight="medium" tone="text">
                    {cp.label}
                  </Text>
                  <span className="workflow-draft-bot-pill">{cp.category}</span>
                </HStack>
                <Text size="caption" tone="secondary">
                  {cp.question}
                </Text>
              </VStack>
            ))
          )}
        </CardSection>

        {error ? (
          <CardSection>
            <Text size="footnote" tone="danger" className="selectable">
              {tr(error)}
            </Text>
          </CardSection>
        ) : null}
      </CardForm>
      <div className="import-skills-footer">
        <Button kind="secondary" disabled={busy} onClick={() => void dismiss()}>
          Dismiss
        </Button>
        <Button kind="primary" disabled={busy || !trimmedTitle} onClick={() => void approveAsDraft()}>
          Approve & Save as Draft
        </Button>
      </div>
    </SheetPage>
  )
}
