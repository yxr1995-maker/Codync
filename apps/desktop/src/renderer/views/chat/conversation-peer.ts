import type { Bot } from '@shared/models'

/** What a conversation row can look a peer up in: this computer's bots, and the remote bots it knows. */
export interface PeerLookup {
  bots: Map<string, Bot>
  remoteMember: (id: string) => { bot: Bot } | null
}

/**
 * A conversation's other side when it isn't one of this computer's bots: its stored peer id can be a remote
 * `name@computer` address. Resolve local and remote bots alike so the row still gets the same common avatar.
 */
export function conversationPeer(store: PeerLookup, peerId: string): Bot | null {
  const local = store.bots.get(peerId)
  if (local) return local
  return store.remoteMember(peerId)?.bot ?? null
}
