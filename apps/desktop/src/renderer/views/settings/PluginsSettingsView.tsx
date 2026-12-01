import { useState } from 'react'
import type { PluginState, PluginSummary } from '@shared/models'
import { Button, CardForm, CardSection, Spinner } from '../../components/Controls'
import { Icon } from '../../components/Icon'
import { HStack, Spacer, VStack } from '../../components/Stack'
import { Text } from '../../components/Text'
import { useModel } from '../../lib/observable'
import { useTr } from '../../lib/use-language'
import { useApp } from '../../store/context'
import type { BotStore } from '../../store/bot-store'
import { errorText, isMac, thisMac } from './parts'

function stateLabel(state: PluginState): string {
  switch (state) {
    case 'running':
      return 'Running'
    case 'installed':
      return 'Installed'
    case 'verified':
      return 'Verified'
    case 'draining':
      return 'Draining'
    case 'disabled':
      return 'Disabled'
    case 'degraded':
      return 'Degraded'
    case 'uninstalled':
      return 'Uninstalled'
    default:
      return state
  }
}

function stateTone(state: PluginState): 'running' | 'muted' | 'warn' {
  if (state === 'running' || state === 'verified') return 'running'
  if (state === 'degraded') return 'warn'
  return 'muted'
}

function PluginRow({
  plugin,
  busy,
  onEnable,
  onDisable,
  onReload,
}: {
  plugin: PluginSummary
  busy: boolean
  onEnable: () => void
  onDisable: () => void
  onReload: () => void
}) {
  const tr = useTr()
  const tone = stateTone(plugin.state)
  const scopes = plugin.scopes ?? []
  const badgeBg =
    tone === 'running'
      ? 'rgba(46, 160, 67, 0.14)'
      : tone === 'warn'
        ? 'rgba(220, 80, 60, 0.14)'
        : 'rgba(var(--text-rgb), 0.08)'
  const badgeColor =
    tone === 'running'
      ? 'var(--success, #238636)'
      : tone === 'warn'
        ? 'var(--attention, #cf222e)'
        : 'var(--secondary)'

  return (
    <div
      data-plugin-row={plugin.id}
      data-plugin-state={plugin.state}
      style={{
        display: 'flex',
        flexDirection: 'column',
        gap: 8,
        padding: '12px 0',
        borderTop: '1px solid rgba(var(--text-rgb), 0.06)',
      }}
    >
      <HStack gap={10} align="center">
        <VStack grow gap={2} className="settings-stack">
          <HStack gap={8} align="center">
            <Text weight="semibold" tone="text">{plugin.name || plugin.id}</Text>
            <Text size="caption" tone="secondary" className="settings-mono">v{plugin.version}</Text>
            <span
              style={{
                fontSize: 11,
                fontWeight: 600,
                padding: '2px 8px',
                borderRadius: 999,
                background: badgeBg,
                color: badgeColor,
              }}
            >
              {tr(stateLabel(plugin.state))}
            </span>
            {plugin.crashCount > 0 ? (
              <Text size="caption" tone="attention">
                {tr('{count} crashes').replaceAll('{count}', String(plugin.crashCount))}
              </Text>
            ) : null}
          </HStack>
          <Text size="caption" tone="secondary" className="settings-mono">
            {plugin.id}
            {plugin.ui?.bundleHash ? ` · ui:${plugin.ui.bundleHash.slice(0, 8)}` : ''}
          </Text>
        </VStack>
        <HStack gap={6}>
          {plugin.state === 'disabled' ? (
            <Button
              kind="primary"
              disabled={busy}
              onClick={onEnable}
              label={`Enable ${plugin.name || plugin.id}`}
            >
              Enable
            </Button>
          ) : (
            <>
              <Button
                kind="secondary"
                disabled={busy}
                onClick={onReload}
                label={`Reload ${plugin.name || plugin.id}`}
              >
                Reload
              </Button>
              <Button
                kind="secondary"
                disabled={busy}
                onClick={onDisable}
                label={`Disable ${plugin.name || plugin.id}`}
              >
                Disable
              </Button>
            </>
          )}
        </HStack>
      </HStack>
      {scopes.length > 0 ? (
        <HStack gap={6} style={{ flexWrap: 'wrap' }}>
          <Text size="caption" tone="tertiary">{tr('Scopes:')}</Text>
          {scopes.map((scope) => (
            <span
              key={scope}
              className="settings-mono"
              style={{
                fontSize: 11,
                padding: '1px 6px',
                borderRadius: 6,
                background: 'rgba(var(--text-rgb), 0.06)',
                color: 'var(--secondary)',
              }}
            >
              {scope}
            </span>
          ))}
        </HStack>
      ) : null}
      {plugin.lastError ? (
        <Text size="caption" tone="attention" className="settings-output">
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

  if (!local || local.connection.kind !== 'online') {
    return (
      <CardForm>
        <CardSection title="Plugins">
          <Text tone="secondary">
            {tr(isMac ? "Plugins are managed by This Mac's host, which isn't running." : "Plugins are managed by {computer}'s host, which isn't running.").replaceAll('{computer}', () => thisMac)}
          </Text>
        </CardSection>
      </CardForm>
    )
  }

  const runAction = async (id: string, op: () => Promise<void>) => {
    setBusyId(id)
    setActionError(null)
    try {
      await op()
    } catch (e) {
      setActionError(errorText(e))
    } finally {
      setBusyId(null)
    }
  }

  return (
    <CardForm>
      <CardSection
        title="Installed plugins"
        footer="Plugins run isolated on this computer and appear in the left rail when they declare a main-nav view."
      >
        <HStack gap={8} align="center">
          <Text size="caption" tone="secondary">
            {local.pluginsLoaded
              ? tr('{count} installed').replaceAll('{count}', String(local.plugins.length))
              : tr('Loading plugins…')}
          </Text>
          <Spacer />
          {!local.pluginsLoaded ? <Spinner size={14} /> : null}
          <Button
            kind="secondary"
            disabled={busyId !== null}
            onClick={() => void runAction('__refresh__', () => local.syncPlugins(true))}
          >
            Refresh
          </Button>
        </HStack>
        {actionError ?? local.pluginError ? (
          <Text size="caption" tone="attention">{actionError ?? local.pluginError}</Text>
        ) : null}
        {local.pluginsLoaded && local.plugins.length === 0 ? (
          <HStack gap={10} align="center" style={{ padding: '12px 0' }}>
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
            onEnable={() => void runAction(plugin.id, () => local.enablePlugin(plugin.id))}
            onDisable={() => void runAction(plugin.id, () => local.disablePlugin(plugin.id))}
            onReload={() => void runAction(plugin.id, () => local.reloadPlugin(plugin.id))}
          />
        ))}
      </CardSection>
    </CardForm>
  )
}
