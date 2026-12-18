import assert from 'node:assert/strict'
import { existsSync, readFileSync } from 'node:fs'
import { registerHooks } from 'node:module'
import { test } from 'node:test'
import ts from 'typescript'
import { isUnknownMethodError } from './host-error.ts'
import type { Network } from './network.ts'
import {
  MAX_ALLOWED_PEERS,
  MAX_PEER_ID_LEN,
  MAX_SERVER_ID_LEN,
  MAX_SHARED_SERVERS,
  MAX_SHARED_SKILLS,
  MAX_SKILL_ID_LEN,
  MAX_TOOLS_PER_RULE,
  MAX_TOOL_NAME_LEN,
  beginRemoteShareOp,
  buildSharedMcpServerRows,
  createRemoteShareAsyncChannels,
  defaultRemoteSharePolicy,
  formatToolNameList,
  hasConfiguredRemoteShareEntries,
  invalidateAllRemoteShareOps,
  isAuditUnavailableError,
  isForbiddenError,
  isRemoteShareOpCurrent,
  isRemoteShareTargetMatch,
  listNetworkPeerChoices,
  mergeSkippedPeers,
  normalizeAllowedPeers,
  normalizeSharedMcpServers,
  normalizeSharedSkills,
  normalizeToolNameList,
  parseRemoteShareAuditResponse,
  parseRemoteSharePolicyResponse,
  parseRemoteSharedMcpToolsResponse,
  parseRemoteSharedSkillContent,
  parseRemoteSharedSkillsResponse,
  parseSetRemoteSharePolicyResponse,
  parseToolNameListInput,
  setPolicyEnabled,
  shouldExpandRemoteShareConfig,
  shouldShowManagedNetworkSection,
  toggleAllowedPeer,
  toggleSharedMcpServer,
  toggleSharedSkill,
  updateSharedMcpServerRule,
  utf8ByteLength,
  validatePeerIdentifier,
  validateServerId,
  validateSkillId,
  validateToolName,
  validationErrorPhrase,
  type RemoteSharePolicy,
} from './remote-share.ts'
import type { HostTransport } from '../renderer/client/host-client.ts'

registerHooks({
  resolve(specifier, context, nextResolve) {
    if (specifier.startsWith('@shared/')) {
      return nextResolve(new URL(`./${specifier.slice(8)}.ts`, import.meta.url).href, context)
    }
    if (specifier.startsWith('.') && context.parentURL && !/\.[a-z]+$/.test(specifier)) {
      const url = new URL(`${specifier}.ts`, context.parentURL)
      if (existsSync(url)) return nextResolve(url.href, context)
    }
    return nextResolve(specifier, context)
  },
  load(url, context, nextLoad) {
    if (url.endsWith('.ts')) {
      return {
        format: 'module',
        shortCircuit: true,
        source: ts.transpileModule(readFileSync(new URL(url), 'utf8'), {
          compilerOptions: { target: ts.ScriptTarget.ESNext, module: ts.ModuleKind.ESNext },
        }).outputText,
      }
    }
    return nextLoad(url, context)
  },
})

function samplePolicy(overrides: Partial<RemoteSharePolicy> = {}): RemoteSharePolicy {
  return {
    enabled: false,
    allowedPeers: [],
    sharedMcpServers: [],
    sharedSkills: [],
    ...overrides,
  }
}

test('parsers validate all 6 remote-share RPC payloads and reject malformed data', () => {
  const validPolicyResp = {
    policy: {
      enabled: true,
      allowedPeers: ['mac-b'],
      sharedMcpServers: [{ serverId: 'github', allowedTools: ['get_issue'], readOnlyTools: ['search_code'] }],
      sharedSkills: ['pdf'],
    },
    mirrors: [
      {
        skillId: 'pdf',
        computer: 'mac-b',
        virtualId: 'pdf@mac-b',
        name: 'PDF Helper',
        description: 'Read PDFs',
        source: 'custom',
        sha256: 'abc123',
        sizeBytes: 120,
        fetchedAtMs: 1_700_000_000_000,
        localCollision: false,
      },
    ],
    cachedSkills: [
      {
        skillId: 'pdf',
        computer: 'mac-b',
        virtualId: 'pdf@mac-b',
        name: 'PDF Helper',
        description: 'Read PDFs',
        source: 'custom',
        sha256: 'abc123',
        sizeBytes: 120,
        fetchedAtMs: 1_700_000_000_000,
        localCollision: false,
        markdown: '---\nname: PDF Helper\n---\nBody',
        body: 'Body',
      },
    ],
  }
  const parsedPolicyResp = parseRemoteSharePolicyResponse(validPolicyResp)
  assert.ok(parsedPolicyResp)
  assert.equal(parsedPolicyResp.policy.enabled, true)
  assert.equal(parsedPolicyResp.mirrors.length, 1)
  assert.equal(parsedPolicyResp.cachedSkills[0]?.body, 'Body')

  assert.equal(parseRemoteSharePolicyResponse(null), null)
  assert.equal(parseRemoteSharePolicyResponse({ ...validPolicyResp, policy: { enabled: 'yes' } }), null)
  assert.equal(parseRemoteSharePolicyResponse({ ...validPolicyResp, mirrors: [{ skillId: 'x' }] }), null)
  assert.equal(parseRemoteSharePolicyResponse({ ...validPolicyResp, cachedSkills: [{ ...validPolicyResp.mirrors[0] }] }), null)

  const parsedSet = parseSetRemoteSharePolicyResponse({ policy: validPolicyResp.policy })
  assert.ok(parsedSet)
  assert.deepEqual(parsedSet.policy.allowedPeers, ['mac-b'])
  assert.equal(parseSetRemoteSharePolicyResponse({ policy: null }), null)

  const validMcpTools = {
    servers: [
      {
        virtualName: 'mcp_github@mac-b',
        serverId: 'github',
        computer: 'mac-b',
        name: 'GitHub',
        description: 'Issues & PRs',
        tools: [
          {
            virtualName: 'mcp_github@mac-b',
            virtualToolName: 'mcp_github@mac-b::get_issue',
            serverId: 'github',
            computer: 'mac-b',
            name: 'get_issue',
            description: 'Read an issue',
            inputSchema: { type: 'object' },
            annotations: { readOnlyHint: true, destructiveHint: false, idempotentHint: true },
          },
        ],
      },
    ],
    tools: [
      {
        virtualName: 'mcp_github@mac-b',
        virtualToolName: 'mcp_github@mac-b::get_issue',
        serverId: 'github',
        computer: 'mac-b',
        name: 'get_issue',
        description: 'Read an issue',
        inputSchema: { type: 'object' },
        annotations: { readOnlyHint: true, destructiveHint: false },
      },
    ],
    skippedPeers: [{ computer: 'mac-c', error: 'timeout' }],
  }
  const parsedTools = parseRemoteSharedMcpToolsResponse(validMcpTools)
  assert.ok(parsedTools)
  assert.equal(parsedTools.servers[0]?.tools[0]?.virtualToolName, 'mcp_github@mac-b::get_issue')
  assert.equal(parsedTools.skippedPeers[0]?.computer, 'mac-c')
  assert.equal(parseRemoteSharedMcpToolsResponse({ ...validMcpTools, tools: [{ name: 'bad' }] }), null)
  assert.equal(
    parseRemoteSharedMcpToolsResponse({
      ...validMcpTools,
      tools: [{ ...validMcpTools.tools[0], inputSchema: 'not-object' }],
    }),
    null,
  )

  const validSkills = {
    skills: [
      {
        id: 'pdf',
        virtualId: 'pdf@mac-b',
        computer: 'mac-b',
        name: 'PDF Helper',
        description: 'Read PDFs',
        source: 'custom',
        sha256: 'abc',
        sizeBytes: 42,
        localCollision: true,
        readOnly: true,
      },
    ],
    skippedPeers: [],
  }
  const parsedSkills = parseRemoteSharedSkillsResponse(validSkills)
  assert.ok(parsedSkills)
  assert.equal(parsedSkills.skills[0]?.localCollision, true)
  assert.equal(parseRemoteSharedSkillsResponse({ skills: [{ id: 'pdf', sizeBytes: -1 }], skippedPeers: [] }), null)

  const validSkillRead = {
    ...validSkills.skills[0],
    markdown: '---\nname: PDF Helper\n---\n\nSafe',
    body: 'Safe',
    redacted: true,
    cached: true,
  }
  const parsedSkillRead = parseRemoteSharedSkillContent(validSkillRead)
  assert.ok(parsedSkillRead)
  assert.equal(parsedSkillRead.redacted, true)
  assert.equal(parsedSkillRead.cached, true)
  assert.equal(parseRemoteSharedSkillContent({ ...validSkillRead, redacted: 'no' }), null)

  const validAudit = {
    entries: [
      {
        atMs: 1_700_000_000_123,
        peerId: 'ab12cd',
        peerName: 'mac-b',
        callerAgent: 'lead',
        op: 'call_shared_mcp_tool',
        serverId: 'github',
        toolName: 'get_issue',
        outcome: 'ok',
        durationMs: 18,
        redacted: false,
      },
    ],
  }
  const parsedAudit = parseRemoteShareAuditResponse(validAudit)
  assert.ok(parsedAudit)
  assert.equal(parsedAudit.entries[0]?.toolName, 'get_issue')
  assert.equal(parseRemoteShareAuditResponse({ entries: [{ atMs: -5 }] }), null)
})

test('identifier validators reject empty, control chars, traversal, @, and oversize inputs', () => {
  assert.deepEqual(validatePeerIdentifier('  mac-b.home  '), { ok: true, value: 'mac-b.home' })
  assert.deepEqual(validateServerId('github'), { ok: true, value: 'github' })
  assert.deepEqual(validateToolName('get_issue'), { ok: true, value: 'get_issue' })
  assert.deepEqual(validateSkillId('pdf_helper-2'), { ok: true, value: 'pdf_helper-2' })

  const emptyCases = ['', '   ']
  for (const raw of emptyCases) {
    assert.equal(validatePeerIdentifier(raw).ok, false)
    assert.equal(validateServerId(raw).ok, false)
    assert.equal(validateToolName(raw).ok, false)
    assert.equal(validateSkillId(raw).ok, false)
  }

  const badIds = ['a/b', 'a\\b', '../secret', 'a..b', 'a@b', 'bad\0id', 'bad\nid', 'bad\u001bid']
  for (const raw of badIds) {
    assert.equal(validatePeerIdentifier(raw).ok, false, `peer: ${JSON.stringify(raw)}`)
    assert.equal(validateServerId(raw).ok, false, `server: ${JSON.stringify(raw)}`)
    assert.equal(validateSkillId(raw).ok, false, `skill: ${JSON.stringify(raw)}`)
  }

  // Tool names align with backend `parse_tool_list`: `/` and `@` are permitted, control chars & `\0` are rejected.
  assert.deepEqual(validateToolName('github/get_issue'), { ok: true, value: 'github/get_issue' })
  assert.deepEqual(validateToolName('ns@v1/read'), { ok: true, value: 'ns@v1/read' })
  for (const raw of ['bad\0id', 'bad\nid', 'bad\u001bid']) {
    assert.equal(validateToolName(raw).ok, false, `tool: ${JSON.stringify(raw)}`)
  }

  // Peer rejects internal whitespace; skill rejects uppercase and leading dash/dot.
  assert.equal(validatePeerIdentifier('mac b').ok, false)
  assert.equal(validateSkillId('BadSkill').ok, false)
  assert.equal(validateSkillId('-skill').ok, false)
  assert.equal(validateSkillId('.hidden').ok, false)

  // UTF-8 byte-length checks (matching Rust `str::len()`).
  assert.equal(utf8ByteLength('abc'), 3)
  assert.equal(utf8ByteLength('中'), 3)
  assert.equal(utf8ByteLength('🚀'), 4)

  assert.equal(validatePeerIdentifier('a'.repeat(MAX_PEER_ID_LEN)).ok, true)
  assert.equal(validatePeerIdentifier('a'.repeat(MAX_PEER_ID_LEN + 1)).ok, false)
  assert.equal(validatePeerIdentifier('中'.repeat(42)).ok, true) // 126 bytes <= 128
  assert.deepEqual(validatePeerIdentifier('中'.repeat(43)), { ok: false, code: 'tooLong', detail: '中'.repeat(43) }) // 129 bytes > 128

  assert.equal(validateServerId('a'.repeat(MAX_SERVER_ID_LEN)).ok, true)
  assert.equal(validateServerId('a'.repeat(MAX_SERVER_ID_LEN + 1)).ok, false)
  assert.equal(validateServerId('中'.repeat(42)).ok, true)
  assert.equal(validateServerId('中'.repeat(43)).ok, false)

  assert.equal(validateToolName('a'.repeat(MAX_TOOL_NAME_LEN)).ok, true)
  assert.equal(validateToolName('a'.repeat(MAX_TOOL_NAME_LEN + 1)).ok, false)
  assert.equal(validateToolName('中'.repeat(85)).ok, true) // 255 bytes <= 256
  assert.deepEqual(validateToolName('中'.repeat(86)), { ok: false, code: 'tooLong', detail: '中'.repeat(86) }) // 258 bytes > 256

  assert.equal(validateSkillId('a'.repeat(MAX_SKILL_ID_LEN)).ok, true)
  assert.equal(validateSkillId('a'.repeat(MAX_SKILL_ID_LEN + 1)).ok, false)
})

test('list normalizers deduplicate and enforce backend max limits', () => {
  const peers = normalizeAllowedPeers(['Mac-A', 'mac-a', 'mac-b'])
  assert.deepEqual(peers, { ok: true, value: ['Mac-A', 'mac-b'] })

  const maxPeers = Array.from({ length: MAX_ALLOWED_PEERS }, (_, i) => `peer-${i}`)
  assert.equal(normalizeAllowedPeers(maxPeers).ok, true)
  const overPeers = normalizeAllowedPeers([...maxPeers, 'peer-overflow'])
  assert.deepEqual(overPeers, { ok: false, code: 'limitExceeded', detail: String(MAX_ALLOWED_PEERS) })

  const maxServers = Array.from({ length: MAX_SHARED_SERVERS }, (_, i) => ({
    serverId: `srv-${i}`,
    allowedTools: [],
    readOnlyTools: [],
  }))
  assert.equal(normalizeSharedMcpServers(maxServers).ok, true)
  const overServers = normalizeSharedMcpServers([
    ...maxServers,
    { serverId: 'srv-overflow', allowedTools: [], readOnlyTools: [] },
  ])
  assert.deepEqual(overServers, { ok: false, code: 'limitExceeded', detail: String(MAX_SHARED_SERVERS) })

  const maxTools = Array.from({ length: MAX_TOOLS_PER_RULE }, (_, i) => `tool_${i}`)
  assert.equal(normalizeToolNameList(maxTools).ok, true)
  const overTools = normalizeToolNameList([...maxTools, 'tool_overflow'])
  assert.deepEqual(overTools, { ok: false, code: 'limitExceeded', detail: String(MAX_TOOLS_PER_RULE) })

  const maxSkills = Array.from({ length: MAX_SHARED_SKILLS }, (_, i) => `skill-${i}`)
  assert.equal(normalizeSharedSkills(maxSkills).ok, true)
  const overSkills = normalizeSharedSkills([...maxSkills, 'skill-overflow'])
  assert.deepEqual(overSkills, { ok: false, code: 'limitExceeded', detail: String(MAX_SHARED_SKILLS) })
})

test('parseToolNameListInput handles comma, newline, semicolon, slash/@ tool names, and rejection', () => {
  const parsed = parseToolNameListInput(' github/get_issue, org@v2/list_prs\ngithub/get_issue;\n\nsearch_code , ')
  assert.deepEqual(parsed, { ok: true, value: ['github/get_issue', 'org@v2/list_prs', 'search_code'] })
  if (parsed.ok) {
    assert.equal(formatToolNameList(parsed.value), 'github/get_issue, org@v2/list_prs, search_code')
  }

  assert.equal(parseToolNameListInput('get_issue, bad\u001btool').ok, false)
  assert.equal(parseToolNameListInput('get_issue\nbad\0tool').ok, false)
  assert.equal(parseToolNameListInput('').ok, true)
})

test('immutable policy helpers toggle peers, servers, tool filters, skills, and expand visibility', () => {
  const base = defaultRemoteSharePolicy()
  assert.deepEqual(base, {
    enabled: false,
    allowedPeers: [],
    sharedMcpServers: [],
    sharedSkills: [],
  })
  assert.equal(hasConfiguredRemoteShareEntries(base), false)
  assert.equal(shouldExpandRemoteShareConfig(base), false)

  const enabled = setPolicyEnabled(base, true)
  assert.equal(base.enabled, false)
  assert.equal(enabled.enabled, true)
  assert.equal(shouldExpandRemoteShareConfig(enabled), true)

  const withPeer = toggleAllowedPeer(enabled, 'Mac-B')
  assert.ok(withPeer.ok)
  assert.deepEqual(withPeer.value.allowedPeers, ['Mac-B'])
  const withoutPeer = toggleAllowedPeer(withPeer.value, 'mac-b')
  assert.ok(withoutPeer.ok)
  assert.deepEqual(withoutPeer.value.allowedPeers, [])

  const withServer = toggleSharedMcpServer(withoutPeer.value, 'github')
  assert.ok(withServer.ok)
  assert.deepEqual(withServer.value.sharedMcpServers, [{ serverId: 'github', allowedTools: [], readOnlyTools: [] }])

  const withRules = updateSharedMcpServerRule(withServer.value, 'github', {
    allowedTools: ['github/get_issue', 'github/get_issue'],
    readOnlyTools: ['ns@v1/inspect_repo'],
  })
  assert.ok(withRules.ok)
  assert.deepEqual(withRules.value.sharedMcpServers, [
    { serverId: 'github', allowedTools: ['github/get_issue'], readOnlyTools: ['ns@v1/inspect_repo'] },
  ])

  const badRule = updateSharedMcpServerRule(withServer.value, 'github', { allowedTools: ['bad\0tool'] })
  assert.equal(badRule.ok, false)

  const withSkill = toggleSharedSkill(withRules.value, 'pdf')
  assert.ok(withSkill.ok)
  assert.deepEqual(withSkill.value.sharedSkills, ['pdf'])
  const withoutSkill = toggleSharedSkill(withSkill.value, 'pdf')
  assert.ok(withoutSkill.ok)
  assert.deepEqual(withoutSkill.value.sharedSkills, [])
  assert.equal(toggleSharedSkill(withoutSkill.value, '../bad').ok, false)

  // Legacy entries failing strict validation can still be unchecked & removed cleanly, while adding them fails.
  const legacy = samplePolicy({
    enabled: true,
    allowedPeers: ['bad@peer'],
    sharedMcpServers: [{ serverId: 'legacy/srv', allowedTools: [], readOnlyTools: [] }],
    sharedSkills: ['Bad_Skill'],
  })
  const removedLegacyPeer = toggleAllowedPeer(legacy, 'bad@peer')
  assert.ok(removedLegacyPeer.ok)
  assert.deepEqual(removedLegacyPeer.value.allowedPeers, [])
  assert.equal(toggleAllowedPeer(removedLegacyPeer.value, 'bad@peer').ok, false)

  const removedLegacySrv = toggleSharedMcpServer(legacy, 'legacy/srv')
  assert.ok(removedLegacySrv.ok)
  assert.deepEqual(removedLegacySrv.value.sharedMcpServers, [])
  assert.equal(toggleSharedMcpServer(removedLegacySrv.value, 'legacy/srv').ok, false)

  const removedLegacySkill = toggleSharedSkill(legacy, 'Bad_Skill')
  assert.ok(removedLegacySkill.ok)
  assert.deepEqual(removedLegacySkill.value.sharedSkills, [])
  assert.equal(toggleSharedSkill(removedLegacySkill.value, 'Bad_Skill').ok, false)

  // Legacy entries in policy also never block adding new valid items.
  const addedValidBesideLegacy = toggleAllowedPeer(legacy, 'mac-b')
  assert.ok(addedValidBesideLegacy.ok)
  assert.deepEqual(addedValidBesideLegacy.value.allowedPeers, ['bad@peer', 'mac-b'])

  // Even while disabled, pre-existing rules keep the config panel expanded so users can edit/clear them.
  const disabledWithRules = samplePolicy({ enabled: false, sharedSkills: ['pdf'] })
  assert.equal(shouldExpandRemoteShareConfig(disabledWithRules), true)
})

test('async sequence channels isolate policy load/save and invalidate all ops on !manageable', () => {
  const channels = createRemoteShareAsyncChannels('comp-1')
  const saveToken = beginRemoteShareOp(channels, 'policySaveSeq')
  const loadToken1 = beginRemoteShareOp(channels, 'policyLoadSeq')

  // Concurrent reconnect loadPolicy bumps policyLoadSeq without invalidating in-flight saveToken.
  const loadToken2 = beginRemoteShareOp(channels, 'policyLoadSeq')
  assert.equal(isRemoteShareOpCurrent(channels, 'policyLoadSeq', loadToken1, true), false)
  assert.equal(isRemoteShareOpCurrent(channels, 'policyLoadSeq', loadToken2, true), true)
  assert.equal(isRemoteShareOpCurrent(channels, 'policySaveSeq', saveToken, true), true)
  assert.equal(
    isRemoteShareTargetMatch(saveToken.computerId, channels.computerId, saveToken.seq, channels.policySaveSeq),
    true,
  )

  // Going !manageable immediately rejects in-flight checks and invalidates every channel.
  assert.equal(isRemoteShareOpCurrent(channels, 'policySaveSeq', saveToken, false), false)
  const browseToken = beginRemoteShareOp(channels, 'browseSeq')
  const previewToken = beginRemoteShareOp(channels, 'previewSeq')
  const auditToken = beginRemoteShareOp(channels, 'auditSeq')
  invalidateAllRemoteShareOps(channels)
  assert.equal(isRemoteShareOpCurrent(channels, 'policyLoadSeq', loadToken2, true), false)
  assert.equal(isRemoteShareOpCurrent(channels, 'policySaveSeq', saveToken, true), false)
  assert.equal(isRemoteShareOpCurrent(channels, 'browseSeq', browseToken, true), false)
  assert.equal(isRemoteShareOpCurrent(channels, 'previewSeq', previewToken, true), false)
  assert.equal(isRemoteShareOpCurrent(channels, 'auditSeq', auditToken, true), false)
})

test('buildSharedMcpServerRows excludes composio connectors while keeping saved legacy rules removable', () => {
  const rows = buildSharedMcpServerRows(
    [
      { id: 'github', name: 'GitHub', kind: 'remote', auth: 'signedIn' },
      { id: 'local-fs', name: 'Filesystem', kind: 'local', auth: 'none' },
      { id: 'composio-slack', name: 'Slack', kind: 'composio', auth: 'none' },
      { id: 'composio-linear', name: 'Linear', kind: 'Composio', auth: 'none' },
    ],
    [
      { serverId: 'github', allowedTools: ['get_issue'], readOnlyTools: [] },
      { serverId: 'composio-slack', allowedTools: [], readOnlyTools: [] },
    ],
  )
  assert.deepEqual(
    rows.map((r) => ({ id: r.serverId, installed: r.installed, hasRule: r.rule !== null })),
    [
      { id: 'github', installed: true, hasRule: true },
      { id: 'local-fs', installed: true, hasRule: false },
      { id: 'composio-slack', installed: false, hasRule: true },
    ],
  )
})

test('shouldShowManagedNetworkSection restores SSH remote-share access without blank headers on old hosts', () => {
  assert.equal(
    shouldShowManagedNetworkSection({
      isManaged: true,
      ownNetworksCount: 0,
      assistantsCount: 0,
      joined: true,
      remoteShareVisible: false,
    }),
    false,
  )
  assert.equal(
    shouldShowManagedNetworkSection({
      isManaged: true,
      ownNetworksCount: 0,
      assistantsCount: 0,
      joined: true,
      remoteShareVisible: true,
    }),
    true,
  )
  assert.equal(
    shouldShowManagedNetworkSection({
      isManaged: true,
      ownNetworksCount: 1,
      assistantsCount: 0,
      joined: true,
      remoteShareVisible: false,
    }),
    true,
  )
  assert.equal(
    shouldShowManagedNetworkSection({
      isManaged: false,
      ownNetworksCount: 0,
      assistantsCount: 0,
      joined: false,
      remoteShareVisible: false,
    }),
    true,
  )
})

test('listNetworkPeerChoices, mergeSkippedPeers, and target identity guards work cleanly', () => {
  const singleNet: Network[] = [
    {
      id: 'n1',
      name: 'home',
      computer: 'mac-a',
      role: 'owner',
      canInvite: true,
      canRecover: false,
      connector: 'public',
      computers: [
        { name: 'mac-a', role: 'owner', me: true, online: true, agents: [], canRemove: false, canPromote: false },
        { name: 'mac-b', role: 'member', me: false, online: true, agents: [], canRemove: true, canPromote: true },
        { name: 'cloud', role: 'member', me: false, online: false, agents: [], canRemove: true, canPromote: false },
      ],
      rules: [],
    },
  ]

  const choicesSingle = listNetworkPeerChoices(singleNet, ['MAC-B', 'custom-peer-id'])
  assert.deepEqual(
    choicesSingle.map((c) => ({ id: c.id, selected: c.selected, configuredOnly: c.configuredOnly, online: c.online })),
    [
      { id: 'mac-b', selected: true, configuredOnly: false, online: true },
      { id: 'cloud.home', selected: false, configuredOnly: false, online: false },
      { id: 'custom-peer-id', selected: true, configuredOnly: true, online: false },
    ],
  )

  const multiNet: Network[] = [
    ...singleNet,
    {
      id: 'n2',
      name: 'work',
      computer: 'mac-a',
      role: 'admin',
      canInvite: true,
      canRecover: false,
      connector: 'private',
      computers: [
        { name: 'mac-a', role: 'admin', me: true, online: true, agents: [], canRemove: false, canPromote: false },
        { name: 'mac-c', role: 'member', me: false, online: true, agents: [], canRemove: false, canPromote: false },
      ],
      rules: [],
    },
  ]
  const choicesMulti = listNetworkPeerChoices(multiNet, ['mac-c.work'])
  assert.deepEqual(
    choicesMulti.map((c) => ({ id: c.id, selected: c.selected })),
    [
      { id: 'mac-b.home', selected: false },
      { id: 'cloud.home', selected: false },
      { id: 'mac-c.work', selected: true },
    ],
  )

  assert.deepEqual(
    mergeSkippedPeers(
      [{ computer: 'mac-b', error: 'timeout' }],
      [{ computer: 'MAC-B', error: 'offline' }, { computer: 'mac-c', error: 'disabled' }],
    ),
    [
      { computer: 'mac-b', error: 'timeout' },
      { computer: 'mac-c', error: 'disabled' },
    ],
  )

  // Stale async response isolation when switching computers or superseding a request.
  assert.equal(isRemoteShareTargetMatch('comp-1', 'comp-1', 3, 3), true)
  assert.equal(isRemoteShareTargetMatch('comp-1', 'comp-2', 3, 3), false)
  assert.equal(isRemoteShareTargetMatch('comp-1', 'comp-1', 2, 3), false)

  assert.equal(validationErrorPhrase('empty'), 'Value cannot be empty.')
  assert.equal(validationErrorPhrase('limitExceeded'), 'Maximum limit reached.')
})

test('HostClient remote-share RPC methods align with contract and degrade cleanly on 404/403', async () => {
  const { HostClient, HostError } = await import('../renderer/client/host-client.ts')
  const calls: { method: string; body: unknown; timeoutMs: number }[] = []

  const transport: HostTransport = {
    async call(method, body, timeoutMs) {
      calls.push({ method, body, timeoutMs })
      switch (method) {
        case 'remoteSharePolicy':
          return {
            policy: { enabled: false, allowedPeers: [], sharedMcpServers: [], sharedSkills: [] },
            mirrors: [],
            cachedSkills: [],
          }
        case 'setRemoteSharePolicy':
          return {
            policy: {
              enabled: true,
              allowedPeers: ['mac-b'],
              sharedMcpServers: [{ serverId: 'github', allowedTools: [], readOnlyTools: [] }],
              sharedSkills: ['pdf'],
            },
          }
        case 'remoteSharedMcpTools':
          return { servers: [], tools: [], skippedPeers: [] }
        case 'remoteSharedSkills':
          return { skills: [], skippedPeers: [] }
        case 'remoteSharedSkillRead':
          return {
            id: 'pdf',
            virtualId: 'pdf@mac-b',
            computer: 'mac-b',
            name: 'PDF',
            description: 'Read PDF',
            source: 'custom',
            sha256: 'deadbeef',
            sizeBytes: 10,
            markdown: '# PDF',
            body: '# PDF',
            redacted: false,
            cached: true,
            localCollision: false,
            readOnly: true,
          }
        case 'remoteShareAudit':
          return { entries: [] }
        default:
          throw new HostError(404, 'unknown method')
      }
    },
    stream() {
      return () => {}
    },
  }

  const client = new HostClient(transport)
  const policyRes = await client.remoteSharePolicy()
  assert.equal(policyRes?.policy.enabled, false)

  const savedRes = await client.setRemoteSharePolicy({
    enabled: true,
    allowedPeers: ['mac-b'],
    sharedMcpServers: [{ serverId: 'github', allowedTools: [], readOnlyTools: [] }],
    sharedSkills: ['pdf'],
  })
  assert.equal(savedRes?.policy.enabled, true)

  const mcpToolsRes = await client.remoteSharedMcpTools({ computer: '   ', serverId: 'github' })
  assert.deepEqual(mcpToolsRes, { servers: [], tools: [], skippedPeers: [] })

  const skillsRes = await client.remoteSharedSkills({ computer: 'mac-b' })
  assert.deepEqual(skillsRes, { skills: [], skippedPeers: [] })

  const skillReadRes = await client.remoteSharedSkillRead({ computer: 'mac-b', skillId: 'pdf', cache: true })
  assert.equal(skillReadRes?.virtualId, 'pdf@mac-b')

  const auditRes = await client.remoteShareAudit()
  assert.deepEqual(auditRes, { entries: [] })

  assert.deepEqual(calls, [
    { method: 'remoteSharePolicy', body: {}, timeoutMs: 20_000 },
    {
      method: 'setRemoteSharePolicy',
      body: {
        enabled: true,
        allowedPeers: ['mac-b'],
        sharedMcpServers: [{ serverId: 'github', allowedTools: [], readOnlyTools: [] }],
        sharedSkills: ['pdf'],
      },
      timeoutMs: 20_000,
    },
    // Empty `computer` must be omitted so backend `optional_str` never sees "".
    { method: 'remoteSharedMcpTools', body: { serverId: 'github' }, timeoutMs: 60_000 },
    { method: 'remoteSharedSkills', body: { computer: 'mac-b' }, timeoutMs: 60_000 },
    { method: 'remoteSharedSkillRead', body: { computer: 'mac-b', skillId: 'pdf', cache: true }, timeoutMs: 30_000 },
    { method: 'remoteShareAudit', body: {}, timeoutMs: 20_000 },
  ])

  const oldClient = new HostClient({
    async call() {
      throw new HostError(404, 'unknown method')
    },
    stream() {
      return () => {}
    },
  })
  await assert.rejects(
    () => oldClient.remoteSharePolicy(),
    (err: unknown) => isUnknownMethodError(err) && isAuditUnavailableError(err),
  )

  const remoteDeviceClient = new HostClient({
    async call() {
      throw new HostError(403, 'forbidden')
    },
    stream() {
      return () => {}
    },
  })
  await assert.rejects(
    () => remoteDeviceClient.remoteShareAudit(),
    (err: unknown) => isForbiddenError(err) && isAuditUnavailableError(err) && !isUnknownMethodError(err),
  )
})
