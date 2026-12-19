import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import { test } from 'node:test'
import { EXTENSION_SECTIONS, type ExtensionSection } from './market-models.ts'

const marketplace = readFileSync(new URL('./MarketplaceView.tsx', import.meta.url), 'utf8')
const panel = readFileSync(new URL('./PluginsPanel.tsx', import.meta.url), 'utf8')
const styles = readFileSync(new URL('./marketplace.css', import.meta.url), 'utf8')
const settings = readFileSync(new URL('../settings/SettingsView.tsx', import.meta.url), 'utf8')
const link = readFileSync(new URL('../settings/PluginSettingsLink.tsx', import.meta.url), 'utf8')
const bot = readFileSync(new URL('../bots/BotEditorView.tsx', import.meta.url), 'utf8')
const models = readFileSync(new URL('../../../shared/models.ts', import.meta.url), 'utf8')

test('Extensions has five tabs in the designed order', () => {
  assert.deepEqual(EXTENSION_SECTIONS.map((section) => section.id satisfies ExtensionSection), ['agents', 'logins', 'plugins', 'connectors', 'skills'])
  assert.equal(EXTENSION_SECTIONS.find((section) => section.id === 'plugins')?.label, 'Plugins')
})

test('the Plugins tab owns installation and recovery from the settings link', () => {
  assert.match(marketplace, /section === 'plugins' \? \(\s*<PluginsPanel connectors=/)
  assert.match(panel, /<PluginInstallSheet store=\{store\} \/>/)
  assert.match(panel, /market-plugin-actions/)
  assert.match(panel, /tr\('No plugins on this computer yet/)
  assert.match(settings, /case 'plugins':\s*return <PluginSettingsLink \/>/)
  assert.match(link, /Plugins are installed, enabled and uninstalled in Extensions\./)
  assert.match(link, /section: 'plugins'/)
  assert.doesNotMatch(settings, /case 'plugins':\s*return <PluginsSettingsView \/>/)
})

test('bot settings puts plugins above connectors and skills with grouped skills', () => {
  const pluginIndex = bot.indexOf('<CardSection title="Plugins" fold="bot.plugins">')
  const connectorIndex = bot.indexOf('<CardSection title="Connectors" fold="bot.connectors">')
  const skillsIndex = bot.indexOf('<CardSection title="Skills" fold="bot.skills">')
  assert.ok(pluginIndex >= 0 && connectorIndex > pluginIndex && skillsIndex > connectorIndex)
  assert.match(bot, /pluginSelection\(assignment, selected\)/)
  assert.match(bot, /pluginTally\(assignment, selected\)/)
  assert.match(bot, /pluginSelection\(other, selected\) !== 'off'/)
  assert.match(bot, /skillGroups\(skills, assignments\)/)
  assert.match(bot, /connectorSource\(id, assignments\)/)
  assert.match(bot, /bot-skill-fold/)
  assert.match(bot, /standaloneSkills\.map\(skillRow\)/)
})

test('plugin action rows keep the full-width shared switch from consuming the copy column', () => {
  assert.match(styles, /\.market-plugin-row\s*>\s*\.switch\s*\{[^}]*width:\s*auto/)
})

test('shared plugin fields stay optional for older hosts', () => {
  for (const field of ['pluginFormat?', 'includedSkills?', 'includedConnectors?', 'mcpServers?']) {
    assert.match(models, new RegExp(field))
  }
})

test('turning off one plugin never removes an id another plugin still brings', () => {
  const bot = readFileSync(new URL('../bots/BotEditorView.tsx', import.meta.url), 'utf8')
  assert.match(bot, /disablePluginAssignment\(d\.skills \?\? \[\], assignment\.skills, others\.flatMap\(\(other\) => other\.skills\)\)/)
  assert.match(bot, /pluginSelection\(other, selected\) !== 'off'/)
})

test('the Plugins panel names each bundle format and its owned capabilities', () => {
  assert.match(panel, /pluginFormatLabel\(plugin\.pluginFormat\)/)
  assert.match(panel, /plugin\.includedSkills \?\? \[\]/)
  assert.match(panel, /plugin\.includedConnectors \?\? plugin\.mcpServers \?\? \[\]/)
  assert.match(panel, /tr\('Skills: \{names\}'\)/)
  assert.match(panel, /tr\('Connectors: \{names\}'\)/)
})
