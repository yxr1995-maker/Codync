import { useContext, useState } from 'react'
import type { Entry } from '@shared/models'
import { Button, Spinner } from '../../components/Controls'
import { Icon } from '../../components/Icon'
import { HStack, Spacer, VStack } from '../../components/Stack'
import { Text } from '../../components/Text'
import { useTr } from '../../lib/use-language'
import { useStore as useLiveStore } from '../../store/context'
import { OpenWorkflow } from '../NavRail'
import './permission-card.css'

/**
 * Interactive workflow approval card rendered inline in chat (`entry.data.workflowApproval`).
 * Answering calls `decideWorkflowStep`, which settles the pending wait and synchronizes
 * canvas, chat, TUI, and NavRail dots via host events.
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
  const approval = entry.data.workflowApproval
  if (!approval) return null

  const pending = approval.status === 'pending'
  const statusIcon = approval.status === 'approved' ? 'checkmark' : approval.status === 'rejected' ? 'xmark' : 'clock'
  const statusText = approval.status === 'approved'
    ? tr('Approved')
    : approval.status === 'rejected'
      ? tr('Rejected')
      : tr('Stopped')
  const title = approval.workflowTitle || entry.data.workflowTitle || tr('Workflow')
  const question = approval.question || tr('Approve this step?')
  const isLong = question.length > 180 || (approval.context?.length ?? 0) > 160

  return (
    <div className="agent-inset">
      <VStack gap={10} className="permission-card workflow-approval-card" data-step-id={approval.stepId} data-status={approval.status}>
        <HStack gap={8} align="center" className="workflow-card-header">
          <Icon name="person.crop.circle.badge.checkmark" size={14} color={pending ? 'var(--warning)' : 'var(--secondary)'} />
          <Text size="caption" weight="semibold" tone="secondary" truncate>
            {tr('Workflow')} · {title}
          </Text>
          <Spacer />
          {openWorkflow ? (
            <button
              type="button"
              className="workflow-card-link"
              onClick={() => openWorkflow(store.computer.id, approval.workflowId, approval.runId)}
            >
              <Text size="caption" tone="accent">{tr('Open workflow')}</Text>
            </button>
          ) : null}
        </HStack>

        <Text as="div" size="headline" weight="semibold" tone="text" lines={expanded ? undefined : 4} className="selectable decision-card-question">
          {question}
        </Text>

        {approval.context ? (
          <Text as="div" size="footnote" tone="secondary" lines={expanded ? undefined : 3} className="selectable workflow-card-context">
            {approval.context}
          </Text>
        ) : null}

        {isLong ? (
          <div>
            <button type="button" className="workflow-card-link" onClick={() => setExpanded((value) => !value)}>
              <Text size="caption" tone="secondary">{tr(expanded ? 'Collapse' : 'Expand')}</Text>
            </button>
          </div>
        ) : null}

        {pending ? (
          <HStack gap={8} className="workflow-approval-actions">
            <Button disabled={answering !== null} onClick={() => decide(true)}>
              {answering === 'approve' ? <Spinner size={12} color="currentColor" /> : tr('Approve')}
            </Button>
            <Button kind="secondary" disabled={answering !== null} onClick={() => decide(false)}>
              {answering === 'reject' ? <Spinner size={12} color="currentColor" /> : tr('Reject')}
            </Button>
          </HStack>
        ) : (
          <HStack gap={6} align="center">
            <Icon name={statusIcon} size={11} color={approval.status === 'approved' ? 'var(--added)' : 'var(--secondary)'} />
            <Text size="caption" weight="medium" tone="secondary">{statusText}</Text>
          </HStack>
        )}
      </VStack>
    </div>
  )
}
