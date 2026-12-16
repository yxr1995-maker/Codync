import { useCallback, useEffect, useMemo, useRef, useState } from 'react'
import { fill } from '@shared/fill'
import type { NetworkView } from '@shared/network'
import {
  beginRemoteShareOp,
  buildSharedMcpServerRows,
  createRemoteShareAsyncChannels,
  formatToolNameList,
  invalidateAllRemoteShareOps,
  isAuditUnavailableError,
  isRemoteShareOpCurrent,
  isRemoteShareTargetMatch,
  listNetworkPeerChoices,
  mergeSkippedPeers,
  parseToolNameListInput,
  setPolicyEnabled,
  shouldExpandRemoteShareConfig,
  toggleAllowedPeer,
  toggleSharedMcpServer,
  toggleSharedSkill,
  updateSharedMcpServerRule,
  validationErrorPhrase,
  type RemoteShareAsyncChannels,
  type RemoteShareAuditEntry,
  type RemoteSharePolicy,
  type RemoteSharedSkillContent,
  type SetRemoteSharePolicyPatch,
  type SharedMcpServerListing,
  type SharedSkillListing,
  type SkippedPeer,
} from '@shared/remote-share'
import { isUnknownMethodError } from '../../client/host-client'
import { Button, CardSection, Disclosure, IconButton, Reveal, RowLabel, SearchField, Spinner, Switch } from '../../components/Controls'
import { ModalHeader, Sheet } from '../../components/Overlay'
import { HStack, Spacer, VStack } from '../../components/Stack'
import { Text } from '../../components/Text'
import { useIntlLocale, useTr } from '../../lib/use-language'
import { trNow } from '../../lib/tr-now.ts'
import type { BotStore } from '../../store/bot-store'
import { SwitchRow } from '../bots/parts'
import { market, type InstalledConnector, type InstalledSkill } from '../marketplace/market-models'
import { errorText } from './parts'

interface DiscoveryState {
  servers: SharedMcpServerListing[]
  skills: SharedSkillListing[]
  skippedPeers: SkippedPeer[]
}

interface PreviewState {
  skill: SharedSkillListing
  loading: boolean
  content: RemoteSharedSkillContent | null
  error: string | null
}

function auditOutcomePhrase(outcome: string): string {
  if (outcome === 'ok') return 'Allowed'
  if (outcome === 'denied') return 'Denied'
  return 'Error'
}

function auditOutcomeBadgeClass(outcome: string): string {
  if (outcome === 'ok') return 'remote-share-badge added'
  if (outcome === 'denied') return 'remote-share-badge attention'
  return 'remote-share-badge danger'
}

/**
 * Cross-machine read-only MCP tool & Skill sharing controls for Settings → Network:
 * - Provider allowlist config (default closed)
 * - On-demand consumer discovery and read-only SKILL.md preview
 * - Local-only redacted audit log
 */
export function RemoteShareCard({
  store,
  view,
  isLocal,
  manageable,
  onAvailabilityChange,
}: {
  store: BotStore
  view: NetworkView
  isLocal: boolean
  manageable: boolean
  onAvailabilityChange?: (visible: boolean) => void
}) {
  const tr = useTr()
  const locale = useIntlLocale()
  const computerId = store.computer.id
  const online = store.connection.kind === 'online'
  const storeClient = store.client
  const client = online ? storeClient : null

  const [policy, setPolicy] = useState<RemoteSharePolicy | null>(null)
  const [unsupported, setUnsupported] = useState(false)
  const [policyLoading, setPolicyLoading] = useState(false)
  const [policySaving, setPolicySaving] = useState(false)
  const [policyLoadError, setPolicyLoadError] = useState<string | null>(null)
  const [policySaveError, setPolicySaveError] = useState<string | null>(null)

  const [connectors, setConnectors] = useState<InstalledConnector[]>([])
  const [skills, setSkills] = useState<InstalledSkill[]>([])
  const [catalogLoaded, setCatalogLoaded] = useState(false)
  const [catalogLoading, setCatalogLoading] = useState(false)
  const [connectorsNotice, setConnectorsNotice] = useState<string | null>(null)
  const [skillsNotice, setSkillsNotice] = useState<string | null>(null)

  const [openFilterServer, setOpenFilterServer] = useState<string | null>(null)
  const [allowedDraft, setAllowedDraft] = useState('')
  const [readOnlyDraft, setReadOnlyDraft] = useState('')
  const [filterError, setFilterError] = useState<string | null>(null)
  const [skillSearch, setSkillSearch] = useState('')

  const [discovery, setDiscovery] = useState<DiscoveryState | null>(null)
  const [discoveryLoading, setDiscoveryLoading] = useState(false)
  const [discoveryError, setDiscoveryError] = useState<string | null>(null)
  const [preview, setPreview] = useState<PreviewState | null>(null)

  const [auditExpanded, setAuditExpanded] = useState(false)
  const [auditEntries, setAuditEntries] = useState<RemoteShareAuditEntry[]>([])
  const [auditLoading, setAuditLoading] = useState(false)
  const [auditHidden, setAuditHidden] = useState(false)
  const [auditError, setAuditError] = useState<string | null>(null)

  const mountedRef = useRef(true)
  const channelsRef = useRef<RemoteShareAsyncChannels>(createRemoteShareAsyncChannels(computerId))
  channelsRef.current.computerId = computerId
  const manageableRef = useRef(manageable)
  manageableRef.current = manageable
  const availabilityRef = useRef(onAvailabilityChange)
  availabilityRef.current = onAvailabilityChange

  useEffect(() => {
    mountedRef.current = true
    return () => {
      mountedRef.current = false
      availabilityRef.current?.(false)
    }
  }, [])

  // Immediately invalidate cached state and all async channels when switching computers or transports.
  useEffect(() => {
    invalidateAllRemoteShareOps(channelsRef.current, computerId)

    setPolicy(null)
    setUnsupported(false)
    setPolicyLoading(false)
    setPolicySaving(false)
    setPolicyLoadError(null)
    setPolicySaveError(null)

    setConnectors([])
    setSkills([])
    setCatalogLoaded(false)
    setCatalogLoading(false)
    setConnectorsNotice(null)
    setSkillsNotice(null)

    setOpenFilterServer(null)
    setAllowedDraft('')
    setReadOnlyDraft('')
    setFilterError(null)
    setSkillSearch('')

    setDiscovery(null)
    setDiscoveryLoading(false)
    setDiscoveryError(null)
    setPreview(null)

    setAuditExpanded(false)
    setAuditEntries([])
    setAuditLoading(false)
    setAuditHidden(false)
    setAuditError(null)
  }, [computerId, storeClient])

  // When host becomes offline or version-mismatched, invalidate all in-flight RPCs, clear busy flags, and close preview.
  useEffect(() => {
    if (manageable) return
    invalidateAllRemoteShareOps(channelsRef.current)
    setPolicyLoading(false)
    setPolicySaving(false)
    setCatalogLoading(false)
    setDiscoveryLoading(false)
    setAuditLoading(false)
    setPreview(null)
  }, [manageable])

  useEffect(() => {
    channelsRef.current.auditSeq += 1
    setAuditExpanded(false)
    setAuditEntries([])
    setAuditLoading(false)
    setAuditHidden(false)
    setAuditError(null)
  }, [isLocal])

  const loadPolicy = useCallback(async () => {
    if (!client || !manageable) return
    const token = beginRemoteShareOp(channelsRef.current, 'policyLoadSeq')
    const saveSeqAtStart = channelsRef.current.policySaveSeq
    setPolicyLoading(true)
    setPolicyLoadError(null)
    try {
      const res = await client.remoteSharePolicy()
      if (!mountedRef.current || !isRemoteShareOpCurrent(channelsRef.current, 'policyLoadSeq', token, manageableRef.current)) return
      if (!res) {
        setPolicyLoadError(trNow('Unexpected response from host.'))
        return
      }
      setUnsupported(false)
      if (channelsRef.current.policySaveSeq === saveSeqAtStart) {
        setPolicy(res.policy)
      }
    } catch (err: unknown) {
      if (!mountedRef.current || !isRemoteShareOpCurrent(channelsRef.current, 'policyLoadSeq', token, manageableRef.current)) return
      if (isUnknownMethodError(err)) {
        setUnsupported(true)
        setPolicy(null)
        setPolicyLoadError(null)
      } else {
        setPolicyLoadError(errorText(err))
      }
    } finally {
      if (
        mountedRef.current &&
        isRemoteShareTargetMatch(token.computerId, channelsRef.current.computerId, token.seq, channelsRef.current.policyLoadSeq)
      ) {
        setPolicyLoading(false)
      }
    }
  }, [client, manageable, computerId])

  useEffect(() => {
    if (!client || !manageable || unsupported) return
    void loadPolicy()
  }, [client, manageable, unsupported, loadPolicy])

  const loadCatalog = useCallback(async () => {
    if (!client || !online || !manageable) return
    const token = beginRemoteShareOp(channelsRef.current, 'catalogSeq')
    setCatalogLoading(true)
    setConnectorsNotice(null)
    setSkillsNotice(null)
    const [connectorsRes, skillsRes] = await Promise.allSettled([
      market.connectors(client),
      market.skills(client),
    ])
    if (!mountedRef.current || !isRemoteShareOpCurrent(channelsRef.current, 'catalogSeq', token, manageableRef.current)) {
      if (
        mountedRef.current &&
        isRemoteShareTargetMatch(token.computerId, channelsRef.current.computerId, token.seq, channelsRef.current.catalogSeq)
      ) {
        setCatalogLoading(false)
      }
      return
    }
    if (connectorsRes.status === 'fulfilled') {
      setConnectors(connectorsRes.value)
    } else {
      setConnectorsNotice(errorText(connectorsRes.reason))
    }
    if (skillsRes.status === 'fulfilled') {
      setSkills(skillsRes.value)
    } else {
      setSkillsNotice(errorText(skillsRes.reason))
    }
    setCatalogLoaded(true)
    setCatalogLoading(false)
  }, [client, online, manageable])

  const expandedConfig = policy ? shouldExpandRemoteShareConfig(policy) : false

  // Only query local connectors/skills when sharing is enabled or rules exist (avoids unlocking vault while disabled).
  useEffect(() => {
    if (!expandedConfig || catalogLoaded || catalogLoading || !client || !manageable) return
    void loadCatalog()
  }, [expandedConfig, catalogLoaded, catalogLoading, client, manageable, loadCatalog])

  const applyPolicyPatch = useCallback(async (patch: SetRemoteSharePolicyPatch) => {
    if (policySaving || !client || !manageable || !manageableRef.current) return
    const token = beginRemoteShareOp(channelsRef.current, 'policySaveSeq')
    setPolicySaving(true)
    setPolicySaveError(null)
    try {
      const res = await client.setRemoteSharePolicy(patch)
      if (!mountedRef.current || !isRemoteShareOpCurrent(channelsRef.current, 'policySaveSeq', token, manageableRef.current)) return
      if (!res) {
        setPolicySaveError(trNow('Unexpected response from host.'))
        return
      }
      setPolicy(res.policy)
    } catch (err: unknown) {
      if (!mountedRef.current || !isRemoteShareOpCurrent(channelsRef.current, 'policySaveSeq', token, manageableRef.current)) return
      if (isUnknownMethodError(err)) {
        setUnsupported(true)
        setPolicy(null)
        setPolicySaveError(null)
      } else {
        setPolicySaveError(errorText(err))
      }
    } finally {
      if (
        mountedRef.current &&
        isRemoteShareTargetMatch(token.computerId, channelsRef.current.computerId, token.seq, channelsRef.current.policySaveSeq)
      ) {
        setPolicySaving(false)
      }
    }
  }, [policySaving, client, manageable])

  const handleToggleEnabled = (enabled: boolean) => {
    if (!policy) return
    const next = setPolicyEnabled(policy, enabled)
    void applyPolicyPatch({ enabled: next.enabled })
  }

  const handleTogglePeer = (peerId: string) => {
    if (!policy) return
    const result = toggleAllowedPeer(policy, peerId)
    if (!result.ok) {
      setPolicySaveError(tr(validationErrorPhrase(result.code)))
      return
    }
    void applyPolicyPatch({ allowedPeers: result.value.allowedPeers })
  }

  const handleAllowAllPeers = () => {
    if (!policy) return
    void applyPolicyPatch({ allowedPeers: [] })
  }

  const handleToggleServer = (serverId: string) => {
    if (!policy) return
    const result = toggleSharedMcpServer(policy, serverId)
    if (!result.ok) {
      setPolicySaveError(tr(validationErrorPhrase(result.code)))
      return
    }
    if (openFilterServer === serverId && !result.value.sharedMcpServers.some((rule) => rule.serverId === serverId)) {
      setOpenFilterServer(null)
      setFilterError(null)
    }
    void applyPolicyPatch({ sharedMcpServers: result.value.sharedMcpServers })
  }

  const toggleFilterEditor = (serverId: string) => {
    if (!policy) return
    if (openFilterServer === serverId) {
      setOpenFilterServer(null)
      setFilterError(null)
      return
    }
    const rule = policy.sharedMcpServers.find((entry) => entry.serverId === serverId)
    if (!rule) return
    setOpenFilterServer(serverId)
    setAllowedDraft(formatToolNameList(rule.allowedTools))
    setReadOnlyDraft(formatToolNameList(rule.readOnlyTools))
    setFilterError(null)
  }

  const handleApplyServerFilter = (serverId: string) => {
    if (!policy) return
    const allowedParsed = parseToolNameListInput(allowedDraft)
    if (!allowedParsed.ok) {
      setFilterError(tr(validationErrorPhrase(allowedParsed.code)))
      return
    }
    const readOnlyParsed = parseToolNameListInput(readOnlyDraft)
    if (!readOnlyParsed.ok) {
      setFilterError(tr(validationErrorPhrase(readOnlyParsed.code)))
      return
    }
    const updated = updateSharedMcpServerRule(policy, serverId, {
      allowedTools: allowedParsed.value,
      readOnlyTools: readOnlyParsed.value,
    })
    if (!updated.ok) {
      setFilterError(tr(validationErrorPhrase(updated.code)))
      return
    }
    setFilterError(null)
    setAllowedDraft(formatToolNameList(allowedParsed.value))
    setReadOnlyDraft(formatToolNameList(readOnlyParsed.value))
    void applyPolicyPatch({ sharedMcpServers: updated.value.sharedMcpServers })
  }

  const handleToggleSkill = (skillId: string) => {
    if (!policy) return
    const result = toggleSharedSkill(policy, skillId)
    if (!result.ok) {
      setPolicySaveError(tr(validationErrorPhrase(result.code)))
      return
    }
    void applyPolicyPatch({ sharedSkills: result.value.sharedSkills })
  }

  const handleDiscover = async () => {
    if (discoveryLoading || !client || !manageable || !manageableRef.current) return
    const token = beginRemoteShareOp(channelsRef.current, 'browseSeq')
    setDiscoveryLoading(true)
    setDiscoveryError(null)
    const [mcpResult, skillsResult] = await Promise.allSettled([
      client.remoteSharedMcpTools(),
      client.remoteSharedSkills(),
    ])
    if (!mountedRef.current || !isRemoteShareOpCurrent(channelsRef.current, 'browseSeq', token, manageableRef.current)) {
      if (
        mountedRef.current &&
        isRemoteShareTargetMatch(token.computerId, channelsRef.current.computerId, token.seq, channelsRef.current.browseSeq)
      ) {
        setDiscoveryLoading(false)
      }
      return
    }

    if (
      mcpResult.status === 'rejected' &&
      skillsResult.status === 'rejected' &&
      isUnknownMethodError(mcpResult.reason) &&
      isUnknownMethodError(skillsResult.reason)
    ) {
      setUnsupported(true)
      setDiscoveryLoading(false)
      return
    }

    const errors: string[] = []
    let servers: SharedMcpServerListing[] = []
    let remoteSkills: SharedSkillListing[] = []
    const skippedLists: SkippedPeer[][] = []

    if (mcpResult.status === 'fulfilled') {
      if (mcpResult.value) {
        servers = mcpResult.value.servers
        skippedLists.push(mcpResult.value.skippedPeers)
      } else {
        errors.push(trNow('Unexpected response from host.'))
      }
    } else if (!isUnknownMethodError(mcpResult.reason)) {
      errors.push(errorText(mcpResult.reason))
    }

    if (skillsResult.status === 'fulfilled') {
      if (skillsResult.value) {
        remoteSkills = skillsResult.value.skills
        skippedLists.push(skillsResult.value.skippedPeers)
      } else {
        errors.push(trNow('Unexpected response from host.'))
      }
    } else if (!isUnknownMethodError(skillsResult.reason)) {
      errors.push(errorText(skillsResult.reason))
    }

    setDiscovery({
      servers,
      skills: remoteSkills,
      skippedPeers: mergeSkippedPeers(...skippedLists),
    })
    setDiscoveryError(errors.length > 0 ? errors.join(' · ') : null)
    setDiscoveryLoading(false)
  }

  const handlePreviewSkill = async (skill: SharedSkillListing) => {
    if (!client || !manageable || !manageableRef.current) return
    const token = beginRemoteShareOp(channelsRef.current, 'previewSeq')
    setPreview({ skill, loading: true, content: null, error: null })
    try {
      const content = await client.remoteSharedSkillRead({
        computer: skill.computer,
        skillId: skill.id,
        cache: true,
      })
      if (!mountedRef.current || !isRemoteShareOpCurrent(channelsRef.current, 'previewSeq', token, manageableRef.current)) return
      if (!content) {
        setPreview({ skill, loading: false, content: null, error: trNow('Unexpected response from host.') })
        return
      }
      setPreview({ skill, loading: false, content, error: null })
    } catch (err: unknown) {
      if (!mountedRef.current || !isRemoteShareOpCurrent(channelsRef.current, 'previewSeq', token, manageableRef.current)) return
      setPreview({ skill, loading: false, content: null, error: errorText(err) })
    }
  }

  const closePreview = () => {
    channelsRef.current.previewSeq += 1
    setPreview(null)
  }

  const loadAudit = useCallback(async () => {
    if (!isLocal || auditHidden || !client || !manageable) return
    const token = beginRemoteShareOp(channelsRef.current, 'auditSeq')
    setAuditLoading(true)
    setAuditError(null)
    try {
      const res = await client.remoteShareAudit()
      if (!mountedRef.current || !isRemoteShareOpCurrent(channelsRef.current, 'auditSeq', token, manageableRef.current)) return
      if (!res) {
        setAuditError(trNow('Unexpected response from host.'))
        return
      }
      setAuditEntries([...res.entries].reverse())
    } catch (err: unknown) {
      if (!mountedRef.current || !isRemoteShareOpCurrent(channelsRef.current, 'auditSeq', token, manageableRef.current)) return
      if (isAuditUnavailableError(err)) {
        setAuditHidden(true)
        setAuditExpanded(false)
        setAuditError(null)
      } else {
        setAuditError(errorText(err))
      }
    } finally {
      if (
        mountedRef.current &&
        isRemoteShareTargetMatch(token.computerId, channelsRef.current.computerId, token.seq, channelsRef.current.auditSeq)
      ) {
        setAuditLoading(false)
      }
    }
  }, [isLocal, auditHidden, client, manageable])

  const handleToggleAudit = () => {
    const next = !auditExpanded
    setAuditExpanded(next)
    if (next) {
      void loadAudit()
    }
  }

  const peerChoices = useMemo(
    () => (policy ? listNetworkPeerChoices(view.networks, policy.allowedPeers) : []),
    [view.networks, policy],
  )

  const serverRows = useMemo(
    () => (policy ? buildSharedMcpServerRows(connectors, policy.sharedMcpServers) : []),
    [connectors, policy],
  )

  const skillRows = useMemo(() => {
    if (!policy) return []
    const selectedSet = new Set(policy.sharedSkills)
    const seen = new Set<string>()
    const all: Array<{
      id: string
      name: string
      description: string
      installed: boolean
      selected: boolean
    }> = []

    for (const skill of skills) {
      seen.add(skill.id)
      all.push({
        id: skill.id,
        name: skill.name,
        description: skill.description,
        installed: true,
        selected: selectedSet.has(skill.id),
      })
    }
    for (const savedId of policy.sharedSkills) {
      if (seen.has(savedId)) continue
      all.push({
        id: savedId,
        name: savedId,
        description: '',
        installed: false,
        selected: true,
      })
    }

    const query = skillSearch.trim().toLowerCase()
    if (!query) return all
    return all.filter(
      (item) =>
        item.id.toLowerCase().includes(query) ||
        item.name.toLowerCase().includes(query) ||
        item.description.toLowerCase().includes(query),
    )
  }, [skills, policy, skillSearch])

  const cardVisible = !unsupported && (policy !== null || policyLoadError !== null)

  useEffect(() => {
    availabilityRef.current?.(cardVisible)
  }, [cardVisible])

  if (unsupported) return null

  if (!policy) {
    if (!policyLoadError) return null
    return (
      <CardSection title="Cross-machine sharing">
        <HStack gap={10} className="settings-row">
          <VStack grow className="settings-stack">
            <Text tone="text">{tr('Failed to load sharing policy.')}</Text>
            <Text size="caption" tone="danger">{policyLoadError}</Text>
          </VStack>
          <Button kind="secondary" disabled={policyLoading || !manageable} onClick={() => void loadPolicy()}>
            Retry
          </Button>
        </HStack>
      </CardSection>
    )
  }

  const previewContent = preview?.content ?? null
  const previewTitle = previewContent?.name ?? preview?.skill.name ?? tr('Shared skill')
  const previewSubtitle = previewContent?.virtualId ?? preview?.skill.virtualId

  return (
    <>
      <CardSection title="Cross-machine sharing">
        <VStack gap={8} className="remote-share-block">
          <SwitchRow
            title="Cross-machine read-only sharing"
            detail="Shares only explicitly selected read-only MCP tools and skills. Write or destructive tools are always blocked, and credentials are never shared."
            on={policy.enabled}
            disabled={policySaving || !manageable}
            onChange={handleToggleEnabled}
          />
          {policySaving ? (
            <HStack gap={6}>
              <Spinner size={12} />
              <Text size="caption" tone="secondary">{tr('Saving…')}</Text>
            </HStack>
          ) : null}
          {policySaveError ? <Text size="caption" tone="danger">{policySaveError}</Text> : null}
        </VStack>

        {expandedConfig ? (
          <VStack gap={10} className="remote-share-block settings-appear">
            <HStack gap={8} className="settings-row">
              <RowLabel
                label="Allowed computers"
                detail={
                  policy.allowedPeers.length === 0
                    ? 'All paired computers in your networks can access shared read-only items.'
                    : 'Only checked computers can access shared read-only items.'
                }
                grow
              />
              <Text size="caption" tone="secondary" tabular>
                {policy.allowedPeers.length === 0
                  ? tr('All paired computers')
                  : fill(tr('{count} selected'), { count: String(policy.allowedPeers.length) })}
              </Text>
              {policy.allowedPeers.length > 0 ? (
                <Button kind="secondary" disabled={policySaving || !manageable} onClick={handleAllowAllPeers}>
                  Allow all
                </Button>
              ) : null}
            </HStack>
            {peerChoices.length === 0 ? (
              <Text size="caption" tone="secondary">{tr('No other computers in your networks yet.')}</Text>
            ) : (
              <div className="remote-share-list">
                {peerChoices.map((choice) => (
                  <div key={choice.id} className="remote-share-item">
                    <Switch
                      on={choice.selected}
                      disabled={policySaving || !manageable}
                      onChange={() => handleTogglePeer(choice.id)}
                    >
                      <HStack as="span" gap={8} grow shrink>
                        <span className={`network-dot${choice.online ? ' online' : ''}`} aria-hidden />
                        <VStack as="span" gap={1} grow shrink>
                          <Text as="span" truncate>{choice.id}</Text>
                          <Text as="span" size="caption" tone="secondary" truncate>
                            {choice.configuredOnly
                              ? tr('Saved rule')
                              : `${choice.networkName ? `${choice.networkName} · ` : ''}${tr(choice.online ? 'Online' : 'Away')}`}
                          </Text>
                        </VStack>
                      </HStack>
                    </Switch>
                  </div>
                ))}
              </div>
            )}
          </VStack>
        ) : null}

        {expandedConfig ? (
          <VStack gap={10} className="remote-share-block settings-appear">
            <HStack gap={8} className="settings-row">
              <RowLabel
                label="Shared MCP servers"
                detail="Only read-only tools are exposed. Leave tool filters blank to allow tools marked read-only."
                grow
              />
              {catalogLoading ? (
                <Spinner size={12} />
              ) : (
                <IconButton
                  title="Refresh"
                  icon="arrow.clockwise"
                  size={24}
                  disabled={catalogLoading || !manageable}
                  onClick={() => void loadCatalog()}
                />
              )}
            </HStack>
            {connectorsNotice ? <Text size="caption" tone="attention">{connectorsNotice}</Text> : null}
            {serverRows.length === 0 ? (
              <Text size="caption" tone="secondary">{tr('No MCP connectors installed yet.')}</Text>
            ) : (
              <div className="remote-share-list">
                {serverRows.map((row) => {
                  const filterOpen = Boolean(row.rule) && openFilterServer === row.serverId
                  return (
                    <VStack key={row.serverId} gap={8} className="remote-share-item">
                      <HStack gap={8}>
                        <VStack grow className="settings-stack">
                          <HStack gap={6}>
                            <Text truncate>{row.name}</Text>
                            {!row.installed ? (
                              <Text size="caption" tone="attention" className="remote-share-badge attention">
                                {tr('Not installed')}
                              </Text>
                            ) : null}
                            {row.signedOut ? (
                              <Text size="caption" tone="attention" className="remote-share-badge attention">
                                {tr('Signed out')}
                              </Text>
                            ) : null}
                          </HStack>
                          <Text size="caption" tone="secondary" mono truncate>{row.detail}</Text>
                        </VStack>
                        {row.rule ? (
                          <IconButton
                            title="Configure tool filter"
                            icon="slider.horizontal.3"
                            size={24}
                            selected={filterOpen}
                            disabled={policySaving || !manageable}
                            onClick={() => toggleFilterEditor(row.serverId)}
                          />
                        ) : null}
                        <Switch
                          className="remote-share-switch-auto"
                          label={row.name}
                          on={Boolean(row.rule)}
                          disabled={policySaving || !manageable}
                          onChange={() => handleToggleServer(row.serverId)}
                        />
                      </HStack>
                      <Reveal show={filterOpen}>
                        <VStack gap={8} className="remote-share-filter-panel">
                          <VStack gap={4}>
                            <Text size="caption" tone="secondary">{tr('Allowed tools (optional)')}</Text>
                            <input
                              className="remote-share-filter-input"
                              value={allowedDraft}
                              aria-label={tr('Allowed tools (optional)')}
                              placeholder={tr('Comma-separated tool names; blank allows all read-only')}
                              spellCheck={false}
                              disabled={policySaving || !manageable}
                              onChange={(e) => setAllowedDraft(e.target.value)}
                            />
                          </VStack>
                          <VStack gap={4}>
                            <Text size="caption" tone="secondary">{tr('Additional read-only tools (optional)')}</Text>
                            <input
                              className="remote-share-filter-input"
                              value={readOnlyDraft}
                              aria-label={tr('Additional read-only tools (optional)')}
                              placeholder={tr('Tools without readOnlyHint to treat as read-only')}
                              spellCheck={false}
                              disabled={policySaving || !manageable}
                              onChange={(e) => setReadOnlyDraft(e.target.value)}
                            />
                          </VStack>
                          <Text size="caption" tone="tertiary">
                            {tr('High-risk write or execution tool names are always blocked by the host.')}
                          </Text>
                          <HStack gap={8}>
                            {filterError ? <Text size="caption" tone="danger" grow>{filterError}</Text> : <Spacer />}
                            <Button
                              kind="secondary"
                              disabled={policySaving || !manageable}
                              onClick={() => handleApplyServerFilter(row.serverId)}
                            >
                              Apply
                            </Button>
                          </HStack>
                        </VStack>
                      </Reveal>
                    </VStack>
                  )
                })}
              </div>
            )}
          </VStack>
        ) : null}

        {expandedConfig ? (
          <VStack gap={10} className="remote-share-block settings-appear">
            <HStack gap={8} className="settings-row">
              <RowLabel
                label="Shared skills"
                detail="Selected skills are shared read-only as SKILL.md without modifying local skills on peers."
                grow
              />
              <Text size="caption" tone="secondary" tabular>
                {fill(tr('{count} selected'), { count: String(policy.sharedSkills.length) })}
              </Text>
            </HStack>
            {skillsNotice ? <Text size="caption" tone="attention">{skillsNotice}</Text> : null}
            <SearchField value={skillSearch} onChange={setSkillSearch} prompt="Search skills" />
            {skillRows.length === 0 ? (
              <Text size="caption" tone="secondary">
                {tr(skills.length === 0 && policy.sharedSkills.length === 0 ? 'No skills installed yet.' : 'No matching skills.')}
              </Text>
            ) : (
              <div className="remote-share-list">
                {skillRows.map((item) => (
                  <div key={item.id} className="remote-share-item">
                    <Switch
                      on={item.selected}
                      disabled={policySaving || !manageable}
                      onChange={() => handleToggleSkill(item.id)}
                    >
                      <VStack as="span" gap={2} grow shrink>
                        <HStack as="span" gap={6}>
                          <Text as="span" truncate>{item.name}</Text>
                          {!item.installed ? (
                            <Text as="span" size="caption" tone="attention" className="remote-share-badge attention">
                              {tr('Not installed')}
                            </Text>
                          ) : null}
                        </HStack>
                        <Text as="span" size="caption" tone="secondary" truncate>
                          {item.description ? `${item.id} · ${item.description}` : item.id}
                        </Text>
                      </VStack>
                    </Switch>
                  </div>
                ))}
              </div>
            )}
          </VStack>
        ) : null}

        <VStack gap={10} className="remote-share-block">
          <HStack gap={8} className="settings-row">
            <RowLabel
              label="Shared by other computers"
              detail="Browse read-only MCP tools and skills shared by paired online computers."
              grow
            />
            <Button kind="secondary" disabled={discoveryLoading || !manageable} onClick={() => void handleDiscover()}>
              {discoveryLoading ? (
                <>
                  <Spinner size={12} />
                  <span>{tr('Loading')}</span>
                </>
              ) : (
                discovery ? 'Refresh' : 'Discover'
              )}
            </Button>
          </HStack>

          {discoveryError ? <Text size="caption" tone="danger">{discoveryError}</Text> : null}

          {discovery ? (
            <VStack gap={10} className="settings-appear">
              {discovery.skippedPeers.length > 0 ? (
                <VStack gap={4} className="remote-share-notice">
                  <Text size="caption" tone="attention">
                    {fill(tr('Skipped offline or unshared computers: {peers}'), {
                      peers: discovery.skippedPeers.map((peer) => peer.computer).join(', '),
                    })}
                  </Text>
                  {discovery.skippedPeers.map((peer) => (
                    <Text key={peer.computer} size="caption" tone="secondary" truncate>
                      {`${peer.computer}: ${peer.error}`}
                    </Text>
                  ))}
                </VStack>
              ) : null}

              {discovery.servers.length === 0 && discovery.skills.length === 0 ? (
                <Text size="caption" tone="secondary">
                  {tr('No shared MCP tools or skills found on online paired computers.')}
                </Text>
              ) : null}

              {discovery.servers.length > 0 ? (
                <VStack gap={6}>
                  <Text size="caption" weight="medium" tone="secondary">{tr('Remote MCP tools')}</Text>
                  <div className="remote-share-list">
                    {discovery.servers.map((srv) => (
                      <VStack key={srv.virtualName} gap={6} className="remote-share-item">
                        <HStack gap={6}>
                          <Text weight="medium" truncate>{srv.name || srv.serverId}</Text>
                          <Text size="caption" tone="secondary" mono truncate>{srv.virtualName}</Text>
                          <Spacer />
                          <Text size="caption" tone="secondary">{srv.computer}</Text>
                        </HStack>
                        {srv.tools.length === 0 ? (
                          <Text size="caption" tone="tertiary">{tr('No read-only tools exposed.')}</Text>
                        ) : (
                          srv.tools.map((tool) => (
                            <HStack key={tool.virtualToolName} gap={6}>
                              <VStack grow className="settings-stack">
                                <HStack gap={6}>
                                  <Text size="callout" truncate>{tool.name}</Text>
                                  <Text size="caption" tone="added" className="remote-share-badge added">
                                    {tr('Read-only')}
                                  </Text>
                                </HStack>
                                <Text size="caption" tone="secondary" mono truncate>{tool.virtualToolName}</Text>
                                {tool.description ? (
                                  <Text size="caption" tone="tertiary" lines={2}>{tool.description}</Text>
                                ) : null}
                              </VStack>
                              <IconButton
                                title="Copy virtual tool name"
                                icon="doc.on.doc"
                                size={22}
                                onClick={() => window.codync.app.copy(tool.virtualToolName)}
                              />
                            </HStack>
                          ))
                        )}
                      </VStack>
                    ))}
                  </div>
                </VStack>
              ) : null}

              {discovery.skills.length > 0 ? (
                <VStack gap={6}>
                  <Text size="caption" weight="medium" tone="secondary">{tr('Remote skills')}</Text>
                  <div className="remote-share-list">
                    {discovery.skills.map((skill) => (
                      <HStack key={skill.virtualId} gap={8} className="remote-share-item">
                        <VStack grow className="settings-stack">
                          <HStack gap={6} wrap>
                            <Text truncate>{skill.name}</Text>
                            <Text size="caption" tone="added" className="remote-share-badge added">
                              {tr('Read-only')}
                            </Text>
                            {skill.localCollision ? (
                              <Text size="caption" tone="attention" className="remote-share-badge attention">
                                {tr('Same-name local skill exists (will not overwrite)')}
                              </Text>
                            ) : null}
                          </HStack>
                          <Text size="caption" tone="secondary" mono truncate>{skill.virtualId}</Text>
                          {skill.description ? (
                            <Text size="caption" tone="tertiary" lines={2}>{skill.description}</Text>
                          ) : null}
                        </VStack>
                        <Button kind="secondary" disabled={!manageable} onClick={() => void handlePreviewSkill(skill)}>
                          Preview
                        </Button>
                      </HStack>
                    ))}
                  </div>
                </VStack>
              ) : null}
            </VStack>
          ) : null}
        </VStack>

        {isLocal && !auditHidden ? (
          <Disclosure
            expanded={auditExpanded}
            onToggle={handleToggleAudit}
            label={<Text tone="text">{tr('Access audit log')}</Text>}
            accessory={
              auditEntries.length > 0 ? (
                <Text size="caption" tone="secondary" tabular>
                  {fill(tr('{count} entries'), { count: String(auditEntries.length) })}
                </Text>
              ) : undefined
            }
          >
            <HStack gap={8} className="settings-row">
              <Text size="caption" tone="secondary" grow>
                {tr('Recent inbound cross-machine read-only requests on this computer.')}
              </Text>
              {auditLoading ? (
                <Spinner size={12} />
              ) : (
                <IconButton
                  title="Refresh"
                  icon="arrow.clockwise"
                  size={22}
                  disabled={!manageable}
                  onClick={() => void loadAudit()}
                />
              )}
            </HStack>
            {auditError ? <Text size="caption" tone="danger">{auditError}</Text> : null}
            {!auditLoading && !auditError && auditEntries.length === 0 ? (
              <Text size="caption" tone="secondary">{tr('No remote access recorded yet.')}</Text>
            ) : null}
            {auditEntries.length > 0 ? (
              <div className="remote-share-audit-list">
                {auditEntries.map((entry, idx) => {
                  const target = [entry.serverId, entry.toolName, entry.skillId].filter(Boolean).join(' · ')
                  const when = new Date(entry.atMs).toLocaleString(locale, {
                    month: 'short',
                    day: 'numeric',
                    hour: '2-digit',
                    minute: '2-digit',
                    second: '2-digit',
                  })
                  return (
                    <VStack key={`${entry.atMs}-${entry.peerId}-${entry.op}-${idx}`} gap={3} className="remote-share-audit-row">
                      <HStack gap={6}>
                        <Text size="caption" weight="medium" truncate>
                          {`${entry.peerName} (${entry.peerId}) · ${entry.callerAgent}`}
                        </Text>
                        <Spacer />
                        <Text size="caption" tone="tertiary" tabular>{when}</Text>
                      </HStack>
                      <HStack gap={6} wrap>
                        <Text size="caption" mono>{entry.op}</Text>
                        {target ? <Text size="caption" tone="secondary" mono truncate>{target}</Text> : null}
                        <Spacer />
                        <Text size="caption" className={auditOutcomeBadgeClass(entry.outcome)}>
                          {entry.errorCode
                            ? `${tr(auditOutcomePhrase(entry.outcome))} (${entry.errorCode})`
                            : tr(auditOutcomePhrase(entry.outcome))}
                        </Text>
                        <Text size="caption" tone="tertiary" tabular>{`${entry.durationMs} ms`}</Text>
                        {entry.redacted ? (
                          <Text size="caption" tone="attention" className="remote-share-badge attention">
                            {tr('Redacted')}
                          </Text>
                        ) : null}
                      </HStack>
                    </VStack>
                  )
                })}
              </div>
            ) : null}
          </Disclosure>
        ) : null}
      </CardSection>

      <Sheet open={preview !== null} onClose={closePreview}>
        {preview ? (
          <VStack className="remote-share-preview-sheet">
            <ModalHeader
              icon="book.pages"
              title={previewTitle}
              subtitle={previewSubtitle}
              trailing={
                previewContent ? (
                  <IconButton
                    title="Copy"
                    icon="doc.on.doc"
                    onClick={() => window.codync.app.copy(previewContent.markdown)}
                  />
                ) : null
              }
            />
            <VStack gap={10} className="remote-share-preview-body">
              {preview.loading ? (
                <HStack gap={8}>
                  <Spinner size={14} />
                  <Text size="callout" tone="secondary">{tr('Loading shared skill…')}</Text>
                </HStack>
              ) : preview.error ? (
                <Text size="callout" tone="danger">{preview.error}</Text>
              ) : previewContent ? (
                <>
                  <HStack gap={6} wrap>
                    <Text size="caption" tone="added" className="remote-share-badge added">
                      {tr('Read-only')}
                    </Text>
                    {previewContent.cached ? (
                      <Text size="caption" tone="secondary" className="remote-share-badge">
                        {tr('Cached')}
                      </Text>
                    ) : null}
                    {previewContent.redacted ? (
                      <Text size="caption" tone="attention" className="remote-share-badge attention">
                        {tr('Redacted')}
                      </Text>
                    ) : null}
                    {previewContent.localCollision ? (
                      <Text size="caption" tone="attention" className="remote-share-badge attention">
                        {tr('Local collision')}
                      </Text>
                    ) : null}
                  </HStack>
                  <Text size="caption" tone="secondary" mono truncate>
                    {`${previewContent.computer} · ${previewContent.source || 'skill'} · ${previewContent.sizeBytes} B · ${previewContent.sha256.slice(0, 12)}`}
                  </Text>
                  {previewContent.redacted ? (
                    <Text size="caption" tone="attention">
                      {tr('Sensitive tokens or host paths were redacted before display.')}
                    </Text>
                  ) : null}
                  {previewContent.localCollision ? (
                    <Text size="caption" tone="attention">
                      {tr('A local skill with this ID already exists. Reading remotely never modifies or overwrites it.')}
                    </Text>
                  ) : null}
                  <pre className="remote-share-skill-pre selectable">{previewContent.markdown}</pre>
                  <HStack gap={8} justify="end">
                    <Button
                      kind="secondary"
                      onClick={() => window.codync.app.copy(previewContent.markdown)}
                    >
                      Copy
                    </Button>
                    <Button onClick={closePreview}>Close</Button>
                  </HStack>
                </>
              ) : null}
            </VStack>
          </VStack>
        ) : null}
      </Sheet>
    </>
  )
}
