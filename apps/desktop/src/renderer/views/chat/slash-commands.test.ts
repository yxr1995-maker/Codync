import assert from 'node:assert/strict'
import { test } from 'node:test'
import { groupFastMode } from '../../../shared/fast-mode.ts'
import { normalizeBot, type PluginSummary } from '../../../shared/models.ts'
import { builtInCommand, chipSkills, offeredAt, pluginSlashCommandMatch, pluginSlashCommands, returnRuns, sideCommandQuestion, slashCommands } from './slash-commands.ts'

function pluginWithCommand(command: string, overrides: Partial<PluginSummary> = {}): PluginSummary {
  return {
    id: 'demo.plugin',
    name: 'Demo',
    version: '1.0.0',
    apiVersion: 'codync/plugin/v2',
    state: 'running',
    enabled: true,
    crashCount: 0,
    ui: { bundleHash: 'hash', entry: 'index.html', slots: ['chat-right-panel'] },
    contributes: {
      commands: [{ command, title: 'Demo command', detail: 'from plugin', slotTarget: 'chat-right-panel' }],
    },
    ...overrides,
  }
}

const installed = [
  { id: 'pdf', name: 'PDF', description: 'PDFs' },
  { id: 'code-review', name: 'Code Review', description: '' },
  { id: 'xlsx', name: 'xlsx', description: '' },
]

test('a slash later in the text offers only the skills', () => {
  const bot = normalizeBot({ id: 'b', backend: 'claude', skills: ['pdf'], fastModeSupport: 'offered', agentCommands: [{ name: 'review', description: '' }] })
  const all = slashCommands(bot, '', installed)
  assert.deepEqual(offeredAt(all, 'wholeDraft').map((c) => c.name), ['fast', 'side', 'pdf', 'review'])
  assert.deepEqual(offeredAt(all, 'midText').map((c) => c.name), ['pdf'])
  assert.deepEqual(offeredAt(all, 'midText', '2.57.1').map((c) => c.name), ['pdf'])
  assert.deepEqual(offeredAt(all, 'midText', '2.56.2'), [], 'an older host reads a skill only at the start')
  assert.equal(offeredAt(all, 'wholeDraft', '2.56.2').length, 4)
})

test('each skill on shows as a chip with its name and description, on a host that reads skills mid-text', () => {
  const bot = normalizeBot({ id: 'b', backend: 'claude', skills: ['pdf'], fastModeSupport: 'offered', agentCommands: [{ name: 'review', description: '' }] })
  const all = slashCommands(bot, '', installed)
  assert.deepEqual([...chipSkills(all)], [['pdf', { title: 'PDF', detail: 'PDFs' }]])
  assert.equal(chipSkills(all, '2.56.2').size, 0)
})

test('built-in commands come first, then only the bot\'s own skills, by name or title', () => {
  const bot = normalizeBot({ id: 'b', skills: ['pdf', 'code-review'], fastModeSupport: 'offered' })
  assert.deepEqual(slashCommands(bot, '', installed).map((c) => c.name), ['fast', 'side', 'pdf', 'code-review'])
  assert.deepEqual(slashCommands(bot, 'review', installed).map((c) => c.name), ['code-review'])
  assert.deepEqual(slashCommands(bot, 'new', installed), [], 'a new session is in the bot\'s menu')
  assert.deepEqual(slashCommands(normalizeBot({ id: 'b', skills: ['pdf'] }), 'xl', installed), [])
  assert.deepEqual(slashCommands(normalizeBot({ id: 'b' }), '', []).map((c) => c.name), ['fast', 'side'], 'offered until the agent says otherwise')
  assert.deepEqual(slashCommands(normalizeBot({ id: 'b', fastModeSupport: 'unsupported' }), '', []).map((c) => c.name), ['side'], 'no Fast mode on offer')
})

test('a bot\'s agent commands follow its skills, matched by name, and fill in like a skill', () => {
  const agentCommands = [{ name: 'review', description: 'Review the changes' }, { name: 'compact', description: '', hint: 'what to keep' }]
  const bot = normalizeBot({ id: 'b', backend: 'claude', skills: ['pdf'], fastModeSupport: 'unsupported', agentCommands })
  const listed = slashCommands(bot, '', installed)
  assert.deepEqual(listed.map((c) => c.name), ['side', 'pdf', 'review', 'compact'])
  assert.deepEqual(listed[2].action, { kind: 'agent', agent: 'claude' })
  assert.equal(listed[3].detail, 'what to keep', 'the hint stands in for a missing description')
  assert.deepEqual(slashCommands(bot, 'rev', installed).map((c) => c.name), ['review'])
  const onFallback = normalizeBot({ ...bot, agentStep: { step: 1, agent: 'codex', model: null, since: 0, reason: null } })
  assert.deepEqual(slashCommands(onFallback, 'rev', installed)[0].action, { kind: 'agent', agent: 'codex' }, 'the agent answering now')
  assert.equal(returnRuns(listed[2], 'rev'), true)
  assert.equal(returnRuns(listed[2], 'review'), false, 'typed out, Return sends it')
  const group = normalizeBot({ id: 'g', kind: 'group', members: ['b'], agentCommands })
  assert.deepEqual(slashCommands(group, '', installed, [bot]).map((c) => c.name), ['side', 'pdf'], 'a group has no agent of its own')
})

test('a group lists its bots\' commands: Fast mode for all of them, then every skill one of them has', () => {
  const group = normalizeBot({ id: 'g', kind: 'group', members: ['a', 'b'] })
  const a = normalizeBot({ id: 'a', name: 'Ada', skills: ['pdf'], fastModeSupport: 'offered' })
  const b = normalizeBot({ id: 'b', name: 'Bo', skills: ['pdf', 'xlsx'], fastModeSupport: 'unsupported' })
  assert.deepEqual(slashCommands(group, '', installed, [a, b]).map((c) => c.name), ['fast', 'side', 'pdf', 'xlsx'])
  assert.deepEqual(slashCommands(group, '', installed, [b]).map((c) => c.name), ['side', 'pdf', 'xlsx'], 'no bot here has Fast mode')
  assert.equal(builtInCommand(group, '/fast', [a, b])?.action.kind, 'fast')
  assert.equal(builtInCommand(group, '/fast', [b]), null)

  const both = [a, normalizeBot({ ...b, fastModeSupport: 'offered' })]
  assert.equal(groupFastMode(both)?.state, 'off')
  assert.equal(groupFastMode([{ ...a, fastMode: true }, both[1]!])?.state, 'off', 'on once every bot has it on')
  const on = both.map((m) => ({ ...m, fastMode: true }))
  assert.equal(groupFastMode(on)?.state, 'on')
  const refused = groupFastMode([on[0]!, { ...on[1]!, fastModeSupport: 'refused', fastModeIssue: 'quota' }])
  assert.equal(refused?.state, 'refused')
  assert.match(refused?.detail ?? '', /^Bo: The agent turned it off: quota/)
  assert.deepEqual(groupFastMode([a, b])?.members.map((m) => m.id), ['a'], 'only the bots that have it')
})

test('sending just a built-in command runs it; anything else is a message', () => {
  const bot = normalizeBot({ id: 'b', fastModeSupport: 'offered' })
  assert.equal(builtInCommand(bot, '/fast ')?.action.kind, 'fast')
  assert.equal(builtInCommand(bot, '/new'), null, 'reaches the agent as typed')
  assert.equal(builtInCommand(bot, '/fast please'), null)
  assert.equal(builtInCommand(normalizeBot({ id: 'b', fastModeSupport: 'unsupported' }), '/fast'), null, 'without Fast mode it reaches the agent')
})

test('Return runs the highlighted command, but sends a skill already typed out', () => {
  const bot = normalizeBot({ id: 'b', skills: ['pdf'], fastModeSupport: 'offered' })
  const commands = slashCommands(bot, '', installed)
  const fast = commands.find((c) => c.name === 'fast')!
  const pdf = commands.find((c) => c.name === 'pdf')!
  assert.equal(returnRuns(fast, ''), true)
  assert.equal(returnRuns(pdf, 'pd'), true)
  assert.equal(returnRuns(pdf, 'pdf'), false)
})

test('side question is offered in every chat the app opens, old hosts included', () => {
  const bot = normalizeBot({ id: 'b', fastModeSupport: 'offered' })
  const own = slashCommands(bot, 'side', installed)
  const side = own.find((c) => c.name === 'side')
  assert.equal(side?.action.kind, 'side')
  assert.equal(side?.detail, 'Ask one question about the chat so far, without tools or a new turn')
  assert.equal(returnRuns(side!, 'side'), true, 'a bare /side opens the window')
  const group = normalizeBot({ id: 'g', kind: 'group', members: ['b'] })
  assert.equal(slashCommands(group, 'side', installed).find((c) => c.name === 'side')?.action.kind, 'side')
  assert.equal(builtInCommand(bot, '/side')?.action.kind, 'side')
  // The question leaves the app for the floating window, so an older host never turns it into a chat turn.
  assert.equal(builtInCommand(bot, '/side', [], '2.54.0')?.action.kind, 'side')
})

test('a typed /side command carries its question, and nothing else counts as one', () => {
  assert.deepEqual(sideCommandQuestion('/side'), { question: '' })
  assert.deepEqual(sideCommandQuestion('  /side  '), { question: '' })
  assert.deepEqual(sideCommandQuestion('/side 测试'), { question: '测试' })
  assert.deepEqual(sideCommandQuestion('/side why did this fail?'), { question: 'why did this fail?' })
  assert.deepEqual(sideCommandQuestion('/side\n第二行'), { question: '第二行' })
  assert.equal(sideCommandQuestion('/sidebar'), null)
  assert.equal(sideCommandQuestion('/sidecar x'), null)
  assert.equal(sideCommandQuestion('hello /side x'), null)
  assert.equal(sideCommandQuestion(''), null)
})

test('plugin slash commands inject after built-ins and never collide with reserved names', () => {
  const bot = normalizeBot({ id: 'b', skills: ['pdf'], fastModeSupport: 'offered' })
  const plugins = [
    pluginWithCommand('sheet'),
    pluginWithCommand('fast', { id: 'collide.fast', name: 'Collide' }),
    pluginWithCommand('pdf', { id: 'collide.pdf', name: 'Collide PDF' }),
  ]
  const listed = slashCommands(bot, '', installed, [], undefined, plugins)
  assert.ok(listed.some((command) => command.name === 'sheet' && command.action.kind === 'plugin'))
  assert.equal(listed.filter((command) => command.name === 'fast').length, 1)
  assert.equal(listed.filter((command) => command.name === 'pdf').length, 1)
  assert.equal(listed.find((command) => command.name === 'fast')?.action.kind, 'fast')
  assert.equal(listed.find((command) => command.name === 'pdf')?.action.kind, 'skill')
  const alone = pluginSlashCommands(plugins, 'sheet')
  assert.equal(alone[0]?.action.kind, 'plugin')
  assert.equal(returnRuns(alone[0]!, '/sheet'), true)
})


test('v2 plugin commands support name/description/panel/when aliases, plugin source metadata, and typed invocation', () => {
  const bot = normalizeBot({ id: 'b1', skills: [], fastModeSupport: 'unsupported' })
  const group = normalizeBot({ id: 'g1', kind: 'group', members: ['b1'], skills: [] })
  const plugins: PluginSummary[] = [
    {
      id: 'v1.cmd',
      name: 'Legacy',
      version: '1.0.0',
      apiVersion: 'codync/plugin/v1',
      state: 'running',
      enabled: true,
      scopes: [],
      crashCount: 0,
      lastError: null,
      contributes: {
        commands: [{ name: 'legacy', description: 'Should not mount' }],
      },
    },
    {
      id: 'org.charts',
      name: 'Charts',
      version: '2.0.0',
      apiVersion: 'codync/plugin/v2',
      state: 'running',
      enabled: true,
      scopes: ['chat:draft:write'],
      slots: [{ slot: 'chat-right-panel', title: 'Charts', entry: 'panel.html' }],
      ui: { entry: 'index.html', bundleHash: 'h1', slots: ['chat-right-panel'] },
      crashCount: 0,
      lastError: null,
      contributes: {
        commands: [
          {
            name: 'charts',
            description: 'Open chart panel',
            panel: 'chat-right-panel',
            when: "chatKind == 'single'",
          },
          {
            name: 'draftnote',
            description: 'Prepare summary draft',
          },
        ],
      },
    },
  ]

  const singleListed = slashCommands(bot, '', installed, [], undefined, plugins)
  assert.equal(singleListed.some((c) => c.name === 'legacy'), false)
  const chartsCmd = singleListed.find((c) => c.name === 'charts')
  assert.equal(chartsCmd?.title, '/charts')
  assert.equal(chartsCmd?.detail, 'Open chart panel · Charts')
  assert.deepEqual(chartsCmd?.action, {
    kind: 'plugin',
    pluginId: 'org.charts',
    pluginName: 'Charts',
    command: 'charts',
    slotTarget: 'chat-right-panel',
  })

  const groupListed = slashCommands(group, '', installed, [bot], undefined, plugins)
  assert.equal(groupListed.some((c) => c.name === 'charts'), false)
  assert.equal(groupListed.some((c) => c.name === 'draftnote'), true)

  const matched = pluginSlashCommandMatch(bot, '/charts Q4 revenue', installed, [], undefined, plugins)
  assert.equal(matched?.command.name, 'charts')
  assert.equal(matched?.args, 'Q4 revenue')
  assert.equal(pluginSlashCommandMatch(bot, '/side why', installed, [], undefined, plugins), null)
})
