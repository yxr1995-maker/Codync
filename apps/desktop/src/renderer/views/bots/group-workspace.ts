import type { Bot, GroupDraft, RemoteWorkspaceAccess } from '../../../shared/models.ts'

export const REMOTE_WORKSPACE_ACCESS_OPTIONS: { id: RemoteWorkspaceAccess; label: string; detail: string }[] = [
  { id: 'off', label: 'Off', detail: 'Remote agents cannot access this workspace folder.' },
  { id: 'readOnly', label: 'Read only', detail: 'Remote agents can list, read, and search files in this folder.' },
  { id: 'readWrite', label: 'Read & write', detail: 'Remote agents can also create, edit, and delete files in this folder.' },
]

export const REMOTE_WORKSPACE_WRITE_WARNING =
  'Read & write lets remote agents in this group modify and delete files inside the selected folder.'

export function initialGroupWorkspace(group: Pick<Bot, 'projects' | 'remoteWorkspaceAccess'>): {
  workspace: string | null
  access: RemoteWorkspaceAccess
} {
  const workspace = group.projects[0] ?? null
  if (!workspace) {
    return { workspace: null, access: 'off' }
  }
  return {
    workspace,
    access: group.remoteWorkspaceAccess ?? 'readOnly',
  }
}

export function nextAccessForPickedWorkspace(current: RemoteWorkspaceAccess): RemoteWorkspaceAccess {
  return current === 'off' ? 'readOnly' : current
}

export function buildGroupWorkspaceDraftFields(
  workspace: string | null,
  access: RemoteWorkspaceAccess,
): Pick<GroupDraft, 'projects' | 'remoteWorkspaceAccess'> {
  if (!workspace) {
    return { projects: [], remoteWorkspaceAccess: 'off' }
  }
  return {
    projects: [workspace],
    remoteWorkspaceAccess: access,
  }
}
