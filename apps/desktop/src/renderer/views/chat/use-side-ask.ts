import { useCallback, useReducer, useRef } from 'react'
import { EMPTY_SIDE_ASK, latestConclusion, sideAskReducer, sideErrorKind, sideHistory, type SideAskTurn, type SideContextLine } from '@shared/side-ask'
import { analytics } from '../../store/analytics'
import { useStore } from '../../store/context'

export interface SideAskSession {
  turns: SideAskTurn[]
  draft: string
  setDraft: (draft: string) => void
  asking: boolean
  ask: () => Promise<void>
  clear: () => void
  conclusion: string | null
}

/**
 * One side conversation's state. It lives beside the chat rather than in the host: questions, answers and the
 * draft never become entries in the main conversation. `context` is the snapshot a question carries; `group` says
 * the host has no single bot to ask.
 */
export function useSideAsk(botId: string, context: SideContextLine[], group: boolean): SideAskSession {
  const store = useStore()
  const [state, dispatch] = useReducer(sideAskReducer, EMPTY_SIDE_ASK)
  // Clear or close starts a new run: an answer that lands late must not reopen an old conversation.
  const run = useRef(0)
  const busy = useRef(false)

  const ask = useCallback(async () => {
    const question = state.draft.trim()
    if (!question || busy.current) return
    busy.current = true
    const id = crypto.randomUUID()
    if (group) {
      dispatch({ type: 'group', id, question })
      analytics.track({ event: 'side_question_answered', outcome: 'failed' })
      busy.current = false
      return
    }
    const current = ++run.current
    dispatch({ type: 'ask', id, question })
    analytics.track({ event: 'side_question_asked' })
    try {
      const client = await store.ready()
      const answer = (await client.sideAsk(botId, question, context, sideHistory(state.turns))).answer.trim()
      if (run.current !== current) return
      if (!answer) {
        dispatch({ type: 'error', id, failure: 'failed' })
        analytics.track({ event: 'side_question_answered', outcome: 'failed' })
        return
      }
      dispatch({ type: 'answer', id, answer })
      analytics.track({ event: 'side_question_answered', outcome: 'answered' })
    } catch (error) {
      if (run.current !== current) return
      const failure = sideErrorKind(error)
      dispatch({ type: 'error', id, failure })
      analytics.track({ event: 'side_question_answered', outcome: failure === 'unsupported-host' || failure === 'unsupported-agent' ? 'unsupported' : 'failed' })
    } finally {
      // Clear increments `run` and resets `busy`; an older answer landing later must not re-enable this box.
      if (run.current === current) busy.current = false
    }
  }, [botId, context, group, state.draft, state.turns, store])

  const clear = useCallback(() => {
    run.current += 1
    busy.current = false
    dispatch({ type: 'clear' })
  }, [])

  return { ...state, setDraft: (draft: string) => dispatch({ type: 'draft', draft }), ask, clear, conclusion: latestConclusion(state.turns) }
}
