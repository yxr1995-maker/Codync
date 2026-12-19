import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import { test } from 'node:test'
import { normalizeBot } from '../../../shared/models.ts'
import { splitInlineBotMentions } from './bot-mentions.ts'

const engineer = normalizeBot({ id: 'b1', name: 'Engineer', avatarColor: 'orange' })
const engineerPro = normalizeBot({ id: 'b2', name: 'EngineerPro', avatarColor: 'blue' })
const auditor = normalizeBot({ id: 'b3', name: '审计官', avatarColor: 'green' })
const qa = normalizeBot({ id: 'b4', name: 'QA', avatarColor: 'red' })
const codync = normalizeBot({ id: 'b5', name: 'Codync', avatarColor: 'violet' })
const productEngineer = normalizeBot({ id: 'b6', name: '工程执行官', avatarColor: 'cyan' })
const group = normalizeBot({ id: 'g1', kind: 'group', name: 'Team', members: ['b1', 'b2'] })
const bots = [engineer, engineerPro, auditor, qa, codync, productEngineer, group]

const show = (text: string) =>
  splitInlineBotMentions(text, bots).map((seg) => (seg.kind === 'text' ? seg.text : `${seg.at ? '@' : ''}${seg.label}`))

test('a name written on its own is a badge, and the longer name wins when one begins another', () => {
  assert.deepEqual(show('EngineerPro will hand it to Engineer when done'), ['EngineerPro', ' will hand it to ', 'Engineer', ' when done'])
  assert.deepEqual(show('审计官已完成'), ['审计官', '已完成'])
})

test('a name inside a longer word, an email or a path is not a badge', () => {
  assert.deepEqual(show('Engineers will review'), ['Engineers will review'])
  assert.deepEqual(show('write to a@Engineer.com about it'), ['write to a@Engineer.com about it'])
  assert.deepEqual(show('see src/Engineer/notes.md'), ['see src/Engineer/notes.md'])
})

test('a short name is a badge only between spaces or punctuation, unless it has an @', () => {
  assert.deepEqual(show('ask QA tomorrow'), ['ask ', 'QA', ' tomorrow'])
  assert.deepEqual(show('the QAprocess needs it'), ['the QAprocess needs it'])
  assert.deepEqual(show('质量QA流程需复核'), ['质量QA流程需复核'])
  assert.deepEqual(show('请 @QA 复核'), ['请 ', '@QA', ' 复核'])
})

test('a name inside a URL or a Markdown link address is not a badge', () => {
  assert.deepEqual(show('read https://example.com/?q=Engineer#top today'), ['read https://example.com/?q=Engineer#top today'])
  assert.deepEqual(show('see [docs](https://example.com/Engineer)'), ['see [docs](https://example.com/Engineer)'])
})

test('Markdown draws badges only in plain text: never in code, addresses or link labels', () => {
  const markdownSource = readFileSync(new URL('./Markdown.tsx', import.meta.url), 'utf8')
  // Only text pieces reach the mention splitter, and a link's children (its label or the address itself) are drawn
  // with mentions off.
  assert.match(markdownSource, /if \(typeof piece === 'string'\) return drawTextWithMentions\(piece, key, ctx\?\.mentionBots, allowMentions\)/)
  assert.match(markdownSource, /piece\.kind !== 'link' && allowMentions/)
  // Code spans and fenced code render their text, not mentions.
  assert.match(markdownSource, /className="md-code-span">\s*\{piece\.text\}/)
  assert.match(markdownSource, /<pre className="md-code-text">\{block\.text\}<\/pre>/)
})

test('an @name keeps its @, and a group is never a badge', () => {
  assert.deepEqual(show('Ask @EngineerPro and @Engineer, then ping @审计官。mail a@Engineer.com @src/foo.ts @Team'), [
    'Ask ', '@EngineerPro', ' and ', '@Engineer', ', then ping ', '@审计官', '。mail a@Engineer.com @src/foo.ts @Team',
  ])
})

test('the bare product word is prose, while @Codync and unique bot names still badge', () => {
  assert.deepEqual(show('Codync 自己的设计语言'), ['Codync 自己的设计语言'])
  assert.deepEqual(show('Ask @Codync about it'), ['Ask ', '@Codync', ' about it'])
  assert.deepEqual(show('请 工程执行官 看看'), ['请 ', '工程执行官', ' 看看'])
})
