import { useEffect, useRef, useState } from 'react'
import { fill } from '@shared/fill'
import type { ReplyQuote } from '@shared/models'
import type { SideAskFailure } from '@shared/side-ask'
import { IconButton, Spinner } from '../../components/Controls'
import { Icon } from '../../components/Icon'
import { useTr } from '../../lib/use-language'
import { ComposerReveal } from './Composer'
import { MarkdownText } from './Markdown'
import type { SideAskSession } from './use-side-ask'
import './side-ask.css'

/**
 * The side conversation: a title, what it is reading, its own turns and message box, and the action that puts its
 * newest conclusion back into the main composer through the window's back button. In the floating window the window's
 * own bar carries the title and the back action, so the panel keeps only the conversation.
 */
export function SideAskPanel({ name, contextCount, session, onClose, quote = null, onClearQuote, onOpenPreview, onApplyToDraft, focusRequest = 0, floating = false }: {
  name: string
  contextCount: number
  session: SideAskSession
  onClose: () => void
  /** The message this question quotes, shown above the box until it is asked or cleared. */
  quote?: ReplyQuote | null
  onClearQuote?: () => void
  onOpenPreview?: (target: string) => void
  onApplyToDraft?: (answer: string) => Promise<void>
  /** A rising number asks the box to take the focus (the window opened for a new question). */
  focusRequest?: number
  floating?: boolean
}) {
  const tr = useTr()
  const turns = useRef<HTMLDivElement>(null)
  const input = useRef<HTMLInputElement>(null)
  const [applyingId, setApplyingId] = useState<string | null>(null)
  const [appliedId, setAppliedId] = useState<string | null>(null)
  const [applyError, setApplyError] = useState('')
  const submitting = session.asking
  const disabled = submitting
  useEffect(() => {
    const el = turns.current
    if (el) el.scrollTop = el.scrollHeight
  }, [session.turns, session.asking])
  // Opening the window (or a new question picked in the chat) puts the caret where the question is typed.
  useEffect(() => {
    if (floating) input.current?.focus()
  }, [floating, focusRequest])
  const empty = !session.turns.length
  return (
    <section className="side-ask" aria-label={tr('Side question')}>
      {floating ? null : (
        <>
          <header className="side-ask-header">
            <div className="side-ask-heading">
              <h2 className="side-ask-title">{tr('Side question')}</h2>
              <span className="side-ask-subtitle">{tr('Based on the current context · Not written to the main chat')}</span>
            </div>
            <IconButton title="Close side question" icon="xmark" size={26} onClick={onClose} />
          </header>
          <div className="side-ask-context">
            <span className="side-ask-context-chip">
              {fill(tr('Referenced {count} messages · {name}'), { count: String(contextCount), name })}
            </span>
          </div>
        </>
      )}
      <div className="side-ask-turns" ref={turns} aria-live="polite">
        {session.turns.map((turn) => (
          <div className="side-ask-turn" key={turn.id}>
            <div className="side-ask-bubble question">
              <p className="side-ask-text">{turn.question}</p>
            </div>
            {turn.status === 'asking' ? (
              <div className="side-ask-bubble answer asking">
                <Spinner size={12} />
                <span>{tr('Thinking…')}</span>
              </div>
            ) : turn.status === 'done' ? (
              <div className="side-ask-bubble answer">
                <div className="side-ask-text">
                  <MarkdownText text={turn.answer} onOpenPreview={onOpenPreview} />
                </div>
                {onApplyToDraft ? (
                  <div className="side-ask-apply-row">
                    <button
                      type="button"
                      className="side-ask-apply press"
                      disabled={applyingId === turn.id}
                      onClick={() => {
                        setApplyingId(turn.id)
                        setApplyError('')
                        void onApplyToDraft(turn.answer).then(() => {
                          setAppliedId(turn.id)
                        }).catch((err: unknown) => {
                          setApplyError(err instanceof Error ? err.message : String(err))
                        }).finally(() => {
                          setApplyingId(null)
                        })
                      }}
                    >
                      {applyingId === turn.id
                        ? tr('Applying…')
                        : appliedId === turn.id
                          ? tr('Applied to draft')
                          : tr('Apply to draft')}
                    </button>
                    {applyError && applyingId === null ? (
                      <span className="side-ask-apply-error">{applyError}</span>
                    ) : null}
                  </div>
                ) : null}
              </div>
            ) : (
              <div className="side-ask-bubble answer error">
                <p className="side-ask-text">{failureText(turn.error, turn.detail, tr)}</p>
                <button
                  className="side-ask-retry press"
                  type="button"
                  disabled={disabled}
                  onClick={() => {
                    session.ask(turn.question)
                  }}
                >
                  {tr('Try again')}
                </button>
              </div>
            )}
          </div>
        ))}
      </div>
      <footer className="side-ask-footer">
        <ComposerReveal open={!!quote}>
          <div className="side-ask-quote">
            <span className="side-ask-quote-text">{quote?.text ?? ''}</span>
            <IconButton title={tr('Clear')} icon="xmark" size={20} onClick={() => onClearQuote?.()} />
          </div>
        </ComposerReveal>
        <form className="side-ask-composer" onSubmit={(event) => {
          event.preventDefault()
          if (session.ask(undefined, quote)) onClearQuote?.()
        }}>
          <input
            ref={input}
            className="side-ask-input"
            value={session.draft}
            onChange={(event) => session.setDraft(event.target.value)}
            placeholder={empty ? tr('Ask a question about this conversation…') : tr("Keep asking, won't write to the main chat…")}
            aria-label={tr('Side question')}
            disabled={disabled}
          />
          <button className="side-ask-send" type="submit" aria-label={tr('Send')} disabled={disabled || !session.draft.trim()}>
            {submitting ? <Spinner size={13} /> : <Icon name="arrow.up" size={14} weight="medium" />}
          </button>
        </form>
      </footer>
    </section>
  )
}

function failureText(failure: SideAskFailure, detail: string | undefined, tr: (text: string) => string): string {
  switch (failure) {
    case 'group':
      return tr('The side question failed. Try again.')
    case 'unsupported-host':
      return tr("This computer doesn't support side questions yet. Update Codync and try again.")
    case 'unsupported-agent':
      return tr('Side question needs a tool-free endpoint. Start Magpie or set CODYNC_SIDE_FALLBACK_URL.')
    case 'timeout':
      return `${tr('Connection timed out')} · ${tr('The side question failed. Try again.')}`
    case 'unreachable':
      return `${tr("Can't reach")} · ${tr('The side question failed. Try again.')}`
    case 'http-error':
      return detail ? `${tr('The side question failed. Try again.')} (${detail})` : tr('The side question failed. Try again.')
    case 'failed':
      return tr('The side question failed. Try again.')
    default: {
      const _exhaustive: never = failure
      return _exhaustive
    }
  }
}
