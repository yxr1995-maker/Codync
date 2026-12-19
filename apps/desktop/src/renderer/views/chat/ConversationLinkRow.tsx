import { useContext } from 'react'
import { fill } from '@shared/fill'
import type { Entry } from '@shared/models'
import { BotAvatar } from '../../components/Avatar'
import { Icon } from '../../components/Icon'
import { Text } from '../../components/Text'
import { botAccentClass, botAccentStyle } from '../../lib/bot-theme'
import { useTr } from '../../lib/use-language'
import { analytics } from '../../store/analytics'
import { useStore } from '../../store/context'
import { OpenConversation } from './DetailsPanel'
import { conversationSummary } from './conversation-state'

/**
 * A conversation's other side when it isn't one of this computer's bots: its stored peer id can be a remote
 * `name@computer` address, or only a name when the host hasn't sent the address (older hosts). Either way the row
 * keeps the same avatar fallback and can still open the conversation.
 */
function conversationPeer(store: ReturnType<typeof useStore>, id: string, fallbackName: string, members: string[] = []) {
  const known = members.find((member) => member !== id && store.bots.has(member)) ?? members.find((member) => member !== id)
  if (known) {
    const local = store.bots.get(known)
    if (local) return local
    const remote = store.remoteMember(known)
    if (remote) return remote.bot
  }
  const remote = store.remoteMember(id)
  if (remote) return remote.bot
  // The host sends `{ id, name }` for remote peers; fall back to that name when the id isn't a network address.
  return store.authorName(id, fallbackName) === fallbackName ? null : store.authorName(id, fallbackName)
}

/** The compact chat line for requests between this bot and another: who, never what. Opens their conversation. */
export function ConversationLinkRow({ entries }: { entries: Entry[] }) {
  const tr = useTr()
  const store = useStore()
  const open = useContext(OpenConversation)
  const links = entries.map((e) => e.data.conversation!)
  const { id, name } = links.at(-1)!
  const conversation = store.bots.get(id)
  const peer = conversationPeer(store, id, name, conversation?.members)
  const peerBot = typeof peer === 'object' ? peer : null
  const { lead, state, attention, failed } = conversationSummary(links, conversation)
  return (
    <button
      className={failed ? 'press conversation-link failed' : 'press conversation-link'}
      title={tr('Open conversation')}
      onClick={() => {
        analytics.track({ event: 'conversation_opened', from: 'row', found: !!conversation })
        // The conversation group can be absent from a store whose peer is on another computer: its id still routes
        // through the existing cross-bot conversation opener.
        open(id)
      }}
    >
      {failed ? <Icon name="exclamationmark.triangle.fill" size={10} color="var(--danger)" /> : null}
      <Text size="footnote">{fill(tr(lead), { count: String(links.length) })}</Text>
      {peerBot ? <BotAvatar bot={peerBot} size={18} animated={false} /> : null}
      <Text
        size="footnote"
        weight="semibold"
        tone={failed ? 'danger' : 'text'}
        className={failed || !peerBot ? undefined : botAccentClass(peerBot, 'bot-accent-ink')}
        style={failed || !peerBot ? undefined : botAccentStyle(peerBot)}
        truncate
      >
        {name}
      </Text>
      {state ? <Text size="footnote" tone={attention ? 'attention' : 'secondary'}>· {tr(state)}</Text> : null}
      <Icon name="chevron.right" size={10} color="var(--tertiary)" />
    </button>
  )
}
