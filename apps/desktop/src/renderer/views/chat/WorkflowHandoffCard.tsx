import { useContext } from 'react'
import type { Entry } from '@shared/models'
import { Button } from '../../components/Controls'
import { Icon } from '../../components/Icon'
import { HStack, Spacer, VStack } from '../../components/Stack'
import { Text } from '../../components/Text'
import { useTr } from '../../lib/use-language'
import { useStore as useLiveStore } from '../../store/context'
import { OpenWorkflow } from '../NavRail'
import { runClock } from '../workflows/workflow'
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
  const iconColor = handoff.status === 'done'
    ? 'var(--added)'
    : handoff.status === 'failed'
      ? 'var(--danger)'
      : 'var(--secondary)'
  const statusLabel = handoff.status === 'done'
    ? tr('Done')
    : handoff.status === 'failed'
      ? tr('Failed')
      : tr('Stopped')
  const runLabel = handoff.runNumber > 0
    ? tr('Run {number}').replaceAll('{number}', String(handoff.runNumber))
    : null
  const bodyLabel = handoff.error ? tr('Error') : handoff.output ? tr('Output') : null
  const bodyText = handoff.error || handoff.output || ''

  return (
    <div className="agent-inset">
      <VStack gap={8} className="permission-card workflow-handoff-card" data-run-id={handoff.runId} data-status={handoff.status}>
        <HStack gap={8} align="center" className="workflow-card-header">
          <Icon name={iconName} size={13} color={iconColor} />
          <Text size="caption" weight="semibold" tone="text" truncate>
            {tr('Workflow')} · {handoff.workflowTitle || tr('Workflow')}
          </Text>
          <Spacer />
          <Text size="caption" weight="medium" tone={handoff.status === 'failed' ? 'danger' : handoff.status === 'done' ? 'added' : 'secondary'}>
            {statusLabel}
          </Text>
        </HStack>

        <HStack gap={8} align="center">
          {runLabel ? <Text size="caption" tone="secondary">{runLabel}</Text> : null}
          {typeof handoff.durationMs === 'number' && handoff.durationMs >= 0 ? (
            <Text size="caption" tone="tertiary" tabular>{runClock(0, handoff.durationMs)}</Text>
          ) : null}
          {handoff.failedStepTitle ? (
            <Text size="caption" tone="danger" truncate>{handoff.failedStepTitle}</Text>
          ) : null}
        </HStack>

        {bodyText ? (
          <VStack gap={2} className="workflow-handoff-body-wrap">
            {bodyLabel ? <Text size="caption" weight="semibold" tone="secondary">{bodyLabel}</Text> : null}
            <Text as="div" size="footnote" tone={handoff.error ? 'danger' : 'text'} lines={6} className="selectable workflow-card-context">
              {bodyText}
            </Text>
          </VStack>
        ) : null}

        {openWorkflow ? (
          <HStack gap={8}>
            <Button kind="secondary" onClick={() => openWorkflow(store.computer.id, handoff.workflowId, handoff.runId)}>
              Open workflow
            </Button>
          </HStack>
        ) : null}
      </VStack>
    </div>
  )
}
