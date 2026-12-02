import { useEffect, useRef } from 'react'
import { fill } from '@shared/fill'
import type { SideAskFailure } from '@shared/side-ask'
import { Button, IconButton, Spinner } from '../../components/Controls'
import { Icon } from '../../components/Icon'
import { useTr } from '../../lib/use-language'
import type { SideAskSession } from './use-side-ask'
import './side-ask.css'

/**
 * The right workbench's side conversation: a title, what it is reading, its own turns and message box, and the
 * action that puts its newest conclusion back into the main composer for the user to send.
 */
export function SideAskPanel({ name, contextCount, group, session, onClose, onBringBack, onClear }: {
  name: string
  contextCount: number
  group: boolean
  session: SideAskSession
  onClose: () => void
  onBringBack: () => void
  onClear: () => void
}) {
  const tr = useTr()
  const turns = useRef<HTMLDivElement>(null)
  const submitting = session.asking
  const disabled = group || submitting
  useEffect(() => {
    const el = turns.current
    if (el) el.scrollTop = el.scrollHeight
  }, [session.turns, session.asking])
  return (
    <section className="side-ask" aria-label={tr('Side question')}>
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
      <div className="side-ask-turns" ref={turns} aria-live="polite">
        {group ? (
          <div className="side-ask-turn">
            <div className="side-ask-bubble answer error">
              <p className="side-ask-text">{failureText('group', tr)}</p>
            </div>
          </div>
        ) : null}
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
                <p className="side-ask-text">{turn.answer}</p>
              </div>
            ) : (
              <div className="side-ask-bubble answer error">
                <p className="side-ask-text">{failureText(turn.error, tr)}</p>
              </div>
            )}
          </div>
        ))}
      </div>
      <footer className="side-ask-footer">
        <div className="side-ask-actions">
          <Button onClick={onBringBack} disabled={!session.conclusion}>{tr('Bring conclusion to chat')}</Button>
          <button className="side-ask-clear press" onClick={onClear} disabled={!session.turns.length && !session.draft}>{tr('Clear')}</button>
        </div>
        <form className="side-ask-composer" onSubmit={(event) => {
          event.preventDefault()
          void session.ask()
        }}>
          <input
            className="side-ask-input"
            value={session.draft}
            onChange={(event) => session.setDraft(event.target.value)}
            placeholder={tr("Keep asking, won't write to the main chat…")}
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

function failureText(failure: SideAskFailure, tr: (text: string) => string): string {
  switch (failure) {
    case 'group':
      return tr("Side questions work in a bot's own chat, not in a group. Ask the bot you mean directly.")
    case 'unsupported-host':
      return tr("This computer doesn't support side questions yet. Update Codync and try again.")
    case 'unsupported-agent':
      return tr("Side questions need a bot on Claude Code or CodeBuddy Code: other agents can't open a session without tools.")
    case 'failed':
      return tr('The side question failed. Try again.')
  }
}
