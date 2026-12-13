import { useEffect } from 'react'
import { isChatPaused } from '@shared/group-meta'
import { isGroup, isWorkingIn } from '@shared/models'
import { Text } from '../../components/Text'
import { useTr } from '../../lib/use-language'
import { useStore } from '../../store/context'
import { ComposerReveal } from './Composer'
import { WorkDot } from './WorkMark'
import './group-turn-banner.css'

/**
 * Live status banner above the group composer showing when a multi-bot turn is running or chatter is paused,
 * offering 1-click chatter pause/resume.
 */
export function GroupTurnBanner({ botId }: { botId: string }) {
  const tr = useTr()
  const store = useStore()
  const bot = store.bots.get(botId) ?? null
  const group = !!bot && isGroup(bot)
  const live = !!bot && isWorkingIn(bot, botId)
  const meta = store.groupMeta(botId)
  const paused = isChatPaused(meta)
  const saving = store.isGroupMetaSaving(botId)

  useEffect(() => {
    if (!group || store.isOffline) return
    void store.loadGroupMeta(botId)
  }, [store, botId, group, live, store.isOffline])

  // Hide gracefully while loading or when talking to a remote host without groupMetaGet support.
  if (!group || !meta) return null

  const open = live || paused

  return (
    <ComposerReveal open={open}>
      {open ? (
        <div className="group-turn-banner-slot">
          <div className={`group-turn-banner${paused ? ' paused' : ''}`} role="status" aria-live="polite">
            <div className="group-turn-banner-status">
              <WorkDot mark={paused ? 'waiting' : 'live'} />
              <Text size="callout" tone="text" truncate>
                {paused ? tr('Chatter paused · Background tasks continue') : tr('Group chat in progress')}
              </Text>
            </div>
            <div className="group-turn-banner-actions">
              {paused ? (
                <button
                  type="button"
                  className="group-turn-banner-action primary"
                  disabled={saving || store.isOffline}
                  onClick={() => void store.setGroupChatPaused(botId, false)}
                >
                  {tr('Resume chat')}
                </button>
              ) : (
                <button
                  type="button"
                  className="group-turn-banner-action"
                  disabled={saving || store.isOffline}
                  onClick={() => void store.setGroupChatPaused(botId, true)}
                >
                  {tr('Pause chatter')}
                </button>
              )}
            </div>
          </div>
        </div>
      ) : null}
    </ComposerReveal>
  )
}
