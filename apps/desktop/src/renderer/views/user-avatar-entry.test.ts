import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import { test } from 'node:test'

const read = (relativePath: string) => readFileSync(new URL(relativePath, import.meta.url), 'utf8')

test('group and user avatar editors each keep a single entry point without duplication', () => {
  const groupEditor = read('./bots/GroupEditorView.tsx')
  const detailsPanel = read('./chat/DetailsPanel.tsx')
  const settingsView = read('./settings/SettingsView.tsx')
  const navRail = read('./NavRail.tsx')

  assert.equal((groupEditor.match(/<CustomIconEditor\b/g) ?? []).length, 1)
  assert.match(groupEditor, /title="Group avatar"/)
  assert.doesNotMatch(detailsPanel, /CustomIconEditor/)

  assert.equal((settingsView.match(/<CustomIconEditor\b/g) ?? []).length, 1)
  assert.match(settingsView, /target=\{USER_ICON_TARGET\}/)
  assert.match(settingsView, /title="Your avatar"/)
  assert.doesNotMatch(navRail, /CustomIconEditor|setUserAvatar/)
})

test('avatar renderers and editors never use dangerouslySetInnerHTML', () => {
  for (const path of [
    '../components/CustomIcon.tsx',
    '../components/Avatar.tsx',
    './ProfileAvatar.tsx',
    './bots/CustomIconEditor.tsx',
    './bots/GroupEditorView.tsx',
    './settings/SettingsView.tsx',
    './chat/ChatRows.tsx',
    './chat/ThreadChat.tsx',
  ]) {
    assert.doesNotMatch(read(path), /dangerouslySetInnerHTML/, path)
  }
})
