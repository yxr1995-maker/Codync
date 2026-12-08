import assert from 'node:assert/strict'
import { test } from 'node:test'
import { normalizeBot, type PluginSummary } from '../../../shared/models.ts'
import { agentMark, builtInCommand, capsules, isChatCommand, markedAgent, offeredAt, pluginSlashCommandMatch, pluginSlashCommands, returnRuns, sideCommandQuestion, slashCommands } from './slash-commands.ts'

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
  assert.deepEqual(offeredAt(all, 'wholeDraft').map((c) => c.name), ['side', 'new', 'pdf', 'review'])
  assert.deepEqual(offeredAt(all, 'midText').map((c) => c.name), ['pdf'])
  assert.deepEqual(offeredAt(all, 'midText', '2.57.1').map((c) => c.name), ['pdf'])
  assert.deepEqual(offeredAt(all, 'midText', '2.56.2'), [], 'an older host reads a skill only at the start')
  assert.equal(offeredAt(all, 'wholeDraft', '2.56.2').length, 4)
})

test('every command is a capsule with its source\'s symbol; a skill reaches past the start on a host that reads it there', () => {
  const agentCommands = [
    { name: 'review', description: '' },
    { name: 'gstack', description: '', skill: true, source: 'skill' as const },
    { name: 'figma:figma-use', description: '', skill: true, source: 'plugin' as const },
    { name: 'vercel:deploy', description: '', source: 'plugin' as const },
    { name: 'mcp:github:fix', description: '', source: 'mcp' as const },
    { name: 'tidy', description: '', skill: true },
    { name: 'later', description: '', source: 'hook' as never },
  ]
  const bot = normalizeBot({ id: 'b', backend: 'claude', skills: ['pdf'], agentCommands })
  const all = slashCommands(bot, '', installed, [], undefined, true)
  const shown = (map: ReturnType<typeof capsules>) => [...map].map(([name, c]) => [name, c.icon, c.reach])
  assert.deepEqual(shown(capsules(all)), [
    ['side', 'questionmark.circle', 'start'],
    ['new', 'arrow.counterclockwise', 'start'],
    ['plan', 'list.bullet.clipboard', 'start'],
    ['pdf', 'book.pages', 'codync'],
    ['review', 'agent:claude', 'start'],
    ['gstack', 'agent:claude', 'agentSkill'],
    ['figma:figma-use', 'puzzlepiece.extension', 'agentSkill'],
    ['vercel:deploy', 'puzzlepiece.extension', 'start'],
    ['mcp:github:fix', 'point.3.connected.trianglepath.dotted', 'start'],
    ['tidy', 'agent:claude', 'agentSkill'],
    ['later', 'agent:claude', 'start'],
  ])
  assert.deepEqual(all.filter((c) => c.icon === capsules(all).get(c.name)?.icon).length, all.length, 'the list row shows the capsule\'s symbol')
  assert.equal(capsules(all).get('plan')?.title, 'Plan')
  assert.equal(markedAgent(agentMark('claude')), 'claude')
  assert.equal(markedAgent('terminal'), null)
  assert.ok([...capsules(all, '2.56.2').values()].every((c) => c.reach === 'start'), 'an older host reads a skill only at the start')
})

test('the agent\'s own skills the host hands over by file are offered later in the text and drawn as chips', () => {
  const agentCommands = [{ name: 'eli5', description: 'Explain simply', skill: true }, { name: 'compact', description: '' }]
  const bot = normalizeBot({ id: 'b', backend: 'claude', skills: ['pdf'], fastModeSupport: 'unsupported', agentCommands })
  const all = slashCommands(bot, '', installed)
  assert.deepEqual(offeredAt(all, 'midText').map((c) => c.name), ['pdf', 'eli5'], 'not the agent\'s other commands')
  assert.deepEqual([...capsules(all)].filter(([, c]) => c.reach !== 'start').map(([id, c]) => [id, c.reach]), [['pdf', 'codync'], ['eli5', 'agentSkill']])
  assert.deepEqual(offeredAt(all, 'midText', '2.56.2'), [])
})

test('built-in commands come first, then only the bot\'s own skills, by name or title', () => {
  const bot = normalizeBot({ id: 'b', skills: ['pdf', 'code-review'], fastModeSupport: 'offered' })
  assert.deepEqual(slashCommands(bot, '', installed).map((c) => c.name), ['side', 'new', 'pdf', 'code-review'])
  assert.deepEqual(slashCommands(bot, 'review', installed).map((c) => c.name), ['code-review'])
  assert.deepEqual(slashCommands(bot, 'new', installed).map((c) => c.name), ['new'], 'the bot menu\'s New session, typed')
  assert.deepEqual(slashCommands(normalizeBot({ id: 'b', skills: ['pdf'] }), 'xl', installed), [])
  assert.deepEqual(slashCommands(normalizeBot({ id: 'b', fastModeSupport: 'offered' }), '', []).map((c) => c.name), ['side', 'new'], 'Fast mode lives in the run options, not here')
})

test('a bot\'s agent commands follow its skills, matched by name, and fill in like a skill', () => {
  const agentCommands = [{ name: 'review', description: 'Review the changes' }, { name: 'compact', description: '', hint: 'what to keep' }]
  const bot = normalizeBot({ id: 'b', backend: 'claude', skills: ['pdf'], fastModeSupport: 'unsupported', agentCommands })
  const listed = slashCommands(bot, '', installed)
  assert.deepEqual(listed.map((c) => c.name), ['side', 'new', 'pdf', 'review', 'compact'])
  assert.deepEqual(listed[3].action, { kind: 'agent', agent: 'claude', skill: false })
  assert.equal(listed[4].detail, 'what to keep', 'the hint stands in for a missing description')
  assert.deepEqual(slashCommands(bot, 'rev', installed).map((c) => c.name), ['review'])
  const onFallback = normalizeBot({ ...bot, agentStep: { step: 1, agent: 'codex', model: null, since: 0, reason: null } })
  assert.deepEqual(slashCommands(onFallback, 'rev', installed)[0].action, { kind: 'agent', agent: 'codex', skill: false }, 'the agent answering now')
  assert.equal(returnRuns(listed[3], 'rev'), true)
  assert.equal(returnRuns(listed[3], 'review'), false, 'typed out, Return sends it')
  const group = normalizeBot({ id: 'g', kind: 'group', members: ['b'], agentCommands })
  assert.deepEqual(slashCommands(group, '', installed, [bot]).map((c) => c.name), ['side', 'pdf'], 'a group has no agent of its own')
})

test('a group lists every skill one of its bots has, and no Fast mode', () => {
  const group = normalizeBot({ id: 'g', kind: 'group', members: ['a', 'b'] })
  const a = normalizeBot({ id: 'a', name: 'Ada', skills: ['pdf'], fastModeSupport: 'offered' })
  const b = normalizeBot({ id: 'b', name: 'Bo', skills: ['pdf', 'xlsx'], fastModeSupport: 'unsupported' })
  assert.deepEqual(slashCommands(group, '', installed, [a, b]).map((c) => c.name), ['side', 'pdf', 'xlsx'])

  assert.equal(builtInCommand(group, '/fast'), null)
})

test('sending just a built-in command runs it; anything else is a message', () => {
  const bot = normalizeBot({ id: 'b', fastModeSupport: 'offered' })
  assert.equal(builtInCommand(bot, '/fast'), null, 'Fast mode is no command: it goes as typed')
  assert.equal(builtInCommand(bot, '/new')?.action.kind, 'new', 'a bare /new starts a new session, with no confirm')
  assert.equal(builtInCommand(normalizeBot({ id: 'g', kind: 'group' }), '/new'), null, 'a group has no session of its own')
  assert.equal(builtInCommand(bot, '/new please'), null)
})

test('Return runs the highlighted command, but sends a skill already typed out', () => {
  const bot = normalizeBot({ id: 'b', skills: ['pdf'], fastModeSupport: 'offered' })
  const commands = slashCommands(bot, '', installed)
  const fresh = commands.find((c) => c.name === 'new')!
  const pdf = commands.find((c) => c.name === 'pdf')!
  assert.equal(returnRuns(fresh, 'new'), true)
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
  assert.equal(builtInCommand(bot, '/side', '2.54.0')?.action.kind, 'side')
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
    pluginWithCommand('side', { id: 'collide.side', name: 'Collide' }),
    pluginWithCommand('pdf', { id: 'collide.pdf', name: 'Collide PDF' }),
  ]
  const listed = slashCommands(bot, '', installed, [], undefined, false, plugins)
  assert.ok(listed.some((command) => command.name === 'sheet' && command.action.kind === 'plugin'))
  assert.equal(listed.filter((command) => command.name === 'side').length, 1)
  assert.equal(listed.filter((command) => command.name === 'pdf').length, 1)
  assert.equal(listed.find((command) => command.name === 'side')?.action.kind, 'side')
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

  const singleListed = slashCommands(bot, '', installed, [], undefined, false, plugins)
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

  const groupListed = slashCommands(group, '', installed, [bot], undefined, false, plugins)
  assert.equal(groupListed.some((c) => c.name === 'charts'), false)
  assert.equal(groupListed.some((c) => c.name === 'draftnote'), true)

  const matched = pluginSlashCommandMatch(bot, '/charts Q4 revenue', installed, [], undefined, false, plugins)
  assert.equal(matched?.command.name, 'charts')
  assert.equal(matched?.args, 'Q4 revenue')
  assert.equal(pluginSlashCommandMatch(bot, '/side why', installed, [], undefined, false, plugins), null)
})

test('/new is listed only on a host that draws its divider', () => {
  const bot = normalizeBot({ id: 'b' })
  assert.equal(builtInCommand(bot, '/new', '2.57.3')?.action.kind, 'new')
  assert.equal(builtInCommand(bot, '/new', '2.57.2'), null, 'an older host shows nothing for it: the menu, with its confirm')
  assert.equal(slashCommands(bot, 'new', installed, [], '2.57.2').find((c) => c.name === 'new'), undefined)
})

test('plan is listed beside side only on a host with plan threads, in a bot chat, and fills the draft', () => {
  const bot = normalizeBot({ id: 'b', fastModeSupport: 'unsupported' })
  assert.deepEqual(slashCommands(bot, '', [], [], undefined, true).map((c) => c.name), ['side', 'new', 'plan'])
  assert.equal(slashCommands(bot, 'plan', [], []).length, 0, 'an older host has no plan threads')
  const plan = slashCommands(bot, 'plan', [], [], undefined, true)[0]!
  assert.equal(plan.action.kind, 'plan')
  assert.equal(isChatCommand(plan), true, 'kept out of a thread')
  assert.equal(returnRuns(plan, 'plan'), true, 'a bare /plan fills in the topic')
  const group = normalizeBot({ id: 'g', kind: 'group', members: ['b'] })
  assert.equal(slashCommands(group, 'plan', [], [], undefined, true).length, 0)
  assert.equal(builtInCommand(bot, '/plan', undefined, true)?.action.kind, 'plan')
  assert.equal(builtInCommand(bot, '/plan'), null)
})
