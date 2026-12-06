import { useState } from 'react'
import type { PluginSummary } from '@shared/models'
import { Button, CardForm, CardSection, Spinner, Switch } from '../../components/Controls'
import { Icon } from '../../components/Icon'
import { HStack } from '../../components/Stack'
import { Text } from '../../components/Text'
import { useModel } from '../../lib/observable'
import { useTr } from '../../lib/use-language'
import { useApp } from '../../store/context'
import type { BotStore } from '../../store/bot-store'
import { errorText, isMac, thisMac } from './parts'
import { pluginMountIcon, pluginRowFacts, runningPluginCount } from './plugin-settings'
import { isPluginApiV2 } from '../plugin-sandbox'
import { PluginSettingsForm } from './PluginSettingsForm'
import { FormSheet } from '../marketplace/pieces'
import { Dialog } from '../../components/Overlay'
import { PluginInstallSheet } from './PluginInstallSheet'
import { pluginUninstallSummary, uninstallPlugin } from './plugin-install'
import './plugins-settings.css'

function PluginRow({
  plugin,
  busy,
  expanded,
  store,
  onToggleDetails,
  onEnable,
  onDisable,
  onReload,
  onUninstall,
}: {
  plugin: PluginSummary
  busy: boolean
  expanded: boolean
  store: BotStore
  onToggleDetails: () => void
  onEnable: () => void
  onDisable: () => void
  onReload: () => void
  onUninstall: () => void
}) {
  const tr = useTr()
  const facts = pluginRowFacts(plugin)

  return (
    <div className="plugin-settings-row" data-plugin-state={plugin.state}>
      <div className="plugin-settings-summary">
        <span className="plugin-settings-icon" aria-hidden>
          <Icon name={pluginMountIcon(plugin)} size={15} color="var(--secondary)" />
        </span>
        <div className="plugin-settings-copy">
          <div className="plugin-settings-heading">
            <Text size="body" weight="semibold" tone="text">{facts.name}</Text>
            <Text size="caption" tone="tertiary">v{facts.version}</Text>
            <span className="plugin-settings-mount">{tr(facts.mountLabel)}</span>
          </div>
          <Text size="callout" tone="secondary" truncate>{tr(facts.purpose)}</Text>
        </div>
        <div className="plugin-settings-actions">
          <Text size="caption" tone="secondary">{tr(facts.stateLabel)}</Text>
          <Switch
            on={facts.enabled}
            disabled={busy}
            label={facts.enabled ? 'Disable bundle' : 'Enable bundle'}
            onChange={(on) => (on ? onEnable() : onDisable())}
          />
          <Button kind="secondary" disabled={busy} onClick={onUninstall}>{tr('Uninstall bundle')}</Button>
          <button
            type="button"
            className={`plugin-settings-disclosure${expanded ? ' open' : ''}`}
            aria-expanded={expanded}
            aria-label={tr(expanded ? 'Hide details' : 'Show details')}
            onClick={onToggleDetails}
          >
            <Icon name="chevron.down" size={9} weight="semibold" color="var(--tertiary)" />
          </button>
        </div>
      </div>
      {expanded ? (
        <div className="plugin-settings-details">
          <div className="plugin-settings-meta">
            <div className="plugin-settings-capabilities">
              <Text size="caption" tone="tertiary">{tr('Permissions')}</Text>
              <Text size="caption" tone="secondary">
                {facts.capabilities.length
                  ? facts.capabilities.map((capability) => tr(capability)).join(' · ')
                  : tr('No extra permissions')}
              </Text>
            </div>
            <Button kind="secondary" disabled={busy} onClick={onReload} label="Reload plugin">
              {tr('Reload plugin')}
            </Button>
          </div>
          {isPluginApiV2(plugin) && plugin.contributes?.settings ? (
            <PluginSettingsForm plugin={plugin} store={store} />
          ) : null}
        </div>
      ) : null}
      {facts.crashCount > 0 ? (
        <Text size="caption" tone="attention" className="plugin-settings-error">
          {tr('{count} crashes').replaceAll('{count}', String(facts.crashCount))}
        </Text>
      ) : null}
      {plugin.lastError ? (
        <Text size="caption" tone="attention" className="settings-output plugin-settings-error">
          {plugin.lastError}
        </Text>
      ) : null}
    </div>
  )
}

export function PluginsSettingsView() {
  const tr = useTr()
  const app = useApp()
  const local = useModel(app.local) as BotStore | null
  const [busyId, setBusyId] = useState<string | null>(null)
  const [actionError, setActionError] = useState<string | null>(null)
  const [notice, setNotice] = useState<string | null>(null)
  const [expanded, setExpanded] = useState<ReadonlySet<string>>(() => new Set())
  const [installOpen, setInstallOpen] = useState(false)
  const [confirm, setConfirm] = useState<{ kind: 'disable' | 'uninstall'; plugin: PluginSummary } | null>(null)

  if (!local || local.connection.kind !== 'online') {
    return (
      <CardForm>
        <CardSection title="Plugins">
          <Text tone="secondary">
            {isMac
              ? tr("Plugins are managed by This Mac's host, which isn't running.")
              : tr("Plugins are managed by {computer}'s host, which isn't running.").replaceAll('{computer}', () => thisMac)}
          </Text>
        </CardSection>
      </CardForm>
    )
  }

  const runAction = async (id: string, op: () => Promise<void>) => {
    setBusyId(id)
    setActionError(null)
    setNotice(null)
    try {
      await op()
    } catch (e) {
      setActionError(errorText(e))
    } finally {
      setBusyId(null)
    }
  }

  const ask = (kind: 'disable' | 'uninstall', plugin: PluginSummary) => {
    setActionError(null)
    setNotice(null)
    setConfirm({ kind, plugin })
  }

  const confirmAction = () => {
    const asked = confirm
    setConfirm(null)
    if (!asked) return
    const { kind, plugin } = asked
    if (kind === 'disable') {
      void runAction(plugin.id, () => local.disablePlugin(plugin.id))
      return
    }
    void runAction(plugin.id, async () => {
      const result = await uninstallPlugin(local, plugin.id)
      const summary = pluginUninstallSummary(result)
      const parts: string[] = []
      if (summary.retainedSkills > 0) parts.push(`${tr('{count} skills kept').replaceAll('{count}', String(summary.retainedSkills))}.`)
      if (summary.removedConnectors > 0) parts.push(`${tr('{count} connectors removed').replaceAll('{count}', String(summary.removedConnectors))}.`)
      if (summary.promptMcpCredentialCleanup) parts.push(tr('MCP credentials may need manual cleanup.'))
      setNotice(parts.join(' '))
    })
  }

  const toggleDetails = (id: string) => {
    setExpanded((current) => {
      const next = new Set(current)
      if (next.has(id)) next.delete(id)
      else next.add(id)
      return next
    })
  }

  const running = runningPluginCount(local.plugins)
  const confirmTitle = confirm?.kind === 'disable'
    ? tr('Disable bundle')
    : tr('Uninstall bundle')
  const confirmMessage = confirm
    ? (confirm.kind === 'disable'
      ? tr('Disable {name}? It stops running. Its files, data and connector settings are left as they are.').replaceAll('{name}', confirm.plugin.name)
      : tr('Uninstall {name}? Removes this bundle and its own data. Imported skills are kept and stay off for existing bots; clean up MCP connectors and credentials manually if you no longer need them.').replaceAll('{name}', confirm.plugin.name))
    : ''

  return (
    <>
      <CardForm>
        <CardSection
          title="Installed plugins"
          footer="Plugins run isolated on this computer. Turning one off doesn't affect the current conversation, and you can turn it back on later."
          accessory={
            <div className="plugin-install-actions">
              <Text size="caption" tone="tertiary">
                {local.pluginsLoaded
                  ? tr('{count} running').replaceAll('{count}', String(running))
                  : tr('Loading plugins…')}
              </Text>
              {!local.pluginsLoaded ? <Spinner /> : null}
              <Button kind="secondary" disabled={busyId !== null} onClick={() => void runAction('__refresh__', () => local.syncPlugins(true))}>
                {tr('Refresh')}
              </Button>
              <Button kind="secondary" disabled={busyId !== null} onClick={() => setInstallOpen(true)}>
                {tr('Install plugin')}
              </Button>
            </div>
          }
        >
          {notice ? <Text size="caption" tone="secondary">{notice}</Text> : null}
          {actionError ?? local.pluginError ? (
            <Text size="caption" tone="danger">{actionError ?? local.pluginError}</Text>
          ) : null}
          {local.pluginsLoaded && local.plugins.length === 0 ? (
            <HStack gap={8} align="center" className="plugin-settings-empty">
              <Icon name="puzzlepiece" size={18} color="var(--tertiary)" />
              <Text tone="secondary">
                {tr('No plugins installed yet. Place plugin directories in ~/.codync/plugins/.')}
              </Text>
            </HStack>
          ) : null}
          {local.plugins.map((plugin) => (
            <PluginRow
              key={plugin.id}
              plugin={plugin}
              busy={busyId === plugin.id}
              expanded={expanded.has(plugin.id)}
              store={local}
              onToggleDetails={() => toggleDetails(plugin.id)}
              onEnable={() => void runAction(plugin.id, () => local.enablePlugin(plugin.id))}
              onDisable={() => ask('disable', plugin)}
              onReload={() => void runAction(plugin.id, () => local.reloadPlugin(plugin.id))}
              onUninstall={() => ask('uninstall', plugin)}
            />
          ))}
        </CardSection>
      </CardForm>
      <FormSheet open={installOpen} onClose={() => setInstallOpen(false)}>
        {installOpen ? <PluginInstallSheet store={local} /> : null}
      </FormSheet>
      <Dialog
        open={confirm !== null}
        title={confirmTitle}
        message={confirmMessage}
        actions={[{
          title: confirm?.kind === 'disable' ? 'Disable bundle' : 'Uninstall bundle',
          destructive: confirm?.kind === 'uninstall',
          action: confirmAction,
        }]}
        onClose={() => setConfirm(null)}
      />
    </>
  )
}
