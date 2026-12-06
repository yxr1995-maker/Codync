import { useEffect, useState } from 'react'
import type { PluginSummary } from '@shared/models'
import { Button, CardForm, CardSection, Spinner, Switch } from '../../components/Controls'
import { Icon } from '../../components/Icon'
import { HStack, Spacer } from '../../components/Stack'
import { Text } from '../../components/Text'
import { useTr } from '../../lib/use-language'
import { useApp } from '../../store/context'
import type { BotStore } from '../../store/bot-store'
import { pluginFormatLabel } from '../bots/bot-plugin-assignment'
import { pluginMountIcon, pluginRowFacts } from '../settings/plugin-settings'
import { Dialog } from '../../components/Overlay'
import { PluginInstallSheet } from '../settings/PluginInstallSheet'
import { PluginSettingsForm } from '../settings/PluginSettingsForm'
import { uninstallPlugin, pluginUninstallSummary } from '../settings/plugin-install'
import { errorText, isMac, thisMac } from '../settings/parts'
import { isPluginApiV2 } from '../plugin-sandbox'
import type { InstalledConnector } from './market-models'
import { FormSheet } from './pieces'
import '../settings/plugins-settings.css'

/** Extensions → Plugins: the one place to install, enable and remove plugins. */
export function PluginsPanel({ connectors = [], onConnectors }: { connectors?: InstalledConnector[]; onConnectors?: () => void }) {
  const tr = useTr()
  const app = useApp()
  const store = app.local as BotStore | null
  const [installOpen, setInstallOpen] = useState(false)
  const [busyId, setBusyId] = useState<string | null>(null)
  const [error, setError] = useState<string | null>(null)
  const [notice, setNotice] = useState<string | null>(null)
  const [confirm, setConfirm] = useState<PluginSummary | null>(null)
  const [expanded, setExpanded] = useState<ReadonlySet<string>>(() => new Set())

  const online = !!store && store.connection.kind === 'online'
  useEffect(() => {
    if (online && store && !store.pluginsLoaded) void store.syncPlugins()
  }, [online, store])

  if (!store || !online) {
    return <CardForm>
      <Text tone="secondary">
        {isMac ? tr("Plugins are managed by This Mac's host, which isn't running.") : tr("Plugins are managed by {computer}'s host, which isn't running.").replaceAll('{computer}', () => thisMac)}
      </Text>
    </CardForm>
  }

  const run = async (id: string, op: () => Promise<void>) => {
    setBusyId(id)
    setError(null)
    setNotice(null)
    try {
      await op()
    } catch (cause) {
      setError(errorText(cause))
    } finally {
      setBusyId(null)
    }
  }

  const remove = () => {
    const plugin = confirm
    setConfirm(null)
    if (!plugin) return
    void run(plugin.id, async () => {
      const summary = pluginUninstallSummary(await uninstallPlugin(store, plugin.id))
      const parts: string[] = []
      if (summary.retainedSkills > 0) parts.push(tr('{count} skills kept').replaceAll('{count}', String(summary.retainedSkills)))
      if (summary.removedConnectors > 0) parts.push(tr('{count} connectors removed').replaceAll('{count}', String(summary.removedConnectors)))
      if (summary.promptMcpCredentialCleanup) parts.push(tr('MCP credentials may need manual cleanup.'))
      setNotice(parts.join(' · '))
    })
  }

  const toggle = (id: string) => setExpanded((current) => {
    const next = new Set(current)
    if (next.has(id)) next.delete(id)
    else next.add(id)
    return next
  })

  return (
    <>
      <div className="market-plugin-actions">
        <Text size="caption" tone="secondary">
          {store.pluginsLoaded ? tr('{count} plugins installed').replaceAll('{count}', String(store.plugins.length)) : tr('Loading plugins…')}
        </Text>
        <Spacer />
        <Button kind="secondary" disabled={busyId !== null} onClick={() => void run('__refresh__', () => store.syncPlugins(true))}>{tr('Refresh')}</Button>
        <Button kind="primary" onClick={() => setInstallOpen(true)}>{tr('Install')}</Button>
      </div>
      {error ?? store.pluginError ? <Text size="footnote" tone="danger">{error ?? store.pluginError}</Text> : null}
      {notice ? <Text size="footnote" tone="secondary">{notice}</Text> : null}
      {!store.pluginsLoaded ? <Spinner /> : store.plugins.length === 0 ? (
        <Text tone="secondary">{tr('No plugins on this computer yet. Install from a local folder, GitHub or marketplace.json.')}</Text>
      ) : (
        <CardForm>
          <CardSection>
            {store.plugins.map((plugin) => (
              <PluginEntry
                key={plugin.id}
                plugin={plugin}
                connectors={connectors}
                busy={busyId === plugin.id}
                expanded={expanded.has(plugin.id)}
                onToggleExpanded={() => toggle(plugin.id)}
                onEnabled={(on) => void run(plugin.id, () => (on ? store.enablePlugin(plugin.id) : store.disablePlugin(plugin.id)))}
                onReload={() => void run(plugin.id, () => store.reloadPlugin(plugin.id))}
                onUninstall={() => setConfirm(plugin)}
                onConnectors={onConnectors}
                store={store}
              />
            ))}
          </CardSection>
        </CardForm>
      )}
      <FormSheet open={installOpen} onClose={() => setInstallOpen(false)}>
        {installOpen ? <PluginInstallSheet store={store} /> : null}
      </FormSheet>
      <Dialog
        open={confirm !== null}
        title={tr('Uninstall plugin')}
        message={confirm ? tr('Uninstall {name}? Skills stay installed but are no longer enabled for bots. Check connector credentials yourself.').replaceAll('{name}', confirm.name) : ''}
        actions={[{ title: 'Uninstall', destructive: true, action: remove }]}
        onClose={() => setConfirm(null)}
      />
    </>
  )
}

/** One plugin row: what it adds, its switch, its uninstall, and the details it keeps folded away. */
function PluginEntry({ plugin, connectors, busy, expanded, onToggleExpanded, onEnabled, onReload, onUninstall, onConnectors, store }: {
  plugin: PluginSummary
  connectors: InstalledConnector[]
  busy: boolean
  expanded: boolean
  onToggleExpanded: () => void
  onEnabled: (on: boolean) => void
  onReload: () => void
  onUninstall: () => void
  onConnectors?: () => void
  store: BotStore
}) {
  const tr = useTr()
  const facts = pluginRowFacts(plugin)
  const skills = plugin.includedSkills ?? []
  const connectorIds = plugin.includedConnectors ?? plugin.mcpServers ?? []
  const format = pluginFormatLabel(plugin.pluginFormat)
  const needsSignIn = connectorIds.some((id) => connectors.find((connector) => connector.id === id)?.auth === 'signedOut')
  return (
    <div className="market-plugin-entry">
      <div className="market-plugin-row">
        <span className="market-plugin-glyph"><Icon name={pluginMountIcon(plugin)} size={16} color="var(--secondary)" /></span>
        <div className="market-plugin-copy">
          <HStack gap={8} align="center" className="market-plugin-name">
            <Text weight="medium" tone="text" truncate>{facts.name}</Text>
            <Text size="caption" tone="tertiary">{`v${plugin.version}`}</Text>
          </HStack>
          <Text size="caption" tone="secondary">{tr(facts.purpose)}</Text>
          <div className="market-plugin-pills">
            <span className="market-plugin-pill">{tr(facts.mountLabel)}</span>
            {skills.length ? <span className="market-plugin-pill">{tr('{count} skills').replaceAll('{count}', String(skills.length))}</span> : null}
            {connectorIds.length ? <span className="market-plugin-pill">{tr('{count} connectors').replaceAll('{count}', String(connectorIds.length))}</span> : null}
            {format ? <span className="market-plugin-pill">{format}</span> : null}
          </div>
        </div>
        <Switch on={plugin.enabled} disabled={busy} label={plugin.enabled ? 'Disable plugin' : 'Enable plugin'} onChange={onEnabled} />
        <Button kind="secondary" disabled={busy} onClick={onUninstall}>{tr('Uninstall')}</Button>
        <Button kind="secondary" onClick={onToggleExpanded}>{tr(expanded ? 'Hide details' : 'Show details')}</Button>
      </div>
      {expanded ? (
        <div className="market-plugin-detail">
          <Text size="caption" tone="tertiary">{tr('Permissions')}</Text>
          <Text size="caption" tone="secondary">
            {facts.capabilities.length ? facts.capabilities.map((capability) => tr(capability)).join(' · ') : tr('No extra permissions')}
          </Text>
          {skills.length ? <Text size="caption" tone="secondary">{tr('Skills: {names}').replaceAll('{names}', () => skills.join(' · '))}</Text> : null}
          {connectorIds.length ? <Text size="caption" tone="secondary">{tr('Connectors: {names}').replaceAll('{names}', () => connectorIds.join(' · '))}</Text> : null}
          {needsSignIn ? (
            <HStack gap={8} align="center">
              <Text size="caption" tone="secondary">{tr('Needs sign-in')}</Text>
              {onConnectors ? <Button kind="secondary" onClick={onConnectors}>{tr('Open Connectors')}</Button> : null}
            </HStack>
          ) : null}
          <Text size="caption" tone="secondary">{tr('Sign in where needed from Connectors.')}</Text>
          {isPluginApiV2(plugin) && plugin.contributes?.settings ? <PluginSettingsForm plugin={plugin} store={store} /> : null}
          <Button kind="secondary" disabled={busy} onClick={onReload} label="Reload plugin">{tr('Reload plugin')}</Button>
          {plugin.lastError ? <Text size="caption" tone="danger">{plugin.lastError}</Text> : null}
        </div>
      ) : null}
      {facts.crashCount > 0 ? <Text size="caption" tone="danger">{tr('{count} crashes').replaceAll('{count}', String(facts.crashCount))}</Text> : null}
    </div>
  )
}
