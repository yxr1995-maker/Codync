import { groupTaskLines, groupTaskOf } from '../../../shared/group-task.ts'
import type { Entry } from '../../../shared/models.ts'

export function groupSpeaker(entry: Entry | undefined): string | undefined {
  if (entry?.kind !== 'agent') return undefined
  const groupTask = groupTaskOf(entry.data.groupTask)
  if (groupTask) return groupTask.bot
  return entry.data.author ?? undefined
}

export function activitySteps(steps: Entry[], activity: { botId: string; turnId?: number | null; taskId?: string | null }): Entry[] {
  return steps.filter((entry) => {
    if (entry.data.author !== activity.botId) return false
    const groupTask = groupTaskOf(entry.data.groupTask)
    if (activity.turnId != null) return entry.turn === activity.turnId
    if (activity.taskId) return entry.data.task === activity.taskId || groupTask?.task === activity.taskId
    return false
  })
}

/** Strip a spoken `Name: ` prefix or an untranslated `Started: ` task head from a live activity phrase. */
export function speakerBody(text: string, name: string | undefined, tr: (key: string) => string = (key) => key): string {
  const prefixes: string[] = []
  if (name) prefixes.push(`${name}:`, `${name}：`)
  for (const key of ['Started: {title}', 'Finished: {title}', "Couldn't finish: {title}", 'Stopped: {title}']) {
    prefixes.push(groupTaskLines({ bot: '', task: '', title: '', status: key.startsWith('Started') ? 'started' : key.startsWith('Finished') ? 'done' : key.startsWith('Couldn') ? 'failed' : 'stopped' }, tr).head)
  }
  for (const prefix of prefixes) {
    if (text.startsWith(prefix)) return text.slice(prefix.length).trimStart()
  }
  return text
}
