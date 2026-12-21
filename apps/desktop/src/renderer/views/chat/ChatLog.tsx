import { useEffect, useLayoutEffect, useRef, useState, type ReactNode, type RefObject } from 'react'
import { Spinner } from '../../components/Controls'
import { usePresence } from '../../components/Overlay'
import { useTr } from '../../lib/use-language'
import { isMine, rowIn, useRowArrivals } from './arrivals'
import type { ChatItem } from './chat-items'
import { MacChatButton } from './MacChatButton'

import { applySavedDomChatScroll, captureDomChatScroll, readSavedChatScroll, type SavedChatScroll, writeSavedChatScroll } from './scroll-restore'
import { applyScrollEvent, beginProgrammaticScroll, beginUserFollowing, beginUserReading, finishProgrammaticScroll, shouldPassivePin, type ScrollLockState } from './scroll-lock'

const PAGE = 40
const savedScrollByChat = new Map<string, SavedChatScroll>()

/** Where the shown rows start: at the row `first`, or with the newest `PAGE` rows. */
function startOf(list: ChatItem[], first: string | null) {
  const found = first ? list.findIndex((i) => i.id === first) : -1
  return found >= 0 ? found : Math.max(0, list.length - PAGE)
}

/** The message box floats over the rows: its height is the room they leave under the last one. */
export function useDockHeight(root: RefObject<HTMLElement | null>, dock: RefObject<HTMLElement | null>) {
  useLayoutEffect(() => {
    const el = root.current
    if (!el || !dock.current) return
    const docked = new ResizeObserver(([e]) => el.style.setProperty('--composer-height', `${Math.ceil(e!.borderBoxSize[0]!.blockSize)}px`))
    docked.observe(dock.current)
    return () => docked.disconnect()
  }, [])
}

/**
 * A conversation's rows, a chat's or a thread's: the newest page first and earlier ones as the reader nears the top,
 * brought to the newest as it changes while the reader is at the bottom.
 */
export function ChatLog({ chatKey, items: all, fresh, canLoadOlder, loadOlder, revealed = null, preserveScroll = false, intro, row, working }: {
  /** Key of the active conversation (`botId`) for persisting scroll state across preview/view switches. */
  chatKey?: string
  /** Every loaded row, oldest first: a new list only when the conversation changes. */
  items: ChatItem[]
  /** That list as it is now, read after waiting on the computer. */
  fresh: () => ChatItem[]
  /** The computer has rows before the loaded ones. */
  canLoadOlder: boolean
  /** Whether the page brought any rows (the chat's might all be ones it hides, such as routines' run lines). */
  loadOlder: () => Promise<boolean>
  /** A loaded entry to bring into the middle, a new object for each asking. One that can't be found leaves the rows
   *  where they were. */
  revealed?: { entryId: string } | null
  /** True while preview/detail pane is open or covering the chat so resize reflows preserve the pre-preview anchor. */
  preserveScroll?: boolean
  /** In the rows' place while there are none. */
  intro?: ReactNode
  row: (item: ChatItem) => ReactNode
  /** The working line, under the rows. */
  working?: ReactNode
}) {
  const tr = useTr()
  // The newest 40 items first; older pages come in near the top.
  const [firstShown, setFirstShown] = useState<string | null>(null)
  const [loadingEarlier, setLoadingEarlier] = useState(false)
  const start = startOf(all, firstShown)
  const items = all.slice(start)
  const more = start > 0 || canLoadOlder
  // Following the newest message, or reading history: scrolling up releases the bottom,
  // arriving back at the end (or Jump to latest) restores it. Content growth alone never changes it.
  const [following, setFollowingState] = useState(true)
  // Set with the state, not from it: a store change renders before a pending change to it, and would undo it.
  const followingRef = useRef(true)
  const scrollLockRef = useRef<ScrollLockState>({ following: true, reading: false, programmatic: false, downwardIntent: false })
  const programmaticClearRef = useRef<number | null>(null)
  const touchStartY = useRef<number | null>(null)
  const setFollowing = (on: boolean) => {
    followingRef.current = on
    scrollLockRef.current = on
      ? { following: true, reading: false, programmatic: false, downwardIntent: false }
      : { following: false, reading: true, programmatic: false, downwardIntent: false }
    setFollowingState(on)
  }
  const clearProgrammatic = () => {
    if (programmaticClearRef.current !== null) window.cancelAnimationFrame(programmaticClearRef.current)
    programmaticClearRef.current = null
  }
  const beginReading = (downward = false) => {
    clearProgrammatic()
    const el = scroller.current
    if (el && scrollLockRef.current.programmatic) el.scrollTo({ top: el.scrollTop, behavior: 'auto' })
    scrollLockRef.current = downward
      ? beginUserFollowing(scrollLockRef.current)
      : beginUserReading(scrollLockRef.current)
    followingRef.current = false
    setFollowingState(false)
  }
  const markProgrammatic = () => {
    clearProgrammatic()
    scrollLockRef.current = beginProgrammaticScroll(scrollLockRef.current)
    programmaticClearRef.current = window.requestAnimationFrame(() => {
      programmaticClearRef.current = window.requestAnimationFrame(() => {
        programmaticClearRef.current = null
        scrollLockRef.current = finishProgrammaticScroll(scrollLockRef.current)
      })
    })
  }
  const scroller = useRef<HTMLDivElement>(null)
  const lastScrollTop = useRef(0)
  const keepPlace = useRef<number | null>(null)
  const prePreviewScrollRef = useRef<SavedChatScroll | null>(chatKey ? (savedScrollByChat.get(chatKey) ?? readSavedChatScroll(chatKey)) : null)
  const prevPreserveRef = useRef(preserveScroll)
  const restoringFromPreviewRef = useRef(false)
  const preserveScrollRef = useRef(preserveScroll)
  preserveScrollRef.current = preserveScroll
  const last = items[items.length - 1]
  const jump = usePresence(!following && items.length > 0, 200)
  const arrivals = useRowArrivals(items, following)

  const toBottom = (smooth = false) => {
    const el = scroller.current
    if (!el) return
    markProgrammatic()
    el.scrollTo({ top: el.scrollHeight, behavior: smooth ? 'smooth' : 'auto' })
  }

  // Restore scroll when returning to this chat from history / preview.
  useLayoutEffect(() => {
    const el = scroller.current
    if (!el) return
    const wasPreserving = prevPreserveRef.current
    prevPreserveRef.current = preserveScroll
    if (!wasPreserving && preserveScroll) {
      // Entering preview / covered pane: capture current reading position & entry anchor before width reflow.
      const snap = captureDomChatScroll(el, followingRef.current)
      prePreviewScrollRef.current = snap
      if (chatKey) {
        savedScrollByChat.set(chatKey, snap)
        writeSavedChatScroll(chatKey, snap)
      }
      return
    }
    if (wasPreserving && !preserveScroll) {
      const saved = prePreviewScrollRef.current ?? (chatKey ? (savedScrollByChat.get(chatKey) ?? readSavedChatScroll(chatKey)) : undefined)
      if (!saved) return
      restoringFromPreviewRef.current = true
      if (saved.following) {
        setFollowing(true)
        toBottom()
      } else {
        setFollowing(false)
        markProgrammatic()
        applySavedDomChatScroll(el, saved)
        lastScrollTop.current = el.scrollTop
      }
      const raf = window.requestAnimationFrame(() => {
        if (!scroller.current) return
        if (saved.following) {
          toBottom()
        } else {
          markProgrammatic()
          applySavedDomChatScroll(scroller.current, saved)
          lastScrollTop.current = scroller.current.scrollTop
        }
        restoringFromPreviewRef.current = false
      })
      return () => window.cancelAnimationFrame(raf)
    }
  }, [preserveScroll, chatKey])

  useEffect(() => {
    if (!firstShown && items[0]) setFirstShown(items[0].id)
  }, [firstShown, items])

  // `revealed`: the shown rows reach back to its entry, and it scrolls into the middle.
  const [revealing, setRevealing] = useState<{ entryId: string } | null>(null)
  useEffect(() => {
    if (!revealed) return
    const list = fresh()
    const at = list.findIndex((i) => i.kind !== 'separator' && i.entry.id === revealed.entryId)
    if (at < 0) return
    setFirstShown((first) => list[Math.min(at, startOf(list, first))]!.id)
    setRevealing({ entryId: revealed.entryId })
  }, [revealed])
  // At once, not smooth: a smooth scroll still at the end lets the follower take the chat back down. Brought up from
  // the newest, the reader stops following it.
  useEffect(() => {
    const el = scroller.current
    if (!el || !revealing) return
    const target = el.querySelector(`[data-entry-id="${CSS.escape(revealing.entryId)}"]`) as HTMLElement | null
    if (target) {
      markProgrammatic()
      target.scrollIntoView({ block: 'center' })
      lastScrollTop.current = el.scrollTop
      target.classList.remove('chat-jump-highlight')
      // Force reflow so consecutive jumps to the same message replay the highlight pulse.
      void target.offsetWidth
      target.classList.add('chat-jump-highlight')
      const timer = window.setTimeout(() => target.classList.remove('chat-jump-highlight'), 1800)
      if (el.scrollHeight - el.scrollTop - el.clientHeight >= 8) setFollowing(false)
      return () => window.clearTimeout(timer)
    }
    if (el.scrollHeight - el.scrollTop - el.clientHeight >= 8) setFollowing(false)
  }, [revealing])

  // A chat too short to scroll pages on its own until it fills the view, as long as each page brings something: one
  // that brought nothing (failed, or a host that has no more) stops it until the reader asks again.
  const filling = useRef(true)
  const showEarlier = async (asked = true) => {
    if (loadingEarlier) return
    if (asked) filling.current = true
    setLoadingEarlier(true)
    const el = scroller.current
    keepPlace.current = el ? el.scrollHeight - el.scrollTop : null
    let list = all
    let at = start
    if (at === 0) {
      const anchor = list[0]?.id
      if (!(await loadOlder())) filling.current = false
      list = fresh()
      at = anchor ? Math.max(0, list.findIndex((i) => i.id === anchor)) : 0
    }
    if (at > 0) setFirstShown(list[Math.max(0, at - PAGE)]!.id)
    setLoadingEarlier(false)
  }
  // Only while it's on screen: a chat kept mounted behind another page has no height, and would page its whole history.
  const fill = useRef(() => {})
  fill.current = () => {
    const el = scroller.current
    if (el && el.clientHeight > 0 && more && !loadingEarlier && filling.current && el.scrollHeight - el.clientHeight < 200) void showEarlier(false)
  }
  useEffect(() => fill.current())

  // Earlier messages going in above keep the reader's place; a follower stays at the bottom.
  useLayoutEffect(() => {
    const el = scroller.current
    if (!el) return
    if (keepPlace.current !== null && !followingRef.current) {
      markProgrammatic()
      el.scrollTop = el.scrollHeight - keepPlace.current
      keepPlace.current = null
    } else if (shouldPassivePin(scrollLockRef.current)) {
      // A page that came in while following (a short chat filling itself) has no place to keep: one left here would
      // move the reader later, once they scroll up.
      keepPlace.current = null
      toBottom()
    }
  })

  // A message the user sends brings the chat back to the newest.
  const lastIsMine = last !== undefined && isMine(last)
  useEffect(() => {
    if (lastIsMine) setFollowing(true)
  }, [last?.id, lastIsMine])

  // Rows that grow after layout (images, the text size) keep a follower at the bottom.
  useEffect(() => {
    const el = scroller.current
    if (!el) return
    const observer = new ResizeObserver(() => {
      if (preserveScrollRef.current) return
      if (shouldPassivePin(scrollLockRef.current)) toBottom()
      // Shown again, or grown taller: it may not fill the view any more.
      fill.current()
    })
    observer.observe(el.firstElementChild!)
    observer.observe(el)
    return () => observer.disconnect()
  }, [])

  useEffect(() => () => {
    clearProgrammatic()
  }, [])

  return (
    <div className="transcript-frame">
      <div
        className="transcript"
        ref={scroller}
        role="log"
        data-find-root
        aria-label={tr('Messages')}
        onWheel={(e) => {
          if (e.deltaY < 0) beginReading()
          else if (e.deltaY > 0) beginReading(true)
        }}
        onTouchStart={(e) => {
          touchStartY.current = e.touches[0]?.clientY ?? null
        }}
        onTouchMove={(e) => {
          const start = touchStartY.current
          const current = e.touches[0]?.clientY
          if (start !== null && current !== undefined && current > start) beginReading()
        }}
        onKeyDown={(e) => {
          if (e.key === 'PageUp' || e.key === 'ArrowUp' || e.key === 'Home') beginReading()
        }}
        onScroll={(e) => {
          const el = e.currentTarget
          if (preserveScrollRef.current || restoringFromPreviewRef.current) {
            lastScrollTop.current = el.scrollTop
            return
          }
          const atEnd = el.scrollHeight - el.scrollTop - el.clientHeight < 8
          const nextState = applyScrollEvent(scrollLockRef.current, {
            atEnd,
            movedUp: el.scrollTop < lastScrollTop.current - 1,
            movedDown: el.scrollTop > lastScrollTop.current + 1,
          })
          scrollLockRef.current = nextState
          const nextFollowing = nextState.following
          if (nextFollowing !== followingRef.current) {
            followingRef.current = nextFollowing
            setFollowingState(nextFollowing)
          }
          const snap = captureDomChatScroll(el, nextFollowing)
          prePreviewScrollRef.current = snap
          if (chatKey) {
            savedScrollByChat.set(chatKey, snap)
            writeSavedChatScroll(chatKey, snap)
          }
          lastScrollTop.current = el.scrollTop
          if (more && el.scrollTop < 200 && !loadingEarlier) void showEarlier()
        }}
      >
        <div className="transcript-content">
          {more ? (
            <button className="load-earlier" disabled={loadingEarlier} onClick={() => void showEarlier()}>
              {loadingEarlier ? <Spinner size={14} /> : tr('Load earlier messages')}
            </button>
          ) : null}
          {items.length === 0 && intro ? <div className="transcript-intro">{intro}</div> : null}
          {items.map((item) => (
            // `data-entry-id`: what a quote's click looks for (a user row's `item.id` is its nonce).
            <div key={item.id} className={arrivals.has(item.id) ? rowIn(item) : undefined} data-entry-id={item.kind === 'separator' ? undefined : item.entry.id}>
              {row(item)}
            </div>
          ))}
          {working}
          <div className="chat-end" />
        </div>
      </div>
      {jump.mounted ? (
        <div className={`jump-to-latest ${jump.shown ? 'shown' : ''}`} inert={!jump.shown}>
          <MacChatButton
            title="Jump to latest"
            icon="arrow.down"
            direction={[0, 1]}
            onClick={() => {
              setFollowing(true)
              scrollLockRef.current = { following: true, reading: false, programmatic: false, downwardIntent: false }
              toBottom(true)
            }}
          />
        </div>
      ) : null}
    </div>
  )
}
