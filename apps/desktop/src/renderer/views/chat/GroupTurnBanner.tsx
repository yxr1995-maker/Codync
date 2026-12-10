import { useEffect, useState } from 'react'
import { isChatPaused } from '@shared/group-meta'
import { isGroup, isWorkingIn } from '@shared/models'
import { Text } from '../../components/Text'
import { useTr } from '../../lib/use-language'
import { useStore } from '../../store/context'
import { ComposerReveal } from './Composer'
import { extractMentions } from './mentions'
import { WorkDot } from './WorkMark'
import './group-turn-banner.css'

/**
 * Live status banner above the group composer showing when a multi-bot turn is running or chatter is paused,
 * offering 1-click chatter pause/resume and immediate draft steering.
 */
export function GroupTurnBanner({ botId, onFocusComposer }: { botId: string; onFocusComposer: () => void }) {
  const tr = useTr()
  const store = useStore()
  const bot = store.bots.get(botId) ?? null
  const group = !!bot && isGroup(bot)
  const live = !!bot && isWorkingIn(bot, botId)
  const meta = store.groupMeta(botId)
  const paused = isChatPaused(meta)
  const saving = store.isGroupMetaSaving(botId)
  const [steering, setSteering] = useState(false)

  useEffect(() => {
    if (!group || store.isOffline) return
    void store.loadGroupMeta(botId)
  }, [store, botId, group, live, store.isOffline])

  // Hide gracefully while loading or when talking to a remote host without groupMetaGet support.
  if (!group || !meta) return null

  const open = live || paused

  const steerNow = async () => {
    if (steering || store.isOffline) return
    const draft = store.composerDrafts.get(botId)
    const trimmed = draft.trim()
    if (!trimmed) {
      onFocusComposer()
      return
    }
    setSteering(true)
    try {
      const members = store.members(bot)
      const targeting = extractMentions(draft, members)
      const sent = await store.sendAndSteer(trimmed, botId, targeting.mentions.length ? targeting : {})
      if (sent) store.composerDrafts.set(botId, '')
    } finally {
      setSteering(false)
      onFocusComposer()
    }
  }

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
                <>
                  <button
                    type="button"
                    className="group-turn-banner-action"
                    disabled={saving || steering || store.isOffline}
                    onClick={() => void store.setGroupChatPaused(botId, true)}
                  >
                    {tr('Pause chatter')}
                  </button>
                  <button
                    type="button"
                    className="group-turn-banner-action primary"
                    disabled={steering || store.isOffline}
                    onClick={() => void steerNow()}
                  >
                    {tr('Steer now')}
                  </button>
                </>
              )}
            </div>
          </div>
        </div>
      ) : null}
    </ComposerReveal>
  )
}
