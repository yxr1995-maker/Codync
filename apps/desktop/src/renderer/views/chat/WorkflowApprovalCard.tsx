import { useContext, useState } from 'react'
import type { Entry } from '@shared/models'
import { Reveal, Spinner } from '../../components/Controls'
import { Icon } from '../../components/Icon'
import { HStack, Spacer, VStack } from '../../components/Stack'
import { Text } from '../../components/Text'
import { useTr } from '../../lib/use-language'
import { useStore as useLiveStore } from '../../store/context'
import { OpenWorkflow } from '../NavRail'
import { OptionBadge } from './DecisionCard'
import './permission-card.css'

/**
 * Interactive workflow approval card rendered inline in chat (`entry.data.workflowApproval`).
 * Answering calls `decideWorkflowStep`, which settles the pending wait and synchronizes
 * canvas, chat, TUI, and NavRail dots via host events; settled approvals fold to one line.
 */
export function WorkflowApprovalCard({ entry, answering, decide }: {
  entry: Entry
  answering: string | null
  decide: (approved: boolean) => void
}) {
  const tr = useTr()
  const store = useLiveStore()
  const openWorkflow = useContext(OpenWorkflow)
  const [expanded, setExpanded] = useState(false)
  const [open, setOpen] = useState(false)
  const approval = entry.data.workflowApproval
  if (!approval) return null

  const pending = approval.status === 'pending'
  const statusText = approval.status === 'approved'
    ? tr('Approved')
    : approval.status === 'rejected'
      ? tr('Rejected')
      : tr('Stopped')
  const title = approval.workflowTitle || entry.data.workflowTitle || tr('Workflow')
  const question = approval.question || tr('Approve this step?')
  const isLong = question.length > 180 || (approval.context?.length ?? 0) > 160

  const openWorkflowAction = openWorkflow ? (
    <button
      type="button"
      className="approval-card-details"
      onClick={() => openWorkflow(store.computer.id, approval.workflowId, approval.runId, 'approval_card')}
    >
      <Text size="caption" weight="medium" tone="secondary">{tr('Open workflow')}</Text>
      <span className="disclosure-chevron"><Icon name="chevron.right" size={8} weight="semibold" /></span>
    </button>
  ) : null

  if (!pending) {
    return (
      <div className="agent-inset">
        <button
          type="button"
          className="request-line workflow-approval-card"
          data-step-id={approval.stepId}
          data-status={approval.status}
          aria-expanded={open}
          onClick={() => setOpen((value) => !value)}
        >
          <Icon name="person.crop.circle.badge.checkmark" size={12} color="var(--secondary)" />
          <Text size="subheadline" tone="secondary" truncate>{title}</Text>
          <Text size="caption" tone="tertiary" className="request-line-end">{statusText}</Text>
          <span className={`disclosure-chevron${open ? ' open' : ''}`}><Icon name="chevron.right" size={8} weight="semibold" /></span>
        </button>
        <Reveal show={open}>
          <VStack gap={6} className="request-detail">
            <Text as="div" size="footnote" tone="secondary" className="selectable workflow-card-context">{question}</Text>
            {approval.context ? (
              <Text as="div" size="caption" tone="tertiary" className="selectable workflow-card-context">{approval.context}</Text>
            ) : null}
            {openWorkflowAction ? <div>{openWorkflowAction}</div> : null}
          </VStack>
        </Reveal>
      </div>
    )
  }

  return (
    <div className="agent-inset">
      <VStack gap={12} className="permission-card approval-card workflow-approval-card" data-step-id={approval.stepId} data-status={approval.status}>
        <VStack gap={8}>
          <HStack gap={8} align="center" className="workflow-card-header">
            <Icon name="person.crop.circle.badge.checkmark" size={14} color="var(--warning)" />
            <Text size="caption" weight="semibold" tone="secondary" truncate grow>
              {tr('Workflow')} · {title}
            </Text>
            {openWorkflowAction}
          </HStack>

          <VStack gap={4}>
            <Text as="div" size="headline" weight="semibold" tone="text" lines={expanded ? undefined : 4} className="selectable decision-card-question">
              {question}
            </Text>

            {(approval.context || isLong) ? (
              <HStack gap={8} align="flex-end" className="approval-card-meta">
                {approval.context ? (
                  <Text as="div" size="footnote" tone="secondary" lines={expanded ? undefined : 3} grow className="selectable workflow-card-context">
                    {approval.context}
                  </Text>
                ) : (
                  <Spacer />
                )}
                {isLong ? (
                  <button
                    type="button"
                    className="approval-card-details"
                    aria-expanded={expanded}
                    onClick={() => setExpanded((value) => !value)}
                  >
                    <Text size="caption" weight="medium" tone="secondary">{tr('Details')}</Text>
                    <span className={`disclosure-chevron${expanded ? ' open' : ''}`}><Icon name="chevron.right" size={8} weight="semibold" /></span>
                  </button>
                ) : null}
              </HStack>
            ) : null}
          </VStack>
        </VStack>

        <VStack gap={2} className="decision-options">
          <button
            type="button"
            className={answering === null || answering === 'approve' ? 'decision-option approval-answer' : 'decision-option approval-answer dimmed'}
            disabled={answering !== null}
            onClick={() => decide(true)}
          >
            <OptionBadge>{answering === 'approve' ? <Spinner size={12} /> : 1}</OptionBadge>
            <Text size="body" tone="text" className="decision-option-label">{tr('Approve')}</Text>
          </button>
          <button
            type="button"
            className={answering === null || answering === 'reject' ? 'decision-option approval-answer' : 'decision-option approval-answer dimmed'}
            disabled={answering !== null}
            onClick={() => decide(false)}
          >
            <OptionBadge>{answering === 'reject' ? <Spinner size={12} /> : 2}</OptionBadge>
            <Text size="body" tone="text" className="decision-option-label">{tr('Reject')}</Text>
          </button>
        </VStack>
      </VStack>
    </div>
  )
}
