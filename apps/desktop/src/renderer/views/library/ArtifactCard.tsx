import { useEffect } from 'react'
import type { ArtifactCard as Card } from '@shared/artifacts'
import { IconButton, Spinner } from '../../components/Controls'
import { Icon } from '../../components/Icon'
import { HStack, VStack } from '../../components/Stack'
import { Text } from '../../components/Text'
import { useTr } from '../../lib/use-language'
import { useStore } from '../../store/context'
import { InlineAppFrame } from '../InlineAppFrame'
import './library.css'

/** Interactive inline artifact canvas in the chat; only the footer or top-right expand button opens the full view. */
export function ArtifactCard({ botId, card, open }: { botId: string; card: Card; open: () => void }) {
  const tr = useTr()
  const store = useStore()
  const artifact = store.artifacts.byId.get(card.id)
  const html = store.artifacts.html.get(card.id)
  const failed = store.artifacts.failed.get(card.id)
  const title = artifact?.title ?? card.title
  const newest = artifact?.updatedAt
  useEffect(() => store.artifacts.load(store.client, botId, card.id, card.updatedAt), [store, store.client, botId, card.id, card.updatedAt, newest])
  return (
    <article className="artifact-card" aria-label={`${title}, ${tr('Artifact')}`}>
      {html ? (
        <InlineAppFrame
          source={{ kind: 'artifact', id: card.id, html }}
          title={title}
          onExpand={open}
        />
      ) : (
        <div className="inline-app-frame" aria-label={tr('Interactive preview')}>
          <div className="inline-app-frame-actions">
            <IconButton
              size={28}
              icon="arrow.up.left.and.arrow.down.right"
              title="Expand in right panel"
              className="inline-app-frame-expand"
              onClick={open}
            />
          </div>
          {failed ? (
            <VStack gap={4} className="inline-app-frame-state">
              <Text size="caption" tone="secondary">{failed}</Text>
            </VStack>
          ) : (
            <div className="inline-app-frame-state">
              <Spinner size={16} />
            </div>
          )}
        </div>
      )}
      <button
        type="button"
        className="artifact-card-footer"
        title={tr('Open in preview')}
        aria-label={`${title}, ${tr('Open in preview')}`}
        onClick={open}
      >
        <HStack gap={12}>
          <Icon name="chart.bar.doc.horizontal" size={24} color="var(--secondary)" />
          <VStack shrink>
            <Text size="subheadline" weight="semibold" truncate>{title}</Text>
            <Text size="caption" tone="secondary">{tr('Artifact')}</Text>
          </VStack>
        </HStack>
      </button>
    </article>
  )
}
