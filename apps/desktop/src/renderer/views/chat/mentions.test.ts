import assert from 'node:assert/strict'
import { test } from 'node:test'
import { normalizeBot } from '../../../shared/models.ts'
import type { PreviewFile } from '../../../shared/preview.ts'
import {
  MAX_FILE_MENTION_SUGGESTIONS,
  atSuggestions,
  atTrigger,
  extractMentions,
  fileMentionInsert,
  fileMentionToken,
  fileSuggestions,
  mentionSuggestions,
  returnAtSuggestion,
  returnMentions,
  withAtSuggestion,
  withFileMention,
  withMention,
  workspaceFileDir,
  workspaceFileIcon,
} from './mentions.ts'

const member = (name: string) => normalizeBot({ id: name, name })
const suggested = (draft: string, ...names: string[]) => mentionSuggestions(draft, names.map(member)).map((m) => m.name)

test('a mention starts after a space and stays short and on one line', () => {
  assert.deepEqual(suggested('@', 'Ada', 'Bo'), ['Ada', 'Bo'])
  assert.deepEqual(suggested('hi @AD', 'Ada', 'Bo'), ['Ada'])
  assert.deepEqual(suggested('mail@host', 'host'), [])
  assert.deepEqual(suggested(`@${'x'.repeat(81)}`, 'x'.repeat(90)), [])
  assert.deepEqual(suggested('@Ada\nnext', 'Ada\nnext'), [])
})

test('an @ followed by a space is ordinary text', () => {
  assert.deepEqual(suggested('meet @ home', 'My Home'), [])
  assert.deepEqual(suggested('meet @ ', 'My Home'), [])
})

test('a full name and its space end the list, but a longer name can still be typed', () => {
  assert.deepEqual(suggested('@Alpha ', 'Alpha', 'Alpha Two'), [])
  assert.deepEqual(suggested('@alpha ', 'Alpha', 'Alpha Two'), [])
  assert.deepEqual(suggested('@Review ', 'Review', 'Code Review Bot'), [])
  assert.deepEqual(suggested('@Alpha', 'Alpha', 'Alpha Two'), ['Alpha', 'Alpha Two'])
  assert.deepEqual(suggested('@Alpha T', 'Alpha', 'Alpha Two'), ['Alpha Two'])
  assert.deepEqual(suggested('@Code ', 'Codex', 'Code Review'), ['Code Review'], 'no member is called just Code')
})

test('picking replaces the @partial and leaves room for the message', () => {
  assert.equal(withMention('@', member('Ada')), '@Ada ')
  assert.equal(withMention('ask me@home then @ad', member('Ada')), 'ask me@home then @Ada ')
})

test('remote members match by address and disambiguate shared display names', () => {
  const localChief = normalizeBot({ id: 'chief-local', name: 'Chief' })
  const oracleChief = normalizeBot({ id: 'chief@oracle-sj-node', name: 'Chief', cwd: 'oracle-sj-node' })
  const macReviewer = normalizeBot({ id: 'reviewer@macbook-pro', name: 'Reviewer', cwd: 'macbook-pro' })
  const members = [localChief, oracleChief, macReviewer]

  assert.deepEqual(
    mentionSuggestions('@oracle', members).map((m) => m.id),
    ['chief@oracle-sj-node'],
  )
  assert.deepEqual(
    mentionSuggestions('@chi', members).map((m) => m.id),
    ['chief-local', 'chief@oracle-sj-node'],
  )
  assert.deepEqual(mentionSuggestions('@chief@oracle-sj-node ', members), [])
  assert.equal(withMention('@chi', oracleChief, members), '@chief@oracle-sj-node ')
  assert.equal(withMention('@chi', localChief, members), '@Chief ')
  assert.equal(withMention('@rev', macReviewer, members), '@Reviewer ')
})

test('Return picks a member, but sends a whole @all or @everyone', () => {
  const allen = member('Allen')
  assert.equal(returnMentions(allen, '@al'), true)
  assert.equal(returnMentions(allen, '@allen'), true)
  for (const draft of ['@all', 'thanks @ALL', '@everyone', '@all ']) assert.equal(returnMentions(allen, draft), false, draft)
})

test('extractMentions distinguishes directed member mentions from @all and plain text', () => {
  const macChief = normalizeBot({ id: 'chief@macbook-pro', name: 'Chief', cwd: 'macbook-pro' })
  const oracleChief = normalizeBot({ id: 'chief@oracle-sj-node', name: 'Chief', cwd: 'oracle-sj-node' })
  const ada = normalizeBot({ id: 'ada-id', name: 'Ada' })
  const members = [macChief, oracleChief, ada]

  assert.deepEqual(extractMentions('@chief@macbook-pro please check', members), {
    mentions: ['chief@macbook-pro'],
    directed: true,
  })
  assert.deepEqual(extractMentions('ask @Ada to review', members), {
    mentions: ['ada-id'],
    directed: true,
  })
  assert.deepEqual(extractMentions('@all please review', members), {
    mentions: [],
    directed: false,
  })
  assert.deepEqual(extractMentions('hi @everyone and @Ada', members), {
    mentions: [],
    directed: false,
  })
  assert.deepEqual(extractMentions('ordinary message without mentions', members), {
    mentions: [],
    directed: false,
  })
})

test('file paths and extensions are not member mentions, but sentence punctuation still is', () => {
  const ada = normalizeBot({ id: 'ada-id', name: 'Ada' })
  const api = normalizeBot({ id: 'api-id', name: 'api' })
  const allen = normalizeBot({ id: 'allen-id', name: 'Allen' })
  const members = [ada, api, allen]

  for (const text of ['@api/workspace.rs', '@ada.md', 'see @all/index.ts', '@all.json']) {
    assert.deepEqual(extractMentions(text, members), { mentions: [], directed: false }, text)
  }
  assert.deepEqual(extractMentions('@Ada.', members), { mentions: ['ada-id'], directed: true })
  assert.deepEqual(extractMentions('@Ada，', members), { mentions: ['ada-id'], directed: true })
  assert.deepEqual(extractMentions('@Ada:', members), { mentions: ['ada-id'], directed: true })
  assert.deepEqual(extractMentions('@all!', members), { mentions: [], directed: false })
})

const file = (relativePath: string, kind: PreviewFile['kind'] = 'code'): PreviewFile => {
  const slash = relativePath.lastIndexOf('/')
  return {
    name: slash >= 0 ? relativePath.slice(slash + 1) : relativePath,
    relativePath,
    kind,
    size: 128,
  }
}

test('atTrigger respects line/whitespace boundaries, quotes, cross-line rules, and mid-draft carets', () => {
  assert.deepEqual(atTrigger('@', 1), { start: 0, end: 1, rawQuery: '', memberQuery: null, fileQuery: '' })
  assert.deepEqual(atTrigger('check @ma', 9), { start: 6, end: 9, rawQuery: 'ma', memberQuery: null, fileQuery: 'ma' })
  assert.deepEqual(atTrigger('line1\n@sr', 9), { start: 6, end: 9, rawQuery: 'sr', memberQuery: null, fileQuery: 'sr' })
  assert.equal(atTrigger('mail@host', 9), null)
  assert.equal(atTrigger('see @ ', 6), null)
  assert.equal(atTrigger('@src/a.ts\nplain', 15), null)
  assert.equal(atTrigger('check @ma ', 10), null)

  // Mid-draft caret right after `@ma` before trailing space preserves following text
  assert.deepEqual(atTrigger('check @ma please', 9), {
    start: 6,
    end: 9,
    rawQuery: 'ma',
    memberQuery: null,
    fileQuery: 'ma',
  })
  // Caret inside word does not trigger
  assert.equal(atTrigger('check @main', 8), null)

  // Quoted file path query allows spaces until closing quote
  assert.deepEqual(atTrigger('open @"my doc', 13), {
    start: 5,
    end: 13,
    rawQuery: '"my doc',
    memberQuery: null,
    fileQuery: 'my doc',
  })
  assert.equal(atTrigger('open @"my doc.md" ', 18), null)

  // Consecutive `@` mentions target the active token at caret
  assert.deepEqual(atTrigger('@src/a.ts @mai', 14), {
    start: 10,
    end: 14,
    rawQuery: 'mai',
    memberQuery: null,
    fileQuery: 'mai',
  })
})

test('fileSuggestions ranks filename prefix > filename contains > path contains and caps at 30', () => {
  const files = [
    file('docs/app/notes.md', 'document'),
    file('src/my-app.ts', 'code'),
    file('src/app.ts', 'code'),
    file('app-config.json', 'code'),
    file('src/helpers/helper_app_util.ts', 'code'),
  ]
  assert.deepEqual(
    fileSuggestions(files, 'app').map((f) => f.relativePath),
    [
      'app-config.json',
      'src/app.ts',
      'src/helpers/helper_app_util.ts',
      'src/my-app.ts',
      'docs/app/notes.md',
    ],
  )

  const many = Array.from({ length: 45 }, (_, i) => file(`src/item-${String(i).padStart(2, '0')}.ts`))
  const capped = fileSuggestions(many, 'item')
  assert.equal(capped.length, MAX_FILE_MENTION_SUGGESTIONS)
  assert.equal(capped.length, 30)
})

test('atSuggestions shows files only in single chat, Members only in unbound group, and Members above Files in bound group', () => {
  const ada = member('Ada')
  const files = [file('src/ada-notes.md', 'document'), file('README.md', 'document')]

  // Single chat: files only
  assert.deepEqual(
    atSuggestions('@ada', 4, [], files),
    [{ kind: 'file', file: files[0] }],
  )

  // Group without bound workspace: members only
  assert.deepEqual(
    atSuggestions('@ada', 4, [ada], []),
    [{ kind: 'member', member: ada }],
  )

  // Group with bound workspace: Members above, Files below
  assert.deepEqual(
    atSuggestions('@ada', 4, [ada], files).map((s) => (s.kind === 'member' ? `member:${s.member.name}` : `file:${s.file.relativePath}`)),
    ['member:Ada', 'file:src/ada-notes.md'],
  )

  // @all + Enter still sends to room even when files match `all`
  const allFile = { kind: 'file' as const, file: file('all-docs.md', 'document') }
  assert.equal(returnAtSuggestion(allFile, 'thanks @all'), false)
  assert.equal(returnAtSuggestion(allFile, 'check @all-d'), true)
})

test('file insertion quotes paths with spaces, preserves trailing draft, and supports multiple mentions', () => {
  assert.equal(fileMentionToken('src/main.ts'), '@src/main.ts')
  assert.equal(fileMentionToken('docs/my spec.md'), '@"docs/my spec.md"')

  const firstDraft = 'read @ma'
  const firstTrigger = atTrigger(firstDraft, firstDraft.length)!
  assert.equal(withFileMention(firstDraft, firstTrigger, 'src/main.ts'), 'read @src/main.ts ')

  const spacedDraft = 'read @"my s'
  const spacedTrigger = atTrigger(spacedDraft, spacedDraft.length)!
  assert.equal(withFileMention(spacedDraft, spacedTrigger, 'docs/my spec.md'), 'read @"docs/my spec.md" ')

  // Mid-draft insertion preserves text after caret without doubling single space
  const midDraft = 'compare @ma with @oth please'
  const midTrigger = atTrigger(midDraft, 11)!
  const afterFirst = withFileMention(midDraft, midTrigger, 'src/main.ts')
  assert.equal(afterFirst, 'compare @src/main.ts with @oth please')

  const secondPos = afterFirst.indexOf('@oth') + 4
  const secondTrigger = atTrigger(afterFirst, secondPos)!
  const afterSecond = withAtSuggestion(afterFirst, secondTrigger, { kind: 'file', file: file('src/other file.ts') })
  assert.equal(afterSecond, 'compare @src/main.ts with @"src/other file.ts" please')

  // Tail-of-draft consecutive mentions
  const seq1 = withFileMention('@a', atTrigger('@a', 2)!, 'a.ts')
  const seq2 = `${seq1}@b`
  assert.equal(withFileMention(seq2, atTrigger(seq2, seq2.length)!, 'sub dir/b file.png'), '@a.ts @"sub dir/b file.png" ')

  assert.equal(fileMentionInsert('a @b\nc', { end: 4 }, 'b.ts'), '@b.ts ')
  assert.equal(workspaceFileDir('README.md'), '')
  assert.equal(workspaceFileDir('src/renderer/App.tsx'), 'src/renderer')
  assert.equal(workspaceFileIcon('image'), 'photo')
  assert.equal(workspaceFileIcon('sheet'), 'square.grid.3x3')
  assert.equal(workspaceFileIcon('html'), 'globe')
  assert.equal(workspaceFileIcon('code'), 'doc.plaintext')
  assert.equal(workspaceFileIcon('document'), 'doc.text')
})
