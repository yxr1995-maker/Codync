import { useCallback, useEffect, useRef, useState } from 'react'
import {
  latestConclusion,
  sideQuoteParam,
  type SideAskState,
  type SideAskTurn,
  type SideContextLine,
} from '@shared/side-ask'
import { shouldRetryLocally, sideAskFallbackBody } from '@shared/side-ask-route'
import type { ReplyQuote } from '@shared/models'
import { analytics } from '../../store/analytics'
import { useApp, useStore } from '../../store/context'
import { createSideAskController, type SideAskController } from './side-ask-controller'

export interface SideAskSession {
  turns: SideAskTurn[]
  draft: string
  setDraft: (draft: string) => void
  asking: boolean
  /** Asks `overrideQuestion` at once (a typed `/side …`), or what is in the box; `quote` anchors the question. */
  ask: (overrideQuestion?: string, quote?: ReplyQuote | null, opts?: { supersede?: boolean }) => boolean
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
  const app = useApp()
  const sessionKey = `${store.computer.id}:${botId}`
  const controllerRef = useRef<SideAskController | null>(null)
  if (!controllerRef.current) controllerRef.current = createSideAskController(sessionKey)
  const [state, setState] = useState<SideAskState>(() => controllerRef.current!.snapshot())
  const contextRef = useRef(context)
  contextRef.current = context

  useEffect(() => {
    const controller = controllerRef.current!
    controller.attach(setState)
    return () => controller.detach()
  }, [])

  useEffect(() => {
    controllerRef.current!.switchSession(sessionKey)
  }, [sessionKey])

  const setDraft = useCallback((draft: string) => {
    controllerRef.current!.setDraft(draft)
  }, [])

  const clear = useCallback(() => {
    controllerRef.current!.clear()
  }, [])

  const ask = useCallback((overrideQuestion?: string, quote?: ReplyQuote | null, opts?: { supersede?: boolean }): boolean => {
    const authorName = quote
      ? (quote.author === 'user' ? 'User' : (store.bots.get(quote.author)?.name ?? store.remoteMember(quote.author)?.name ?? quote.author))
      : undefined
    const quoteParam = quote ? sideQuoteParam(quote, authorName) : null
    return controllerRef.current!.ask({
      sessionKey,
      botId,
      overrideQuestion,
      quote: quoteParam,
      context: contextRef.current,
      supersede: opts?.supersede,
      onTrackAsked: () => analytics.track({ event: 'side_question_asked' }),
      onTrackAnswered: (outcome) => analytics.track({ event: 'side_question_answered', outcome }),
      execute: async (payload) => {
        const client = await store.ready()
        try {
          return (await client.sideAsk(payload.botId, payload.question, payload.context, payload.history, payload.quote)).answer
        } catch (error) {
          const remote = !store.bots.has(botId) && !!store.remoteMember(botId)
          // An SSH-managed computer's bot is in that computer's store, not this Mac's: its 2.55 host has no `sideAsk`.
          const foreignHost = !!app.local && store !== app.local
          const local = app.local
          if (!local || local === store || !shouldRetryLocally(error, { botId, remote, group, foreignHost })) throw error
          // The snapshot is already in the app: ask this computer's host with it, so a remote node that doesn't
          // implement `sideAsk` (and a group with no bot of its own) still gets a tool-free answer.
          const localClient = await local.ready()
          return (await localClient.call<{ answer: string }>(
            'sideAsk',
            sideAskFallbackBody(payload.botId, payload.question, payload.context, payload.history, payload.quote),
            240_000,
          )).answer
        }
      },
    })
  }, [app, botId, group, sessionKey, store])

  return { ...state, setDraft, ask, clear, conclusion: latestConclusion(state.turns) }
}
