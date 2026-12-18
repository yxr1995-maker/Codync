import type { Bot, RemoteWorkspaceAccess } from '../../../shared/models.ts'
import { initialGroupWorkspace } from './group-workspace.ts'

export interface GroupEditorSnapshot {
  id: string
  name: string
  description: string
  members: string[]
  workspace: string | null
  remoteWorkspaceAccess: RemoteWorkspaceAccess
}

export interface GroupEditorDraftState {
  baseline: GroupEditorSnapshot
  draft: GroupEditorSnapshot
}

function sameMembers(a: readonly string[], b: readonly string[]): boolean {
  return a.length === b.length && a.every((item, index) => item === b[index])
}

function sameSnapshot(a: GroupEditorSnapshot, b: GroupEditorSnapshot): boolean {
  return (
    a.id === b.id &&
    a.name === b.name &&
    a.description === b.description &&
    a.workspace === b.workspace &&
    a.remoteWorkspaceAccess === b.remoteWorkspaceAccess &&
    sameMembers(a.members, b.members)
  )
}

/** Captures the editable fields of a group bot in a comparable form. */
export function snapshotGroupEditor(
  group: Pick<Bot, 'id' | 'name' | 'description' | 'members' | 'projects' | 'remoteWorkspaceAccess'>,
): GroupEditorSnapshot {
  const ws = initialGroupWorkspace(group)
  return {
    id: group.id,
    name: group.name,
    description: group.description,
    members: [...group.members],
    workspace: ws.workspace,
    remoteWorkspaceAccess: ws.access,
  }
}

export function createGroupEditorState(
  group: Pick<Bot, 'id' | 'name' | 'description' | 'members' | 'projects' | 'remoteWorkspaceAccess'>,
): GroupEditorDraftState {
  const snap = snapshotGroupEditor(group)
  return { baseline: snap, draft: { ...snap, members: [...snap.members] } }
}

/**
 * Reconciles external group updates into an open `GroupEditorView` state:
 * - Switching to another group id resets cleanly with zero stale draft leakage.
 * - Clean fields adopt incoming remote updates (`projects`, `remoteWorkspaceAccess`, `members`, `name`, `description`).
 * - Dirty user edits are preserved and never overwritten by incoming updates.
 */
export function syncGroupEditorState(
  state: GroupEditorDraftState,
  nextGroup: Pick<Bot, 'id' | 'name' | 'description' | 'members' | 'projects' | 'remoteWorkspaceAccess'>,
): GroupEditorDraftState {
  if (nextGroup.id !== state.baseline.id) {
    return createGroupEditorState(nextGroup)
  }
  const next = snapshotGroupEditor(nextGroup)
  if (sameSnapshot(state.baseline, next)) {
    return state
  }
  const workspaceClean = state.draft.workspace === state.baseline.workspace
  const nextWorkspace = workspaceClean ? next.workspace : state.draft.workspace
  let nextAccess = state.draft.remoteWorkspaceAccess
  if (workspaceClean) {
    if (next.workspace === null) {
      nextAccess = 'off'
    } else if (state.draft.remoteWorkspaceAccess === state.baseline.remoteWorkspaceAccess) {
      nextAccess = next.remoteWorkspaceAccess
    }
  }
  return {
    baseline: next,
    draft: {
      id: next.id,
      name: state.draft.name === state.baseline.name ? next.name : state.draft.name,
      description: state.draft.description === state.baseline.description ? next.description : state.draft.description,
      members: sameMembers(state.draft.members, state.baseline.members) ? [...next.members] : state.draft.members,
      workspace: nextWorkspace,
      remoteWorkspaceAccess: nextAccess,
    },
  }
}
