import type { Entry } from '@shared/models'

/** Device-only presentation of the existing delivery status; never written back to the host. */
export type DeliveryPhase = 'sending' | 'unconfirmed' | 'failed' | 'missingAttachments'

export function deliveryPhase(entry: Entry, filesAvailable: boolean): DeliveryPhase | null {
  switch (entry.data.status) {
    case 'sending': return 'sending'
    case 'waiting':
    case 'held':
    case 'delivering':
    case 'queued': return 'unconfirmed'
    case 'failed': return filesAvailable ? 'failed' : 'missingAttachments'
    default: return null
  }
}
