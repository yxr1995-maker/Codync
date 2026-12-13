import type { Backend } from './models.ts'

export type OAuthOwnershipState = 'localActive' | 'delegated' | 'remoteReceived'

export interface OAuthOwnership {
  state: OAuthOwnershipState
  assignedComputer?: string | null
  assignedComputerId?: string | null
  assignedEndpointId?: string | null
  remoteSlotId?: string | null
  sourceComputer?: string | null
  sourceComputerId?: string | null
  pushedAtMs?: number | null
  reclaimedAtMs?: number | null
}

export interface PeerSyncSummary {
  syncedAtMs: number
  applied: number
  deleted: number
  skipped: number
  error?: string | null
}

export interface ProfileSyncPeer {
  computer: string
  network: string
  endpointId: string
  online: boolean
  lastSync?: PeerSyncSummary | null
}

export interface ApiKeyProfileSyncItem {
  id: string
  kind: 'apiKey'
  agent: string
  label?: string | null
  vars: string[]
  syncMode: 'autoE2e'
  version: number
  updatedAtMs?: number | null
  contentSha256?: string | null
}

export interface OAuthProfileSyncItem {
  id: string
  kind: 'account'
  agent: string
  label?: string | null
  email?: string | null
  signedIn: boolean
  syncMode: 'oneShotOAuthOnly'
  autoSyncAllowed: false
  usableLocally: boolean
  ownership: OAuthOwnership
}

export type ProfileSyncItem = ApiKeyProfileSyncItem | OAuthProfileSyncItem

export interface EnvTombstoneSummary {
  id: string
  agent: string
  version: number
  deletedAtMs?: number | null
}

export interface LoginProfileSyncStatus {
  autoSyncEnv: boolean
  versionClock: number
  lastEnvSyncAtMs?: number | null
  profiles?: ProfileSyncItem[]
  profile?: ProfileSyncItem
  envTombstones?: EnvTombstoneSummary[]
  peers: ProfileSyncPeer[]
}

export interface SyncLoginProfilesEnvPeerResult {
  computer: string
  network: string
  endpointId: string
  ok: boolean
  remoteApplied?: number
  remoteDeleted?: number
  remoteSkipped?: number
  localApplied?: number
  localDeleted?: number
  localSkipped?: number
  error?: string
}

export interface SyncLoginProfilesEnvResult {
  autoSyncEnv: boolean
  versionClock: number
  sentItems: number
  excludedOAuthProfiles: number
  localApplied: number
  localDeleted: number
  localSkipped: number
  peers: SyncLoginProfilesEnvPeerResult[]
  backends?: Backend[]
}

export interface PushOAuthLoginProfileResult {
  pushed: boolean
  profileId: string
  targetComputer: string
  targetComputerId: string
  targetEndpointId: string
  targetSlotId: string
  filesPushed: number
  filesWritten: number
  bytesWritten: number
  signedIn: boolean
  email?: string | null
  ownership: OAuthOwnership
  backends?: Backend[]
}

export interface SetOAuthLoginProfileOwnershipResult {
  profileId: string
  action: 'reclaim' | 'release'
  usableLocally: boolean
  remoteReleased?: boolean
  remoteWarning?: string | null
  ownership: OAuthOwnership
  backends?: Backend[]
}

/** Only API Key profiles are allowed into automatic E2E sync; OAuth (`account`) profiles are strictly excluded. */
export function canAutoSyncProfile(item: Pick<ProfileSyncItem, 'kind'>): boolean {
  return item.kind === 'apiKey'
}

/** Show cross-machine sync UI only when paired peers exist or sync/delegation state is already present. */
export function shouldShowProfileSyncUi(status: LoginProfileSyncStatus | null): boolean {
  if (!status) return false
  if (status.peers.length > 0) return true
  if (status.lastEnvSyncAtMs != null) return true
  const list = status.profiles ?? (status.profile ? [status.profile] : [])
  return list.some((item) => item.kind === 'account' && item.ownership.state !== 'localActive')
}

export interface OAuthBadgeInfo {
  kind: 'local' | 'delegated' | 'borrowed'
  computer: string | null
  tone: 'secondary' | 'attention'
}

/** Derives the localized ownership badge data for an OAuth login profile. */
export function oauthOwnershipBadge(item: Pick<OAuthProfileSyncItem, 'ownership'>): OAuthBadgeInfo {
  if (item.ownership.state === 'delegated') {
    return { kind: 'delegated', computer: item.ownership.assignedComputer ?? null, tone: 'attention' }
  }
  if (item.ownership.state === 'remoteReceived') {
    return { kind: 'borrowed', computer: item.ownership.sourceComputer ?? null, tone: 'secondary' }
  }
  return { kind: 'local', computer: null, tone: 'secondary' }
}

/** Computes permitted actions for an OAuth profile; `showAutoSyncToggle` is unconditionally `false`. */
export function oauthProfileActions(
  item: Pick<OAuthProfileSyncItem, 'signedIn' | 'ownership'>,
  peers: readonly ProfileSyncPeer[],
): {
  showAutoSyncToggle: false
  canPush: boolean
  pushDisabledNoOnlinePeer: boolean
  canReclaim: boolean
  canRelease: boolean
} {
  const hasOnlinePeer = peers.some((peer) => peer.online)
  const state = item.ownership.state
  return {
    showAutoSyncToggle: false,
    canPush: state !== 'delegated' && item.signedIn,
    pushDisabledNoOnlinePeer: !hasOnlinePeer,
    canReclaim: state === 'delegated',
    canRelease: state === 'remoteReceived',
  }
}

/** Target identifier passed to `pushOAuthLoginProfile.computerId` (matches `resolve_profile_sync_peer`). */
export function peerTargetId(peer: Pick<ProfileSyncPeer, 'endpointId' | 'computer' | 'network'>): string {
  const endpoint = peer.endpointId.trim()
  if (endpoint && !endpoint.includes('.') && !endpoint.includes('@')) return endpoint
  return `${peer.computer}.${peer.network}`
}

function errorMessage(error: unknown): string {
  if (error instanceof Error) return error.message
  if (error && typeof error === 'object' && 'message' in error && typeof error.message === 'string') return error.message
  return String(error ?? '')
}

/** Whether `setOAuthLoginProfileOwnership(reclaim)` failed because the assigned peer is unreachable. */
export function isRemoteUnreachableError(error: unknown): boolean {
  return /remote_unreachable|unreachable|is offline/i.test(errorMessage(error))
}

/** Whether `pushOAuthLoginProfile` failed because the destination slot already has a signed-in account. */
export function isSlotOccupiedError(error: unknown): boolean {
  return /slot_occupied|already holds a signed-in account/i.test(errorMessage(error))
}
