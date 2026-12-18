import { useCallback, useEffect, useRef, useState, type RefObject } from 'react'
import {
  clampBrowserViewport,
  createMoveRateGate,
  DEFAULT_BROWSER_VIEWPORT,
  mapBrowserKeyEvent,
  mapCanvasPointToViewport,
  MOUSE_MOVE_MIN_INTERVAL_MS,
  normalizeRemoteBrowserUrl,
  sanitizeBrowserPasteInput,
  sanitizeBrowserTextInput,
  type BrowserInputEvent,
  type BrowserSessionState,
  type BrowserStatusResponse,
  type BrowserStreamEvent,
  type BrowserViewport,
} from '@shared/bot-browser'
import type { Bot } from '@shared/models'
import { HostError, isUnknownMethodError, type HostClient } from '../../client/host-client'
import { buttonName, isPaste, keyInput, modifiers, wheelPixels, type ButtonName } from '../../lib/screen-input'
import { trNow } from '../../lib/tr-now.ts'
import { useApp, useStore } from '../../store/context'

export type RemoteBrowserPhase =
  | { kind: 'connecting' }
  | { kind: 'live' }
  | { kind: 'closed'; reason: string }
  | { kind: 'error'; message: string }

export interface UseRemoteBrowserOptions {
  bot: Bot
  initialStatus: BrowserStatusResponse | null
  stageRef: RefObject<HTMLDivElement | null>
  canvasRef: RefObject<HTMLCanvasElement | null>
  keysRef: RefObject<HTMLTextAreaElement | null>
  onUnavailable?: () => void
}

const RESIZE_DEBOUNCE_MS = 250
const RESIZE_MIN_DELTA_PX = 16
const WHEEL_THROTTLE_MS = 20

/**
 * Manages a bot's isolated remote browser session: opens/attaches over RPC, streams JPEG frames
 * onto a `<canvas>` with sequence acks, forwards scaled/throttled input during human takeover,
 * and tears down cleanly without leaving orphan sessions or stuck keyboard grabs.
 */
export function useRemoteBrowser({
  bot,
  initialStatus,
  stageRef,
  canvasRef,
  keysRef,
  onUnavailable,
}: UseRemoteBrowserOptions) {
  const store = useStore()
  const app = useApp()
  const online = store.connection.kind === 'online'

  const [phase, setPhase] = useState<RemoteBrowserPhase>({ kind: 'connecting' })
  const [url, setUrl] = useState(() => initialStatus?.url ?? '')
  const [title, setTitle] = useState(() => initialStatus?.title ?? '')
  const [loading, setLoading] = useState(false)
  const [canGoBack, setCanGoBack] = useState(false)
  const [canGoForward, setCanGoForward] = useState(false)
  const [browserState, setBrowserState] = useState<BrowserSessionState>(() => initialStatus?.state ?? 'idle')
  const [hasFrame, setHasFrame] = useState(false)
  const [takeoverBusy, setTakeoverBusy] = useState(false)
  const [reconnectToken, setReconnectToken] = useState(0)

  const generationRef = useRef(0)
  const navSeqRef = useRef(0)
  const sessionIdRef = useRef<string | null>(null)
  const viewportRef = useRef<BrowserViewport>(DEFAULT_BROWSER_VIEWPORT)
  const pictureSizeRef = useRef<BrowserViewport>(DEFAULT_BROWSER_VIEWPORT)
  const lastDrawnSeqRef = useRef(-1)
  const decodingRef = useRef(false)
  const pendingFrameRef = useRef<Extract<BrowserStreamEvent, { type: 'frame' }> | null>(null)
  const inputQueueRef = useRef<Promise<void>>(Promise.resolve())
  const moveGateRef = useRef(createMoveRateGate(MOUSE_MOVE_MIN_INTERVAL_MS))
  const interactiveRef = useRef(false)
  const onUnavailableRef = useRef(onUnavailable)
  onUnavailableRef.current = onUnavailable
  const initialStatusRef = useRef(initialStatus)
  initialStatusRef.current = initialStatus

  const isLive = phase.kind === 'live'
  const isInteractive = isLive && browserState === 'humanTakeover'
  interactiveRef.current = isInteractive

  const pumpFrames = useCallback(
    (gen: number, activeSessionId: string, activeClient: HostClient) => {
      if (decodingRef.current) return
      const next = pendingFrameRef.current
      if (!next) return
      pendingFrameRef.current = null
      if (next.seq <= lastDrawnSeqRef.current) {
        if (pendingFrameRef.current) pumpFrames(gen, activeSessionId, activeClient)
        return
      }
      decodingRef.current = true
      const img = new Image()
      const finish = (draw: boolean) => {
        img.onload = null
        img.onerror = null
        if (generationRef.current !== gen || sessionIdRef.current !== activeSessionId) {
          return
        }
        if (draw) {
          const canvas = canvasRef.current
          if (canvas) {
            if (canvas.width !== next.w) canvas.width = next.w
            if (canvas.height !== next.h) canvas.height = next.h
            const ctx = canvas.getContext('2d')
            if (ctx) ctx.drawImage(img, 0, 0, next.w, next.h)
          }
          pictureSizeRef.current = { width: next.w, height: next.h }
          lastDrawnSeqRef.current = next.seq
          setHasFrame(true)
        }
        void activeClient.browserFrameAck(activeSessionId, next.seq).catch(() => undefined)
        decodingRef.current = false
        if (pendingFrameRef.current && generationRef.current === gen && sessionIdRef.current === activeSessionId) {
          pumpFrames(gen, activeSessionId, activeClient)
        }
      }
      img.onload = () => finish(true)
      img.onerror = () => finish(false)
      img.src = `data:image/jpeg;base64,${next.data}`
    },
    [canvasRef],
  )

  useEffect(() => {
    const gen = ++generationRef.current
    navSeqRef.current += 1
    sessionIdRef.current = null
    lastDrawnSeqRef.current = -1
    pendingFrameRef.current = null
    decodingRef.current = false
    inputQueueRef.current = Promise.resolve()
    moveGateRef.current.reset()
    setHasFrame(false)
    setLoading(false)
    setCanGoBack(false)
    setCanGoForward(false)
    setTakeoverBusy(false)

    const init = initialStatusRef.current
    setUrl(init?.url ?? '')
    setTitle(init?.title ?? '')
    setBrowserState(init?.state ?? 'idle')
    setPhase({ kind: 'connecting' })

    const activeClient = store.client
    if (!online || !activeClient) {
      return () => {
        generationRef.current += 1
        window.codync.app.remoteKeyboard(false)
      }
    }

    const rect = stageRef.current?.getBoundingClientRect()
    const initialViewport =
      rect && rect.width > 0 && rect.height > 0
        ? clampBrowserViewport(rect.width, rect.height)
        : DEFAULT_BROWSER_VIEWPORT

    let stopStream: (() => void) | null = null
    let closedByCleanup = false

    void (async () => {
      try {
        const opened = await activeClient.browserOpen({
          botId: bot.id,
          width: initialViewport.width,
          height: initialViewport.height,
        })
        if (generationRef.current !== gen || closedByCleanup) {
          if (opened?.sessionId && opened.sessionId !== sessionIdRef.current) {
            void activeClient.browserClose({ sessionId: opened.sessionId }).catch(() => undefined)
          }
          return
        }
        if (!opened) {
          setPhase({ kind: 'error', message: trNow('Isolated browser could not connect') })
          return
        }
        sessionIdRef.current = opened.sessionId
        viewportRef.current = opened.viewport
        pictureSizeRef.current = opened.viewport
        setUrl(opened.url)
        setTitle(opened.title)
        setBrowserState(opened.state)
        setPhase({ kind: 'live' })

        stopStream = activeClient.browserStream(
          opened.sessionId,
          (event) => {
            if (generationRef.current !== gen || sessionIdRef.current !== opened.sessionId) return
            switch (event.type) {
              case 'frame':
                if (event.seq <= lastDrawnSeqRef.current) return
                pendingFrameRef.current = event
                pumpFrames(gen, opened.sessionId, activeClient)
                break
              case 'meta':
                navSeqRef.current += 1
                setUrl(event.url)
                setTitle(event.title)
                setLoading(event.loading)
                setCanGoBack(event.canGoBack)
                setCanGoForward(event.canGoForward)
                setBrowserState(event.state)
                break
              case 'closed':
                sessionIdRef.current = null
                window.codync.app.remoteKeyboard(false)
                setBrowserState('idle')
                setLoading(false)
                setPhase({ kind: 'closed', reason: event.reason })
                break
            }
          },
          (err) => {
            if (generationRef.current !== gen || closedByCleanup) return
            if (err && isUnknownMethodError(err)) {
              sessionIdRef.current = null
              window.codync.app.remoteKeyboard(false)
              onUnavailableRef.current?.()
              return
            }
            if (sessionIdRef.current === opened.sessionId) {
              sessionIdRef.current = null
              window.codync.app.remoteKeyboard(false)
              setLoading(false)
              setPhase(err ? { kind: 'error', message: err.message } : { kind: 'closed', reason: '' })
            }
          },
        )
      } catch (error) {
        if (generationRef.current !== gen || closedByCleanup) return
        if (isUnknownMethodError(error)) {
          onUnavailableRef.current?.()
          return
        }
        const message =
          error instanceof HostError || error instanceof Error
            ? error.message
            : trNow('Isolated browser could not connect')
        setPhase({ kind: 'error', message })
      }
    })()

    return () => {
      closedByCleanup = true
      generationRef.current += 1
      stopStream?.()
      stopStream = null
      pendingFrameRef.current = null
      decodingRef.current = false
      window.codync.app.remoteKeyboard(false)
      const sid = sessionIdRef.current
      sessionIdRef.current = null
      if (sid) {
        void activeClient.browserClose({ sessionId: sid }).catch(() => undefined)
      }
    }
  }, [store, store.computer.id, store.client, online, bot.id, reconnectToken, stageRef, pumpFrames])

  // Debounced resize observer keeping the remote viewport aligned with the stage box.
  useEffect(() => {
    const stage = stageRef.current
    const activeClient = store.client
    if (!stage || !activeClient || !isLive) return
    const gen = generationRef.current
    let timer: ReturnType<typeof setTimeout> | null = null

    const observer = new ResizeObserver(([entry]) => {
      if (!entry) return
      const next = clampBrowserViewport(entry.contentRect.width, entry.contentRect.height)
      const current = viewportRef.current
      if (
        Math.abs(next.width - current.width) < RESIZE_MIN_DELTA_PX &&
        Math.abs(next.height - current.height) < RESIZE_MIN_DELTA_PX
      ) {
        return
      }
      if (timer) clearTimeout(timer)
      timer = setTimeout(() => {
        timer = null
        const sid = sessionIdRef.current
        if (generationRef.current !== gen || !sid) return
        void activeClient.browserResize(sid, next.width, next.height).then(
          (res) => {
            if (generationRef.current === gen && res) {
              viewportRef.current = res.viewport
            }
          },
          () => undefined,
        )
      }, RESIZE_DEBOUNCE_MS)
    })

    observer.observe(stage)
    return () => {
      observer.disconnect()
      if (timer) clearTimeout(timer)
    }
  }, [stageRef, store.client, isLive])

  // Input capture while human takeover is active: scaled pointer, throttled moves, wheel, keys, IME, paste.
  useEffect(() => {
    const stage = stageRef.current
    const canvas = canvasRef.current
    const field = keysRef.current
    const activeClient = store.client
    if (!stage || !canvas || !field || !activeClient || !isInteractive) return

    const gen = generationRef.current
    const local = window.codync.platform
    const remotePlatform =
      store.screen?.platform ??
      (store === app.local ? (local === 'darwin' ? 'macos' : local) : 'linux')

    const enqueueInput = (event: BrowserInputEvent, serialized = true) => {
      const sid = sessionIdRef.current
      if (generationRef.current !== gen || !sid || !interactiveRef.current) return
      if (!serialized) {
        void activeClient.browserInput(sid, event).catch(() => undefined)
        return
      }
      inputQueueRef.current = inputQueueRef.current.then(() => {
        if (generationRef.current !== gen || sessionIdRef.current !== sid || !interactiveRef.current) return
        return activeClient.browserInput(sid, event).then(() => undefined, () => undefined)
      })
    }

    let lastPoint: { x: number; y: number } | null = null
    const mapPoint = (clientX: number, clientY: number, clampOutside = false) => {
      const pt = mapCanvasPointToViewport(
        clientX,
        clientY,
        canvas.getBoundingClientRect(),
        viewportRef.current,
        pictureSizeRef.current,
        { clampOutside },
      )
      if (pt) lastPoint = pt
      return pt
    }

    let pendingMove: { x: number; y: number } | null = null
    let moveTimer: ReturnType<typeof setTimeout> | null = null
    const cancelPendingMove = () => {
      pendingMove = null
      if (moveTimer) {
        clearTimeout(moveTimer)
        moveTimer = null
      }
    }
    const flushMove = () => {
      if (moveTimer) {
        clearTimeout(moveTimer)
        moveTimer = null
      }
      const pt = pendingMove
      pendingMove = null
      if (!pt) return
      moveGateRef.current.markSent(performance.now())
      enqueueInput({ type: 'mouse', kind: 'move', x: pt.x, y: pt.y }, false)
    }
    const scheduleMove = (pt: { x: number; y: number }) => {
      pendingMove = pt
      const now = performance.now()
      if (moveGateRef.current.canSend(now)) {
        flushMove()
        return
      }
      if (!moveTimer) {
        moveTimer = setTimeout(flushMove, moveGateRef.current.remainingMs(now))
      }
    }

    let heldButton: ButtonName | null = null
    const onMouseDown = (e: MouseEvent) => {
      if (e.button > 2) return
      const pt = mapPoint(e.clientX, e.clientY, false)
      if (!pt) return
      e.preventDefault()
      field.focus({ preventScroll: true })
      cancelPendingMove()
      const btn = buttonName(e.button)
      heldButton = btn
      const mods = modifiers(e, local, remotePlatform)
      enqueueInput({
        type: 'mouse',
        kind: 'down',
        x: pt.x,
        y: pt.y,
        button: btn,
        clickCount: e.detail || 1,
        ...(mods.length ? { modifiers: mods } : {}),
      })
    }

    const onMouseMove = (e: MouseEvent) => {
      const pt = mapPoint(e.clientX, e.clientY, heldButton !== null)
      if (!pt) return
      scheduleMove(pt)
    }

    const onMouseUp = (e: MouseEvent) => {
      if (!heldButton) return
      const btn = heldButton
      heldButton = null
      cancelPendingMove()
      const pt = mapPoint(e.clientX, e.clientY, true) ?? lastPoint
      if (!pt) return
      const mods = modifiers(e, local, remotePlatform)
      enqueueInput({
        type: 'mouse',
        kind: 'up',
        x: pt.x,
        y: pt.y,
        button: btn,
        clickCount: e.detail || 1,
        ...(mods.length ? { modifiers: mods } : {}),
      })
    }

    const onContextMenu = (e: MouseEvent) => {
      if (interactiveRef.current) e.preventDefault()
    }

    let wheelAccum = { dx: 0, dy: 0 }
    let wheelAt: { x: number; y: number } | null = null
    let wheelTimer: ReturnType<typeof setTimeout> | null = null
    const flushWheel = () => {
      wheelTimer = null
      if (!wheelAt || (wheelAccum.dx === 0 && wheelAccum.dy === 0)) {
        wheelAccum = { dx: 0, dy: 0 }
        wheelAt = null
        return
      }
      enqueueInput({
        type: 'wheel',
        x: wheelAt.x,
        y: wheelAt.y,
        dx: Math.round(wheelAccum.dx),
        dy: Math.round(wheelAccum.dy),
      })
      wheelAccum = { dx: 0, dy: 0 }
      wheelAt = null
    }
    const onWheel = (e: WheelEvent) => {
      const pt = mapPoint(e.clientX, e.clientY, false)
      if (!pt) return
      e.preventDefault()
      const d = wheelPixels(e, stage.clientHeight)
      wheelAccum = { dx: wheelAccum.dx + d.dx, dy: wheelAccum.dy + d.dy }
      wheelAt = pt
      if (!wheelTimer) wheelTimer = setTimeout(flushWheel, WHEEL_THROTTLE_MS)
    }

    const heldKeys = new Map<string, { key: string; code: string; modifiers: string[] }>()
    const clearHeldKeys = () => {
      heldKeys.clear()
    }
    const onKeyDown = (e: KeyboardEvent) => {
      if (document.activeElement !== field || !interactiveRef.current) return
      if (isPaste(e, local)) return
      const sk = keyInput(e, local, remotePlatform)
      const mapped = mapBrowserKeyEvent(e, sk)
      if (!mapped) return
      e.preventDefault()
      const token = e.code || mapped.key
      heldKeys.set(token, mapped)
      enqueueInput({
        type: 'key',
        kind: 'down',
        key: mapped.key,
        code: mapped.code,
        ...(mapped.modifiers.length ? { modifiers: mapped.modifiers } : {}),
      })
    }

    const onKeyUp = (e: KeyboardEvent) => {
      const token = e.code || e.key
      const held = heldKeys.get(token)
      if (!held) return
      heldKeys.delete(token)
      e.preventDefault()
      enqueueInput({
        type: 'key',
        kind: 'up',
        key: held.key,
        code: held.code,
        ...(held.modifiers.length ? { modifiers: held.modifiers } : {}),
      })
    }

    const onInput = (e: Event) => {
      const isComposing = 'isComposing' in e && e.isComposing === true
      if (isComposing) return
      const inputType = 'inputType' in e && typeof e.inputType === 'string' ? e.inputType : ''
      const data = 'data' in e && typeof e.data === 'string' ? e.data : ''
      if (inputType === 'insertText' && data) {
        const text = sanitizeBrowserTextInput(data)
        if (text) enqueueInput({ type: 'text', text })
      }
      field.value = ''
    }

    const onCompositionEnd = (e: CompositionEvent) => {
      if (e.data) {
        const text = sanitizeBrowserTextInput(e.data)
        if (text) enqueueInput({ type: 'text', text })
      }
      field.value = ''
    }

    const onPaste = (e: ClipboardEvent) => {
      e.preventDefault()
      const raw = e.clipboardData?.getData('text/plain') ?? ''
      const text = sanitizeBrowserPasteInput(raw)
      if (text) enqueueInput({ type: 'paste', text })
      field.value = ''
    }

    stage.addEventListener('mousedown', onMouseDown)
    stage.addEventListener('contextmenu', onContextMenu)
    stage.addEventListener('wheel', onWheel, { passive: false })
    window.addEventListener('mousemove', onMouseMove)
    window.addEventListener('mouseup', onMouseUp)
    window.addEventListener('keydown', onKeyDown, true)
    window.addEventListener('keyup', onKeyUp, true)
    field.addEventListener('input', onInput)
    field.addEventListener('compositionend', onCompositionEnd)
    field.addEventListener('paste', onPaste)
    field.addEventListener('blur', clearHeldKeys)
    window.addEventListener('blur', clearHeldKeys)

    return () => {
      cancelPendingMove()
      if (wheelTimer) clearTimeout(wheelTimer)
      heldKeys.clear()
      stage.removeEventListener('mousedown', onMouseDown)
      stage.removeEventListener('contextmenu', onContextMenu)
      stage.removeEventListener('wheel', onWheel)
      window.removeEventListener('mousemove', onMouseMove)
      window.removeEventListener('mouseup', onMouseUp)
      window.removeEventListener('keydown', onKeyDown, true)
      window.removeEventListener('keyup', onKeyUp, true)
      field.removeEventListener('input', onInput)
      field.removeEventListener('compositionend', onCompositionEnd)
      field.removeEventListener('paste', onPaste)
      field.removeEventListener('blur', clearHeldKeys)
      window.removeEventListener('blur', clearHeldKeys)
    }
  }, [stageRef, canvasRef, keysRef, store, store.client, store.screen?.platform, app.local, isInteractive])

  // Grab menu shortcuts only while human takeover is active AND the hidden key field has focus.
  useEffect(() => {
    const field = keysRef.current
    if (!field || !isInteractive) {
      window.codync.app.remoteKeyboard(false)
      return
    }
    const sync = () => {
      window.codync.app.remoteKeyboard(document.activeElement === field)
    }
    const release = () => {
      window.codync.app.remoteKeyboard(false)
    }
    sync()
    field.addEventListener('focus', sync)
    field.addEventListener('blur', release)
    window.addEventListener('blur', release)
    return () => {
      field.removeEventListener('focus', sync)
      field.removeEventListener('blur', release)
      window.removeEventListener('blur', release)
      window.codync.app.remoteKeyboard(false)
    }
  }, [keysRef, isInteractive])

  const runNavAction = useCallback(
    (action: 'back' | 'forward' | 'reload') => {
      const sid = sessionIdRef.current
      const activeClient = store.client
      if (!sid || !activeClient) return
      const gen = generationRef.current
      const seq = ++navSeqRef.current
      void activeClient.browserNavigate({ sessionId: sid, action }).then(
        (res) => {
          if (generationRef.current !== gen || navSeqRef.current !== seq || !res) return
          setUrl(res.url)
          setTitle(res.title)
        },
        () => undefined,
      )
    },
    [store.client],
  )

  const navigate = useCallback(
    (rawUrl: string): string | null => {
      const normalized = normalizeRemoteBrowserUrl(rawUrl)
      if (!normalized) return null
      const sid = sessionIdRef.current
      const activeClient = store.client
      if (!sid || !activeClient) return normalized
      const gen = generationRef.current
      const seq = ++navSeqRef.current
      void activeClient.browserNavigate({ sessionId: sid, url: normalized }).then(
        (res) => {
          if (generationRef.current !== gen || navSeqRef.current !== seq || !res) return
          setUrl(res.url)
          setTitle(res.title)
        },
        () => undefined,
      )
      return normalized
    },
    [store.client],
  )

  const goBack = useCallback(() => runNavAction('back'), [runNavAction])
  const goForward = useCallback(() => runNavAction('forward'), [runNavAction])
  const reload = useCallback(() => runNavAction('reload'), [runNavAction])

  const takeOver = useCallback(() => {
    const sid = sessionIdRef.current
    const activeClient = store.client
    if (!sid || !activeClient || takeoverBusy) return
    const gen = generationRef.current
    setTakeoverBusy(true)
    void activeClient.browserTakeover({ botId: bot.id, sessionId: sid, on: true }).then(
      (res) => {
        if (generationRef.current !== gen) return
        setTakeoverBusy(false)
        if (res) {
          setBrowserState(res.state)
          if (res.state === 'humanTakeover') {
            keysRef.current?.focus({ preventScroll: true })
          }
        }
      },
      () => {
        if (generationRef.current === gen) setTakeoverBusy(false)
      },
    )
  }, [bot.id, keysRef, store.client, takeoverBusy])

  const handBackToBot = useCallback(() => {
    const sid = sessionIdRef.current
    const activeClient = store.client
    if (!sid || !activeClient || takeoverBusy) return
    const gen = generationRef.current
    window.codync.app.remoteKeyboard(false)
    keysRef.current?.blur()
    setTakeoverBusy(true)
    void activeClient
      .browserTakeover({ botId: bot.id, sessionId: sid, on: false, resumeBot: true })
      .then(
        (res) => {
          if (generationRef.current !== gen) return
          setTakeoverBusy(false)
          if (res) setBrowserState(res.state)
        },
        () => {
          if (generationRef.current === gen) setTakeoverBusy(false)
        },
      )
  }, [bot.id, keysRef, store.client, takeoverBusy])

  const reconnect = useCallback(() => {
    setReconnectToken((n) => n + 1)
  }, [])

  return {
    phase,
    url,
    title,
    loading,
    canGoBack,
    canGoForward,
    browserState,
    hasFrame,
    takeoverBusy,
    navigate,
    goBack,
    goForward,
    reload,
    takeOver,
    handBackToBot,
    reconnect,
  }
}
