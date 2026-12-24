import { normalizeBot, type Entry } from '../src/shared/models'
import type { GroupTaskStatus } from '../src/shared/group-task'
import { Observable } from '../src/renderer/lib/observable'
import type { AppModel } from '../src/renderer/store/app-model'
import type { BotStore } from '../src/renderer/store/bot-store'
import { AppContext, StoreContext } from '../src/renderer/store/context'
import { WorkingIndicator } from '../src/renderer/views/chat/WorkingIndicator'
import { GroupTaskFoldRow } from '../src/renderer/views/chat/GroupTaskMessage'
import { buildChat, type GroupTaskFold } from '../src/renderer/views/chat/chat-items'
import { scopeActivities } from '../src/renderer/views/chat/activity-presentation'
import { groupMemberPresence } from '../src/shared/work'
import { failureNoticeAttribution, dedupeFailureNotice } from '../src/renderer/views/chat/failure-notice'
import { mountOverlay } from './overlay'
import '../src/renderer/views/chat/chat.css'
import '../src/renderer/views/chat/chat-controls.css'
import '../src/renderer/views/chat/session-flow.css'

const memberA = normalizeBot({ id: 'ada', name: 'Ada', avatarColor: 'blue', accentColor: '#3b82f6', status: 'idle' } as never)
const memberB = normalizeBot({ id: 'bob', name: 'Bob', avatarColor: 'green', accentColor: '#10b981', status: 'idle' } as never)
const group = normalizeBot({
  id: 'room', name: 'Merge Room', kind: 'group', members: ['ada', 'bob'], status: 'working',
  activities: [
    { id: 'act-ada-1', botId: 'ada', groupId: 'room', status: 'working', activity: 'Ada: drafting the spec', title: 'Spec', startedAt: Date.now() - 5000 },
    { id: 'act-ada-2', botId: 'ada', groupId: 'room', status: 'working', activity: 'Ada: checking details', title: 'Check', taskId: 'bg-task-1' },
    { id: 'act-ada-3', botId: 'ada', groupId: 'room', status: 'working', activity: 'Ada: writing tests', title: 'Tests' },
    { id: 'act-bob-1', botId: 'bob', groupId: 'room', status: 'working', activity: 'Bob: reviewing code' },
    { id: 'act-queued', botId: 'bob', groupId: 'room', status: 'queued', activity: 'Queued next' },
  ],
} as never)

class FakeStore extends Observable {
  readonly computer = { id: 'pkg2-e2e', name: 'Pkg2 E2E' }
  readonly connection = { kind: 'online' as const }
  readonly icons = {}
  readonly bots = new Map([['room', group], ['ada', memberA], ['bob', memberB]])
  readonly remoteMember = (_id: string) => null
  readonly authorName = (id?: string | null, fallback?: string) => fallback ?? this.bots.get(id ?? '')?.name ?? id ?? ''
  readonly allEntries = (botId: string) => entriesByBot.get(botId) ?? []
  readonly process = { get: () => null }
  readonly client = { call: async () => ({}) }
  readonly hello = { backends: [] }
}

class FakeApp extends Observable {
  readonly local = {}
  readonly host = { dev: true }
}

const entriesByBot = new Map<string, Entry[]>()
const actTaskEntry = {
  id: 'step-1', seq: 10, kind: 'agent', botId: 'ada', createdAt: 1000,
  data: { text: 'step detail line', author: 'ada', task: 'bg-task-1' },
} as unknown as Entry

export function mount() {
  const tr = (text: string) => text
  const scopedMain = scopeActivities(group.activities, { groupId: 'room' }) ?? []
  const presenceQueuedOnly = groupMemberPresence(memberB, 'room', [{ id: 'q1', botId: 'bob', groupId: 'room', status: 'queued', activity: 'Next up' }])
  const presenceMixed = groupMemberPresence(memberB, 'room', [
    { id: 'q1', botId: 'bob', groupId: 'room', status: 'queued', activity: 'Next up' },
    { id: 'w1', botId: 'bob', groupId: 'room', status: 'working', activity: 'Reviewing' },
  ])

  const task = (id: string, status: GroupTaskStatus, createdAt: number) => ({
    id: `e-${id}`, seq: createdAt, kind: 'agent', botId: 'room', createdAt,
    data: { author: 'ada', final: true, text: `task ${id}`, summary: `summary ${id}`, groupTask: { bot: 'ada', task: `t-${id}`, title: `Task ${id}`, status, summary: `summary ${id}` } },
  } as unknown as Entry)
  const built = buildChat([task('1', 'started', 1000), task('2', 'done', 1100), task('3', 'started', 1200)])
  const folds = built.filter((item): item is GroupTaskFold => item.kind === 'groupTaskFold')
  const fold = folds[0]!

  const err = (id: string, createdAt: number, author: string) => ({
    id, seq: createdAt, kind: 'notice', botId: 'room', createdAt,
    data: { style: 'error', stopReason: 'error', author, task: `Task of ${author}` },
  } as unknown as Entry)
  const notice1 = err('n1', 1000, 'ada')
  const notice2 = err('n2', 1100, 'ada') // duplicate within 2s
  const notice3 = err('n3', 1500, 'bob') // different author (attribution)
  const dd = dedupeFailureNotice([notice1, notice2, notice3], 2000)
  const attr1 = failureNoticeAttribution(notice1, tr, 'Ada')
  const attr3 = failureNoticeAttribution(notice3, tr, 'Bob')

  const steps: Entry[] = [actTaskEntry]
  const unmount = mountOverlay(
    'e2e-pkg2-ui-merge',
    <AppContext.Provider value={new FakeApp() as unknown as AppModel}>
      <StoreContext.Provider value={new FakeStore() as unknown as BotStore}>
        <div style={{ display: 'flex', flexDirection: 'column', gap: 20, padding: 24, width: '100%' }}>
          <section data-section="live-bubbles" style={{ width: 620, maxWidth: '100%' }}>
            <WorkingIndicator bot={group} steps={steps} scope={{ groupId: 'room' }} />
          </section>
          <section data-section="folds" style={{ width: 620, maxWidth: '100%' }}>
            <GroupTaskFoldRow fold={fold} />
          </section>
          <section data-section="goal-label" className="session-flow-goal" style={{ width: 520 }}>
            <div className="value-row">
              <span className="value-row-label">Goal</span>
              <span className="session-flow-goal-value" data-testid="goal-value">Refactor group activity stream without regressions</span>
            </div>
          </section>
          <div style={{ position: 'relative', height: 120, width: 620 }}>
            <div className="jump-to-latest shown" data-testid="jump-to-latest" style={{ width: 32, height: 32 }} />
          </div>
        </div>
      </StoreContext.Provider>
    </AppContext.Provider>,
    'z-index:300;flex-direction:column;overflow:auto;padding:16px;',
  )
  return {
    unmount,
    foldCount: folds.length,
    foldEntryCount: fold.entries.length,
    scopedMainIds: scopedMain.map((a) => a.id),
    presenceQueuedOnly,
    presenceMixed,
    dedupeKeptIds: dd.entries.map((e) => e.id),
    dedupeSuppressedIds: [...dd.suppressed],
    attr1,
    attr3,
  }
}
