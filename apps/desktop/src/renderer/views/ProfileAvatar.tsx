import { useContext, useState } from 'react'
import { USER_ICON_TARGET, resolveUserAvatarSrc, safeAvatarImageSrc, validIcon } from '@shared/custom-icons'
import { Spinner } from '../components/Controls'
import { Icon } from '../components/Icon'
import { useModel } from '../lib/observable'
import { useAccount } from '../store/account'
import type { AppModel } from '../store/app-model'
import type { BotStore } from '../store/bot-store'
import { AppContext } from '../store/context'

/** Picks the primary host store that holds the user's custom avatar (`local` first, else first online/icon-capable host). */
export function userAvatarStoreOf(app: AppModel | null): BotStore | null {
  if (!app) return null
  if (app.local) return app.local
  for (const computer of app.computers) {
    const store = app.store(computer.id)
    if (store?.hello?.icons) return store
  }
  return null
}

/** Reactive resolved user avatar `src` (custom normalized PNG first, then safe HTTPS account avatar URL). */
export function useUserAvatarSrc(store?: BotStore | null): string | null {
  const app = useModel(useContext(AppContext))
  const fallbackStore = userAvatarStoreOf(app)
  const livePrimary = useModel(store ?? null)
  const liveFallback = useModel(fallbackStore && fallbackStore !== store ? fallbackStore : null)
  const { user } = useAccount()
  const primaryIcon = livePrimary?.icons[USER_ICON_TARGET]
  const customIcon = validIcon(primaryIcon) ? primaryIcon : liveFallback?.icons[USER_ICON_TARGET]
  return resolveUserAvatarSrc(customIcon, user?.avatarURL)
}

/** Safe circular user avatar image rendered from a pre-resolved URL, with fallback person icon. */
export function UserAvatarImage({ src, size = 28, className }: { src: string | null; size?: number; className?: string }) {
  const [failedSrc, setFailedSrc] = useState<string | null>(null)
  const safeSrc = safeAvatarImageSrc(src)
  const showImage = safeSrc !== null && failedSrc !== safeSrc
  return (
    <span className={className ? `profile-avatar ${className}` : 'profile-avatar'} style={{ width: size, height: size }} aria-hidden>
      {showImage ? (
        <img src={safeSrc} alt="" className="profile-avatar-image" onError={() => setFailedSrc(safeSrc)} />
      ) : (
        <Icon name="person.fill" size={Math.max(12, Math.round(size * 0.54))} weight="medium" color="var(--secondary)" />
      )}
    </span>
  )
}

/** Reactive circular user avatar bound to the active host store and account session. */
export function UserAvatar({ store, size = 28, className }: { store?: BotStore | null; size?: number; className?: string }) {
  const src = useUserAvatarSrc(store)
  return <UserAvatarImage src={src} size={size} className={className} />
}

/** The account's avatar (on the rail, where it opens Settings). */
export function ProfileAvatar() {
  const { isBusy, isReady } = useAccount()
  const src = useUserAvatarSrc()
  const [failedSrc, setFailedSrc] = useState<string | null>(null)
  const safeSrc = safeAvatarImageSrc(src)
  const showImage = safeSrc !== null && failedSrc !== safeSrc
  return (
    <span className="profile-avatar" aria-hidden>
      {isBusy || !isReady ? <Spinner size={14} /> : showImage ? (
        <img src={safeSrc} alt="" className="profile-avatar-image" onError={() => setFailedSrc(safeSrc)} />
      ) : (
        <Icon name="person.fill" size={15} weight="medium" color="var(--secondary)" />
      )}
    </span>
  )
}
