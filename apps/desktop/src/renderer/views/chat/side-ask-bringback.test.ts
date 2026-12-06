import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import { test } from 'node:test'

const panel = readFileSync(new URL('./SideAskPanel.tsx', import.meta.url), 'utf8')
const windowSource = readFileSync(new URL('./FloatingSideAskWindow.tsx', import.meta.url), 'utf8')
const chat = readFileSync(new URL('./ChatView.tsx', import.meta.url), 'utf8')
const composer = readFileSync(new URL('./Composer.tsx', import.meta.url), 'utf8')
const e2e = readFileSync(new URL('../../../../e2e/side-ask.spec.ts', import.meta.url), 'utf8')

test('side ask has no bottom bring-back control; the main-chat back button owns that action', () => {
  assert.doesNotMatch(panel, /Bring conclusion to chat|onBringBack|kind="secondary"/)
  assert.match(windowSource, /className="floating-side-ask-back"[\s\S]*?onClick=\{onBack\}/)
  assert.match(windowSource, /<IconButton title=\{tr\('Close side question'\)\} icon="xmark" size=\{24\} onClick=\{onClose\} \/>/)
  // Both the main chat and the panel-side chat wire the back action; the close action stays separate.
  assert.match(chat, /<FloatingSideAskWindow[^>]*onClose=\{closeSideAsk\}[^>]*onBack=\{bringSideAskBack\}/)
  assert.match(e2e, /getByRole\('button', \{ name: 'Bring conclusion to chat' \}\)\)\.toHaveCount\(0\)/)
})

test('back attaches the newest conclusion as a native reply quote, with no textarea injection', () => {
  assert.match(chat, /function conclusionQuote/)
  assert.match(chat, /id: `side-ask:\$\{crypto\.randomUUID\(\)\}`/)
  assert.match(chat, /author: tr\('Side question'\)/)
  assert.match(chat, /text: fill\(tr\('Side question conclusion: \{text\}'\), \{ text: conclusion \}\)/)
  assert.match(chat, /if \(session\.conclusion\) \{[\s\S]*setReplyTo\(conclusionQuote\(session\.conclusion, tr\)\)/)
  assert.match(chat, /onClose\(\)/)
  assert.doesNotMatch(chat, /draftWithConclusion|composerDrafts\.set\(botId, draftWithConclusion/)
  assert.match(composer, /<QuoteRow quote=\{reply\} className="composer-reply-quote" \/>/)
  assert.match(composer, /title="Cancel reply" icon="xmark" size=\{24\} onClick={cancelReply}/)
})

test('a quote alone sends, carrying replyTo and clearing the quote bar', () => {
  assert.match(composer, /const empty = !draft\.trim\(\) && !files\.length && !reviewNotes\.length && !reply/)
  assert.match(composer, /const canSend = !empty && !starting/)
  assert.match(composer, /const enabled = trailing !== 'send' \|\| canSend/)
  assert.match(composer, /replyTo: reply \?\? \(about && artifactQuote\(about\)\)/)
  assert.match(composer, /const sent = \(\) => \{\s*cancelReply\?\.\(\)/)
})

const LANGUAGES = ['de', 'es', 'fr', 'it', 'ja', 'ko', 'pt-BR', 'ru', 'zh-Hans', 'zh-Hant']
const QUOTE_LABEL = 'Side question conclusion: {text}'

test('the side conclusion quote label is translated in all ten language catalogs', () => {
  const keysets = LANGUAGES.map((language) => {
    const catalog = JSON.parse(readFileSync(new URL(`../../../../../ios/Kit/Sources/CodyncKit/Resources/Languages/${language}.json`, import.meta.url), 'utf8')) as Record<string, string>
    assert.ok(catalog[QUOTE_LABEL]?.includes('{text}'), `${language} is missing ${QUOTE_LABEL}`)
    assert.ok(catalog[QUOTE_LABEL]?.trim(), `${language} has an empty ${QUOTE_LABEL}`)
    assert.equal(Object.keys(catalog).length, new Set(Object.keys(catalog)).size, `${language} has duplicate keys`)
    return Object.keys(catalog).sort().join('\n')
  })
  assert.equal(new Set(keysets).size, 1, 'all ten catalogs have the same keys')
})
