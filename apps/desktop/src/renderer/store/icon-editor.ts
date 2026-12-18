import {
  USER_ICON_TARGET,
  encodeBytesToBase64,
  validateAvatarUploadBytes,
  type CustomIcons,
} from '@shared/custom-icons'
import { Observable } from '../lib/observable'
import type { BotStore } from './bot-store'
import { trNow } from '../lib/tr-now.ts'

export class IconEditor extends Observable {
  busy = false
  error: string | null = null

  constructor(private store: BotStore, readonly target: string) { super() }

  async save(change: { file?: File; url?: string; tinted?: boolean; remove?: boolean }) {
    if (this.busy) return
    this.busy = true
    this.error = null
    this.changed()
    try {
      const epoch = this.store.iconsEpoch
      const client = this.store.client
      if (!client || this.store.connection.kind !== 'online') {
        throw new Error(trNow('Connect to your computer to change its icons.'))
      }
      const { file, ...body } = change
      const data = file ? await readImage(file) : undefined
      const result = this.target === USER_ICON_TARGET
        ? await client.call<{ avatarImage: string | null; icons: CustomIcons; iconsRevision: number }>(
            'setUserAvatar',
            { ...body, data },
            60_000,
          )
        : await client.call<{ icons: CustomIcons; iconsRevision: number }>(
            'setIcon',
            { target: this.target, ...body, data },
            60_000,
          )
      if (epoch === this.store.iconsEpoch) this.store.applyIcons(result.icons, result.iconsRevision)
    } catch (e) {
      this.error = e instanceof Error ? e.message : String(e)
    } finally {
      this.busy = false
      this.changed()
    }
  }
}

async function readImage(file: File): Promise<string> {
  if (!file.size || file.size > 5 * 1024 * 1024) throw new Error(trNow('Choose an image up to 5 MiB.'))
  const bytes = new Uint8Array(await file.arrayBuffer())
  const checked = validateAvatarUploadBytes(bytes, file.type)
  if (!checked.ok) throw new Error(trNow(checked.error))
  return encodeBytesToBase64(bytes)
}
