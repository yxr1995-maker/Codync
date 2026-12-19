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
const remoteResearcher = normalizeBot({ id: 'researcher@oracle-sj-node', name: '云端调研执行官', avatarColor: 'green' })
const duplicateRemote = normalizeBot({ id: 'engineer@oracle-sj-node', name: 'Engineer', avatarColor: 'cyan' })
const duplicateLocal = normalizeBot({ id: 'local-engineer', name: 'Engineer', avatarColor: 'red' })
const group = normalizeBot({ id: 'g1', kind: 'group', name: 'Team', members: ['b1', 'b2'] })
const bots = [engineer, engineerPro, auditor, qa, codync, productEngineer, remoteResearcher, duplicateRemote, duplicateLocal, group]

// How a badge reads: its label without the `@` the text had (which the badge does not show).
const show = (text: string) =>
  splitInlineBotMentions(text, bots).map((seg) => (seg.kind === 'text' ? seg.text : `[${seg.label}]`))

test('a name written without @ stays ordinary text, the product name included', () => {
  assert.deepEqual(show('Codync 自己的设计语言'), ['Codync 自己的设计语言'])
  assert.deepEqual(show('派给 工程执行官'), ['派给 工程执行官'])
  assert.deepEqual(show('EngineerPro will hand it to Engineer when done'), ['EngineerPro will hand it to Engineer when done'])
  assert.deepEqual(show('审计官已完成'), ['审计官已完成'])
})

test('an explicit @name is a badge, and the longer name wins when one begins another', () => {
  assert.deepEqual(show('Ask @EngineerPro, then ping @审计官'), ['Ask ', '[EngineerPro]', ', then ping ', '[审计官]'])
  assert.deepEqual(show('@Codync 是主助理'), ['[Codync]', ' 是主助理'])
  assert.deepEqual(show('派给 @工程执行官'), ['派给 ', '[工程执行官]'])
  assert.deepEqual(show('请 @QA 复核'), ['请 ', '[QA]', ' 复核'])
})

test('a name two bots share is not a badge: only the remote address names that bot', () => {
  // `Engineer` is both a bot here and one on another computer.
  assert.deepEqual(show('Ask @Engineer about it'), ['Ask @Engineer about it'])
  assert.deepEqual(show('Ask @Engineer@oracle-sj-node about it'), ['Ask ', '[Engineer@oracle-sj-node]', ' about it'])
})

test('a remote bot is badged by its name and computer, and an email address beside it is left as text', () => {
  assert.deepEqual(show('@云端调研执行官@oracle-sj-node 正在查'), ['[云端调研执行官@oracle-sj-node]', ' 正在查'])
  assert.deepEqual(show('mail a@b.com and @云端调研执行官@oracle-sj-node'), ['mail a@b.com and ', '[云端调研执行官@oracle-sj-node]'])
  assert.deepEqual(show('contact engineer@oracle-sj-node for it'), ['contact engineer@oracle-sj-node for it'])
})

test('an @name inside an email, a path or a longer word is not a badge', () => {
  assert.deepEqual(show('write to a@Engineer.com about it'), ['write to a@Engineer.com about it'])
  assert.deepEqual(show('see src/@Engineer/notes.md'), ['see src/@Engineer/notes.md'])
  assert.deepEqual(show('the @QAprocess needs it'), ['the @QAprocess needs it'])
})

test('a name inside a URL or a Markdown link address is not a badge', () => {
  assert.deepEqual(show('read https://example.com/?q=@Engineer#top today'), ['read https://example.com/?q=@Engineer#top today'])
  assert.deepEqual(show('see [docs](https://example.com/@Engineer)'), ['see [docs](https://example.com/@Engineer)'])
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
  // A badge shows the name without the `@` that made it one.
  assert.match(markdownSource, /<span>\{seg\.label\}<\/span>/)
  assert.doesNotMatch(markdownSource, /seg\.at \? `@/)
})

test('a group is never a badge', () => {
  assert.deepEqual(show('Ask @Team about it'), ['Ask @Team about it'])
})
