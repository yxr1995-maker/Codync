import { Switch } from '../../components/Controls'
import { Text } from '../../components/Text'
import { useTr } from '../../lib/use-language'
import type { PluginInstallPreviewResponse } from './plugin-install'

export function BundleManifestCard({ preview, overwrite, enable, onOverwrite, onEnable }: {
  preview: PluginInstallPreviewResponse
  overwrite: boolean
  enable: boolean
  onOverwrite: (value: boolean) => void
  onEnable: (value: boolean) => void
}) {
  const tr = useTr()
  return (
    <section className="bundle-manifest-card" aria-label={tr('Bundle contents')}>
      <Text size="body" weight="semibold" tone="text">{tr('Bundle contents')}</Text>
      <div className="bundle-manifest-counts">
        <Text tabular>
          {`${tr('Plugins {count}').replaceAll('{count}', String(preview.plugins))} · ${tr('Skills {count}').replaceAll('{count}', String(preview.skills))} · ${tr('MCP servers {count}').replaceAll('{count}', String(preview.mcpServers.length))}`}
        </Text>
      </div>
      <Text size="caption" tone="secondary">{tr('Skills are added but not enabled for existing bots.')}</Text>
      {preview.skillItems?.length ? (
        <div className="bundle-manifest-list">
          {preview.skillItems.map((skill) => (
            <div className="bundle-manifest-row" key={skill.id}>
              <Text size="body" tone="text">{skill.name}</Text>
              {skill.description ? <Text size="caption" tone="secondary">{skill.description}</Text> : null}
            </div>
          ))}
        </div>
      ) : null}
      {preview.mcpServers.length ? (
        <div className="bundle-manifest-list">
          {preview.mcpServers.map((server) => (
            <div className="bundle-manifest-row" key={server.id}>
              <Text size="body" tone="text">{server.name}</Text>
              {server.needsSignIn ? <Text size="caption" tone="secondary">{tr('Needs sign-in')}</Text> : null}
            </div>
          ))}
        </div>
      ) : null}
      <div className="bundle-manifest-options">
        <Switch on={overwrite} onChange={onOverwrite} label="Replace existing plugin if installed">
          {tr('Replace existing plugin if installed')}
        </Switch>
        <Switch on={enable} onChange={onEnable} label="Enable after install">
          {tr('Enable after install')}
        </Switch>
      </div>
    </section>
  )
}
