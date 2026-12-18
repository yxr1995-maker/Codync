import { useContext } from 'react'
import type { Entry } from '@shared/models'
import { Icon } from '../../components/Icon'
import { HStack, VStack } from '../../components/Stack'
import { Text } from '../../components/Text'
import { useTr } from '../../lib/use-language'
import { useStore as useLiveStore } from '../../store/context'
import { OpenWorkflow } from '../NavRail'
import { handoffDurationMs, runClock } from '../workflows/workflow'
import './permission-card.css'

/**
 * Terminal workflow run handoff card posted back into the initiating or owning bot chat
 * once a workflow run ends (`done` | `failed` | `stopped`).
 */
export function WorkflowHandoffCard({ entry }: { entry: Entry }) {
  const tr = useTr()
  const store = useLiveStore()
  const openWorkflow = useContext(OpenWorkflow)
  const handoff = entry.data.workflowHandoff
  if (!handoff) return null

  const iconName = handoff.status === 'done'
    ? 'checkmark.circle.fill'
    : handoff.status === 'failed'
      ? 'exclamationmark.triangle.fill'
      : 'clock'
  const statusLabel = handoff.status === 'done'
    ? tr('Done')
    : handoff.status === 'failed'
      ? tr('Failed')
      : tr('Stopped')
  const runLabel = handoff.runNumber > 0
    ? tr('Run {number}').replaceAll('{number}', String(handoff.runNumber))
    : null
  const durationMs = handoffDurationMs(handoff)
  const bodyLabel = handoff.error ? tr('Error') : handoff.output ? tr('Output') : null
  const bodyText = handoff.error || handoff.output || ''

  return (
    <div className="agent-inset">
      <VStack gap={12} className="permission-card workflow-handoff-card" data-run-id={handoff.runId} data-status={handoff.status}>
        <VStack gap={4}>
          <HStack gap={8} align="center" className="workflow-card-header">
            <Icon name={iconName} size={13} color="var(--secondary)" />
            <Text size="caption" weight="semibold" tone="text" truncate grow>
              {tr('Workflow')} · {handoff.workflowTitle || tr('Workflow')}
            </Text>
            {openWorkflow ? (
              <button
                type="button"
                className="approval-card-details"
                onClick={() => openWorkflow(store.computer.id, handoff.workflowId, handoff.runId, 'handoff_card')}
              >
                <Text size="caption" weight="medium" tone="secondary">{tr('Open workflow')}</Text>
                <span className="disclosure-chevron"><Icon name="chevron.right" size={8} weight="semibold" /></span>
              </button>
            ) : null}
          </HStack>

          <HStack gap={8} align="center" className="approval-card-meta">
            <Text size="caption" weight="medium" tone={handoff.status === 'failed' ? 'danger' : 'secondary'}>
              {statusLabel}
            </Text>
            {runLabel ? <Text size="caption" tone="secondary">{runLabel}</Text> : null}
            {durationMs !== null ? (
              <Text size="caption" tone="tertiary" tabular>{runClock(0, durationMs)}</Text>
            ) : null}
            {handoff.failedStepTitle ? (
              <Text size="caption" tone="danger" truncate>{handoff.failedStepTitle}</Text>
            ) : null}
          </HStack>
        </VStack>

        {bodyText ? (
          <VStack gap={2} className="workflow-handoff-body-wrap">
            {bodyLabel ? <Text size="caption" weight="semibold" tone="secondary">{bodyLabel}</Text> : null}
            <Text as="div" size="footnote" tone={handoff.error ? 'danger' : 'text'} lines={6} className="selectable workflow-card-context">
              {bodyText}
            </Text>
          </VStack>
        ) : null}
      </VStack>
    </div>
  )
}
