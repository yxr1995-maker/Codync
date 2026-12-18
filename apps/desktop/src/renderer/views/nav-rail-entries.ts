/** The window's pages down its leading edge: Codync's own destinations only, never a plugin instance. */
export type NativePage = 'bots' | 'threads' | 'workflows' | 'computers' | 'network' | 'extensions' | 'usage'

export interface RailEntry {
  id: NativePage
  title: string
  icon: string
}

const ENTRIES: readonly RailEntry[] = [
  { id: 'bots', title: 'Bots', icon: 'bot' },
  { id: 'threads', title: 'Threads', icon: 'checklist' },
  { id: 'workflows', title: 'Workflows', icon: 'flowchart' },
  { id: 'computers', title: 'Computers', icon: 'desktopcomputer' },
  { id: 'network', title: 'Network', icon: 'codync.network' },
  { id: 'extensions', title: 'Extensions', icon: 'square.grid.2x2' },
  { id: 'usage', title: 'Usage', icon: 'gauge.with.dots.needle.33percent' },
]

/** Workflows appears only while a computer offers them. Plugin slots are deliberately absent: plugins open
 * inside a conversation, never as a rail destination or a full-screen page. */
export function railEntries(workflows: boolean): readonly RailEntry[] {
  return ENTRIES.filter((entry) => workflows || entry.id !== 'workflows')
}
