import {
  EMPTY_SIDE_ASK,
  sideAskReducer,
  sideErrorDetail,
  sideHistory,
  type SideAskState,
  type SideContextLine,
  type SideHistoryTurn,
  type SideQuote,
} from '../../../shared/side-ask.ts'

export interface SideAskExecutePayload {
  botId: string
  question: string
  context: SideContextLine[]
  history: SideHistoryTurn[]
  quote: SideQuote | null
}

export interface SideAskRequestParams {
  sessionKey: string
  botId: string
  overrideQuestion?: string
  quote?: SideQuote | null
  context: SideContextLine[]
  supersede?: boolean
  createId?: () => string
  execute: (payload: SideAskExecutePayload) => Promise<string>
  onTrackAsked?: () => void
  onTrackAnswered?: (outcome: 'answered' | 'unsupported' | 'failed') => void
}

export interface SideAskController {
  snapshot: () => SideAskState
  attach: (listener: (state: SideAskState) => void) => void
  detach: () => void
  switchSession: (nextSessionKey: string) => void
  setDraft: (draft: string) => void
  ask: (params: SideAskRequestParams) => boolean
  clear: () => void
}

/**
 * Pure state/request controller for one side-ask window.
 * Owns monotonic generation (`seq`), session ownership (`sessionKey`), quote anchor persistence,
 * and immediate unlock/recovery after failed or superseded turns.
 */
export function createSideAskController(initialSessionKey: string): SideAskController {
  let seq = 0
  let activeSessionKey = initialSessionKey
  let busy = false
  let anchor: SideQuote | null = null
  let state: SideAskState = EMPTY_SIDE_ASK
  let listener: ((next: SideAskState) => void) | null = null

  const emit = () => {
    listener?.(state)
  }

  const clear = () => {
    seq += 1
    busy = false
    anchor = null
    state = EMPTY_SIDE_ASK
    emit()
  }

  const attach = (nextListener: (next: SideAskState) => void) => {
    listener = nextListener
    emit()
  }

  const detach = () => {
    seq += 1
    busy = false
    listener = null
    if (state.asking) {
      state = sideAskReducer(state, { type: 'drop-asking' })
    }
  }

  const switchSession = (nextSessionKey: string) => {
    if (nextSessionKey === activeSessionKey) return
    activeSessionKey = nextSessionKey
    clear()
  }

  const setDraft = (draft: string) => {
    state = sideAskReducer(state, { type: 'draft', draft })
    emit()
  }

  const ask = (params: SideAskRequestParams): boolean => {
    if (params.sessionKey !== activeSessionKey) {
      activeSessionKey = params.sessionKey
      clear()
    }
    const question = (params.overrideQuestion ?? state.draft).trim()
    if (!question) return false
    if (busy) {
      if (!params.supersede) return false
      seq += 1
      busy = false
      state = sideAskReducer(state, { type: 'drop-asking' })
    }

    busy = true
    const currentSeq = ++seq
    const currentSession = activeSessionKey
    if (params.quote) anchor = params.quote
    const activeQuote = anchor
    const history = sideHistory(state.turns)
    const id = params.createId ? params.createId() : crypto.randomUUID()

    state = sideAskReducer(state, { type: 'ask', id, question })
    emit()
    params.onTrackAsked?.()

    void (async () => {
      try {
        const answer = (await params.execute({
          botId: params.botId,
          question,
          context: params.context,
          history,
          quote: activeQuote,
        })).trim()
        if (seq !== currentSeq || activeSessionKey !== currentSession || listener === null) return
        if (!answer) {
          state = sideAskReducer(state, { type: 'error', id, failure: 'failed' })
          emit()
          params.onTrackAnswered?.('failed')
          return
        }
        state = sideAskReducer(state, { type: 'answer', id, answer })
        emit()
        params.onTrackAnswered?.('answered')
      } catch (error) {
        if (seq !== currentSeq || activeSessionKey !== currentSession || listener === null) return
        const { failure, detail } = sideErrorDetail(error)
        state = sideAskReducer(state, { type: 'error', id, failure, detail })
        emit()
        params.onTrackAnswered?.(failure === 'unsupported-host' || failure === 'unsupported-agent' ? 'unsupported' : 'failed')
      } finally {
        if (seq === currentSeq && activeSessionKey === currentSession) {
          busy = false
        }
      }
    })()

    return true
  }

  return {
    snapshot: () => state,
    attach,
    detach,
    switchSession,
    setDraft,
    ask,
    clear,
  }
}
