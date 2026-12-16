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

test('user chat and thread bubbles do not render user avatars while rail and settings avatars stay intact', () => {
  const chatRows = read('./chat/ChatRows.tsx')
  const threadChat = read('./chat/ThreadChat.tsx')
  const chatCss = read('./chat/chat.css')
  const profileAvatar = read('./ProfileAvatar.tsx')
  const navRail = read('./NavRail.tsx')
  const settingsView = read('./settings/SettingsView.tsx')

  const forbiddenInBubble = /UserAvatarImage|UserAvatar|useUserAvatarSrc|message-user-avatar|message-user-row|with-avatar|chat-row-user-indent/
  assert.doesNotMatch(chatRows, forbiddenInBubble)
  assert.doesNotMatch(threadChat, forbiddenInBubble)
  assert.doesNotMatch(chatCss, /\.chat-row-user-indent|\.message-user-row|\.message\.user\.with-avatar|\.message-user-avatar/)

  assert.match(chatRows, /<AuthorLabel\b/)
  assert.match(chatRows, /<BotAvatar\b/)
  assert.match(navRail, /<ProfileAvatar\b/)
  assert.match(settingsView, /<UserAvatar\b/)
  assert.match(profileAvatar, /export function ProfileAvatar\b/)
  assert.match(profileAvatar, /export function UserAvatar\b/)
  assert.match(profileAvatar, /export function userAvatarStoreOf\b/)
  assert.doesNotMatch(profileAvatar, /export function (?:UserAvatarImage|useUserAvatarSrc)\b/)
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
