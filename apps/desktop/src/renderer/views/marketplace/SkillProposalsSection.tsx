import { useEffect, useState } from 'react'
import { fill } from '@shared/fill'
import { buildApproveSkillProposalPayload, pendingSkillProposals, type SkillProposal } from '@shared/distill'
import { Button, CardForm, CardSection, IconButton, Spinner, ValueRow } from '../../components/Controls'
import { Icon } from '../../components/Icon'
import { ModalHeader, SheetPage } from '../../components/Overlay'
import { HStack, VStack } from '../../components/Stack'
import { Text } from '../../components/Text'
import { useModel } from '../../lib/observable'
import { useTr } from '../../lib/use-language'
import { useStore } from '../../store/context'
import { errorText } from './market-models'
import { ErrorText, Field, FormSheet } from './pieces'

/** Pending distilled skill proposals shown at the top of Extensions → Skills; hidden when 0 pending or unsupported. */
export function SkillProposalsSection({ onApproved }: { onApproved: () => void }) {
  const tr = useTr()
  const store = useStore()
  useModel(store)
  const [viewing, setViewing] = useState<SkillProposal | null>(null)
  const [busyId, setBusyId] = useState<string | null>(null)
  const [error, setError] = useState<string | null>(null)

  useEffect(() => {
    if (store.connection.kind === 'online' && !store.distillUnsupported) {
      void store.refreshDistill()
    }
  }, [store, store.connection.kind])

  const pending = pendingSkillProposals(store.distillSkillProposals)
  if (store.distillUnsupported || pending.length === 0) return null

  const dismissRow = async (id: string) => {
    if (busyId !== null) return
    setBusyId(id)
    setError(null)
    try {
      await store.dismissSkillProposal(id)
      if (viewing?.id === id) setViewing(null)
    } catch (e) {
      setError(errorText(e))
    } finally {
      setBusyId(null)
    }
  }

  return (
    <div className="distill-proposals-wrap">
      <CardSection
        title={fill(tr('Pending skill proposals ({count})'), { count: String(pending.length) })}
        fold="skills.proposals"
      >
        {pending.map((proposal) => {
          const botName = store.bots.get(proposal.sourceBotId)?.name ?? proposal.sourceBotId
          const modeLabel =
            proposal.action.kind === 'createNew'
              ? tr('New skill')
              : fill(tr('Update · {name}'), { name: proposal.action.targetSkillName })
          return (
            <div key={proposal.id} className="distill-proposal-row">
              <button
                type="button"
                className="distill-proposal-open"
                disabled={busyId !== null}
                onClick={() => setViewing(proposal)}
              >
                <VStack as="span" gap={4} grow shrink>
                  <HStack as="span" gap={8} align="center" wrap>
                    <Text size="body" weight="medium" tone="text" truncate>
                      {proposal.name}
                    </Text>
                    <span className="market-plugin-pill">{modeLabel}</span>
                  </HStack>
                  {proposal.description ? (
                    <Text size="subheadline" tone="secondary" lines={2}>
                      {proposal.description}
                    </Text>
                  ) : null}
                  <Text size="caption" tone="tertiary" truncate>
                    {`${botName} · ${proposal.sourceTitle}`}
                  </Text>
                </VStack>
              </button>
              <HStack gap={8} align="center" className="distill-proposal-actions">
                <button
                  type="button"
                  className="capsule-action agent-step-action"
                  disabled={busyId !== null}
                  onClick={() => setViewing(proposal)}
                >
                  {tr('Review')}
                </button>
                {busyId === proposal.id ? (
                  <Spinner />
                ) : (
                  <IconButton
                    title="Dismiss"
                    icon="xmark"
                    disabled={busyId !== null}
                    onClick={() => void dismissRow(proposal.id)}
                  />
                )}
              </HStack>
            </div>
          )
        })}
        {error ? <ErrorText text={error} /> : null}
      </CardSection>

      <FormSheet
        open={viewing !== null}
        onClose={() => {
          if (busyId === null) setViewing(null)
        }}
        width={560}
        height={600}
        fixed
      >
        {viewing ? (
          <SkillProposalDetailSheet
            key={viewing.id}
            proposal={viewing}
            onClose={() => setViewing(null)}
            onApproved={() => {
              onApproved()
              setViewing(null)
            }}
          />
        ) : null}
      </FormSheet>
    </div>
  )
}

function SkillProposalDetailSheet({
  proposal,
  onClose,
  onApproved,
}: {
  proposal: SkillProposal
  onClose: () => void
  onApproved: () => void
}) {
  const tr = useTr()
  const store = useStore()
  const [name, setName] = useState(proposal.name)
  const [description, setDescription] = useState(proposal.description)
  const [instructions, setInstructions] = useState(proposal.instructions)
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState<string | null>(null)

  const sourceBotName = store.bots.get(proposal.sourceBotId)?.name ?? proposal.sourceBotId
  const isUpdate = proposal.action.kind === 'updateExisting'
  const patchPreview =
    proposal.action.kind === 'updateExisting'
      ? proposal.action.patchMarkdown.trim() || proposal.instructions.trim()
      : ''
  const canApprove = !busy && (isUpdate ? true : name.trim().length > 0 && instructions.trim().length > 0)

  const approve = async () => {
    if (!canApprove) return
    setBusy(true)
    setError(null)
    try {
      await store.approveSkillProposal(
        buildApproveSkillProposalPayload(proposal, {
          name,
          description,
          instructions,
        }),
      )
      onApproved()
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
      await store.dismissSkillProposal(proposal.id)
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
        icon="sparkles"
        title={tr('Skill proposal')}
        trailing={busy ? <Spinner /> : undefined}
      />
      <CardForm>
        <CardSection title="Proposal details">
          {[
            <ValueRow key="mode" label="Mode">
              <HStack as="span" gap={6} align="center">
                <Icon
                  name={proposal.action.kind === 'createNew' ? 'plus.circle' : 'arrow.triangle.2.circlepath'}
                  size={13}
                  color="var(--secondary)"
                />
                <Text tone="text">
                  {proposal.action.kind === 'createNew' ? tr('New skill') : tr('Update existing skill')}
                </Text>
              </HStack>
            </ValueRow>,
            ...(proposal.action.kind === 'updateExisting'
              ? [
                  <ValueRow key="target" label="Target skill">
                    <Text tone="text" truncate>
                      {`${proposal.action.targetSkillName} (${proposal.action.targetSkill})`}
                    </Text>
                  </ValueRow>,
                  <ValueRow key="similarity" label="Similarity">
                    <Text tabular tone="secondary">
                      {`${Math.round(proposal.action.similarityScore * 100)}%`}
                    </Text>
                  </ValueRow>,
                  proposal.action.patchSummary ? (
                    <ValueRow key="summary" label="Summary" detail={proposal.action.patchSummary} />
                  ) : null,
                ]
              : [
                  <ValueRow key="slug" label="Skill ID">
                    <Text tone="secondary">{proposal.action.suggestedSlug}</Text>
                  </ValueRow>,
                ]),
            <ValueRow key="source" label="Source" detail={proposal.sourceTitle}>
              <Text tone="secondary">{sourceBotName}</Text>
            </ValueRow>,
          ]}
        </CardSection>

        {isUpdate ? (
          <CardSection
            title="Patch preview"
            footer="Approving merges this patch into the existing skill without overwriting its current content."
          >
            {patchPreview ? (
              <pre className="distill-patch-preview selectable">{patchPreview}</pre>
            ) : (
              <Text size="subheadline" tone="secondary">
                {tr('None')}
              </Text>
            )}
          </CardSection>
        ) : null}

        <CardSection
          title="Skill"
          footer={isUpdate ? "Leave unchanged to keep the existing skill's name and description." : undefined}
        >
          <Field value={name} onChange={setName} placeholder="Name" label="Name" />
          <Field value={description} onChange={setDescription} placeholder="When to use it" lines={[2, 4]} label="Description" />
        </CardSection>

        {!isUpdate ? (
          <CardSection title="Instructions">
            <Field
              value={instructions}
              onChange={setInstructions}
              placeholder="Step by step, in plain words…"
              lines={[6, 16]}
              label="Instructions"
            />
          </CardSection>
        ) : null}

        {error ? (
          <CardSection>
            <ErrorText text={error} />
          </CardSection>
        ) : null}
      </CardForm>
      <div className="import-skills-footer">
        <Button kind="secondary" disabled={busy} onClick={() => void dismiss()}>
          Dismiss
        </Button>
        <Button kind="primary" disabled={!canApprove} onClick={() => void approve()}>
          Approve
        </Button>
      </div>
    </SheetPage>
  )
}
