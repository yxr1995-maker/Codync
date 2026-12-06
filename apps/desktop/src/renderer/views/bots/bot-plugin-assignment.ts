import type { PluginSummary } from '@shared/models'

export interface PluginAssignment {
  id: string
  name: string
  skills: string[]
  connectors: string[]
}

export interface AssignmentGroup {
  id: string
  label: string
  skills: string[]
}

/** How much of one plugin a bot has on, in the two kinds of item it owns. */
export interface PluginTally {
  skills: number
  skillsOn: number
  connectors: number
  connectorsOn: number
  total: number
  on: number
}

export type PluginSelection = 'on' | 'partial' | 'off'

const strings = (value: readonly string[] | undefined): string[] => [...new Set((value ?? []).filter((id) => typeof id === 'string' && id.length > 0))]

/** Plugin-owned ids, with older hosts' absent arrays read as empty. */
export function pluginAssignment(plugin: PluginSummary): PluginAssignment {
  return {
    id: plugin.id,
    name: plugin.name,
    skills: strings(plugin.includedSkills),
    connectors: strings(plugin.includedConnectors),
  }
}

/** Only a plugin that adds skills or connectors has something to assign to a bot. */
export function assignable(assignment: PluginAssignment): boolean {
  return assignment.skills.length + assignment.connectors.length > 0
}

/** A plugin's state from the bot's current selection: every owned id on, some on, or none. */
export function pluginSelection(assignment: PluginAssignment, selected: readonly string[]): PluginSelection {
  const ids = [...assignment.skills, ...assignment.connectors]
  if (ids.length === 0) return 'off'
  const chosen = new Set(selected)
  const count = ids.filter((id) => chosen.has(id)).length
  return count === ids.length ? 'on' : count === 0 ? 'off' : 'partial'
}

/** How many of a plugin's skills and connectors the bot has on. */
export function pluginTally(assignment: PluginAssignment, selected: readonly string[]): PluginTally {
  const chosen = new Set(selected)
  const skillsOn = assignment.skills.filter((id) => chosen.has(id)).length
  const connectorsOn = assignment.connectors.filter((id) => chosen.has(id)).length
  return {
    skills: assignment.skills.length,
    skillsOn,
    connectors: assignment.connectors.length,
    connectorsOn,
    total: assignment.skills.length + assignment.connectors.length,
    on: skillsOn + connectorsOn,
  }
}

/** Adds one kind of a plugin's ids without touching anything else the user picked itself. */
export function enablePluginAssignment(selected: readonly string[], ids: readonly string[]): string[] {
  return [...new Set([...selected, ...ids])]
}

/** Removes one kind of a plugin's ids; an id shared with another plugin stays on. */
export function disablePluginAssignment(selected: readonly string[], ids: readonly string[], shared: readonly string[]): string[] {
  const keep = new Set(shared)
  const owned = new Set(ids)
  return selected.filter((id) => !owned.has(id) || keep.has(id))
}

/** Skills in plugin groups first, then a group for skills no plugin claims. */
export function skillGroups(skills: readonly { id: string }[], assignments: readonly PluginAssignment[]): AssignmentGroup[] {
  const owner = new Map<string, string>()
  for (const assignment of assignments) for (const id of assignment.skills) if (!owner.has(id)) owner.set(id, assignment.id)
  const grouped = new Map<string, string[]>()
  for (const skill of skills) {
    const id = owner.get(skill.id) ?? ''
    grouped.set(id, [...(grouped.get(id) ?? []), skill.id])
  }
  return [
    ...assignments.filter((assignment) => grouped.has(assignment.id)).map((assignment) => ({ id: assignment.id, label: assignment.name, skills: grouped.get(assignment.id)! })),
    ...(grouped.has('') ? [{ id: '', label: 'Other skills', skills: grouped.get('')! }] : []),
  ]
}

/** Connector rows carry their plugin's name as a light source note when there is one. */
export function connectorSource(id: string, assignments: readonly PluginAssignment[]): string | null {
  return assignments.find((assignment) => [...assignment.skills, ...assignment.connectors].includes(id))?.name ?? null
}

/** The ecosystem a bundle came from, as a short pill; older hosts send nothing. */
export function pluginFormatLabel(format: PluginSummary['pluginFormat']): string | null {
  switch (format) {
    case 'codex':
      return 'Codex'
    case 'claude':
      return 'Claude'
    case 'codync':
      return 'Codync'
    default:
      return null
  }
}
