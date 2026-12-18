import { useContext } from 'react'
import { Button, CardForm, CardSection } from '../../components/Controls'
import { VStack } from '../../components/Stack'
import { Text } from '../../components/Text'
import { useModel } from '../../lib/observable'
import { useTr } from '../../lib/use-language'
import { useApp } from '../../store/context'
import type { BotStore } from '../../store/bot-store'
import { OpenExtensions } from '../NavRail'
import './plugins-settings.css'

/** Settings keeps its familiar entry, but one row hands management back to Extensions. */
export function PluginSettingsLink() {
  const tr = useTr()
  const app = useApp()
  const openExtensions = useContext(OpenExtensions)
  const store = useModel(app.local) as BotStore | null
  return (
    <CardForm>
      <CardSection title="Plugins">
        <div className="plugin-settings-link">
          <VStack gap={4} shrink>
            <Text weight="semibold" tone="text">{tr('Plugins')}</Text>
            <Text size="caption" tone="secondary">{tr('Plugins are installed, enabled and uninstalled in Extensions.')}</Text>
          </VStack>
          <Button kind="secondary" disabled={!store || !openExtensions} onClick={() => store && openExtensions?.(store.computer.id, { section: 'plugins' })}>
            {tr('Open Extensions')}
          </Button>
        </div>
      </CardSection>
    </CardForm>
  )
}
