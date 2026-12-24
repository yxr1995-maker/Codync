import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import { test } from 'node:test'
import type { Entry, GroupActivity } from '@shared/models'
import { activitySteps, groupSpeaker, speakerBody } from './group-speaker.ts'
import { buildChat, type GroupTaskFold } from './chat-items.ts'

const working = readFileSync(new URL('./WorkingIndicator.tsx', import.meta.url), 'utf8')
const rows = readFileSync(new URL('./ChatRows.tsx', import.meta.url), 'utf8')
const foldRow = readFileSync(new URL('./GroupTaskMessage.tsx', import.meta.url), 'utf8')
const css = readFileSync(new URL('./chat.css', import.meta.url), 'utf8')

const agent = (id: string, author: string, createdAt: number, extra: Record<string, unknown> = {}) =>
  ({ id, seq: createdAt, kind: 'agent', botId: 'room', createdAt, data: { text: 'hello', author, final: true, ...extra } }) as unknown as Entry

const activity = (id: string, botId: string, activityText: string): GroupActivity => ({
  id,
  botId,
  groupId: 'room',
  status: 'working',
  activity: activityText,
})

test('live group rows render avatar + name header and corresponding colored bubble, without a name prefix', () => {
  assert.match(working, /\{previous !== item\.botId \? <GroupLiveHeader botId=\{item\.botId\} name=\{member\?\.name\} \/> : null\}/)
  assert.match(working, /data-group-live-header=\{botId\}/)
  assert.match(working, /<AuthorLabel botId=\{botId\} name=\{name\} \/>/)
  assert.match(working, /botAccentClass\(member, 'working group-live-bubble'\)/)
  assert.match(working, /style=\{botAccentStyle\(member\)\}/)
  assert.match(working, /data-group-live-bubble="true"/)
  assert.match(working, /speakerBody\(item\.activity \|\| item\.title \|\| 'Working…', activityName, tr\)/)
  assert.match(css, /\.group-live-bubble\.has-bot-accent \{\s*background: var\(--bot-bubble-bg\);/)
  assert.match(css, /\.group-live-row \{\s*width: 100%;/)
  assert.doesNotMatch(working, /`\$\{[^}]*\}: `|`\$\{[^}]*\}：`/)
})

test('consecutive live rows from the same bot inherit the header instead of stacking duplicate headers', () => {
  assert.match(working, /state\.shown\.map\(\(item, index\) =>/)
  assert.match(working, /const previous = index > 0 \? state\.shown\[index - 1\]!\.botId : groupSpeaker\(last\)/)
  assert.match(working, /\{previous !== item\.botId \? <GroupLiveHeader/)
})

test('groupTask rows and folds use the same header rule and never duplicate AuthorLabel', () => {
  assert.match(rows, /groupStart && !groupTaskOf\(entry\.data\.groupTask\) \? <AuthorLabel/)
  assert.match(foldRow, /fold\.groupStart \? <GroupLiveHeader botId=\{fold\.bot\} \/> : null/)
  assert.doesNotMatch(foldRow, /AuthorLabel/)
})

test('groupSpeaker and buildChat keep header continuity across groupTask folds and ordinary messages', () => {
  const task = (id: string, bot: string, createdAt: number) => agent(id, bot, createdAt, {
    groupTask: { bot, task: `t-${id}`, title: `Task ${id}`, status: 'started' },
  })
  assert.equal(groupSpeaker(task('s1', 'ada', 1000)), 'ada')
  assert.equal(groupSpeaker(agent('m1', 'ada', 1000)), 'ada')
  assert.equal(groupSpeaker({ id: 'n1', seq: 1, kind: 'notice', createdAt: 1000, data: { text: 'hi' } } as unknown as Entry), undefined)

  const first = buildChat([task('s1', 'ada', 1000), task('s2', 'ada', 1100)])
  assert.equal(first[0]!.kind, 'groupTaskFold')
  assert.equal((first[0] as GroupTaskFold).groupStart, true)
  assert.equal((first[0] as GroupTaskFold).entries.length, 2)

  const continued = buildChat([agent('m0', 'ada', 1000), task('s1', 'ada', 1000), task('s2', 'ada', 1000)])
  assert.equal(continued[0]!.kind, 'separator')
  assert.equal(continued[1]!.kind, 'entry')
  assert.equal((continued[2] as GroupTaskFold).groupStart, false)

  const afterFold = buildChat([task('s1', 'ada', 1000), task('s2', 'ada', 1000), agent('m1', 'ada', 1000)])
  assert.deepEqual(afterFold.map((item) => item.kind), ['groupTaskFold', 'entry'])
  assert.equal(afterFold[1]!.kind === 'entry' && afterFold[1]!.groupStart, false)
  const swapped = buildChat([task('s1', 'ada', 1000), task('s2', 'ada', 1000), agent('m1', 'bob', 1000)])
  assert.equal(swapped[1]!.kind === 'entry' && swapped[1]!.groupStart, true)
})

test('speakerBody strips name prefixes and untranslated task heads in any language', () => {
  assert.equal(speakerBody('Ada: drafting the spec', 'Ada'), 'drafting the spec')
  assert.equal(speakerBody('Ada：正在写规格', 'Ada'), '正在写规格')
  assert.equal(speakerBody('Started: Group UI polish', 'Ada'), 'Group UI polish')
  assert.equal(speakerBody('已开始：群聊 UI 精修', 'Ada', (key) => key === 'Started: {title}' ? '已开始：{title}' : key), '群聊 UI 精修')
  assert.equal(speakerBody('Thinking…', 'Ada'), 'Thinking…')
  assert.equal(speakerBody('Ada: Thinking…', undefined), 'Ada: Thinking…')
})

test('live bubble step expansion stays bound to the bot and its turn or task', () => {
  const steps: Entry[] = [
    agent('a1', 'ada', 1000, { task: 't-1' }),
    agent('a2', 'bob', 1010, { task: 't-1' }),
    agent('a3', 'ada', 1020, { task: 't-2' }),
  ]
  assert.deepEqual(activitySteps(steps, activity('act-1', 'ada', 'Working…')).map((entry) => entry.id), [])
  assert.deepEqual(activitySteps(steps, { ...activity('act-1', 'ada', 'Working…'), taskId: 't-1' }).map((entry) => entry.id), ['a1'])
  assert.match(working, /<Reveal show=\{open\}><WorkingSteps steps=\{activitySteps\(steps, item\)\} \/><\/Reveal>/)
})
