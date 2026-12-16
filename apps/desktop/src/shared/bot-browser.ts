export const MAX_BROWSER_SESSION_ID_LEN = 128
export const MAX_BROWSER_URL_LEN = 4096
export const MAX_BROWSER_TITLE_LEN = 512
export const MAX_BROWSER_TEXT_LEN = 1024
export const MAX_BROWSER_PASTE_LEN = 65_536
export const MAX_BROWSER_KEY_LEN = 64
export const MAX_BROWSER_FRAME_DATA_LEN = 4 * 1024 * 1024
export const MIN_BROWSER_VIEWPORT = 200
export const MAX_BROWSER_VIEWPORT = 4096
export const DEFAULT_BROWSER_VIEWPORT: BrowserViewport = { width: 1280, height: 800 }
/** Minimum interval between consecutive remote mouse move RPCs (50 req/s cap, strictly under 60 req/s). */
export const MOUSE_MOVE_MIN_INTERVAL_MS = 20

export type BrowserSessionState = 'idle' | 'botActive' | 'humanTakeover'

export interface BrowserViewport {
  width: number
  height: number
}

export interface BrowserStatusResponse {
  available: boolean
  binary?: string
  running: boolean
  state: BrowserSessionState
  sessionId?: string
  url?: string
  title?: string
}

export interface BrowserOpenParams {
  botId: string
  url?: string
  width?: number
  height?: number
}

export interface BrowserOpenResponse {
  sessionId: string
  url: string
  title: string
  state: BrowserSessionState
  viewport: BrowserViewport
}

export type BrowserNavigateAction = 'back' | 'forward' | 'reload'

export interface BrowserNavigateParams {
  sessionId: string
  url?: string
  action?: BrowserNavigateAction
}

export interface BrowserNavigateResponse {
  url: string
  title: string
}

export type BrowserMouseButton = 'left' | 'middle' | 'right'

export type BrowserInputEvent =
  | {
      type: 'mouse'
      kind: 'move' | 'down' | 'up'
      x: number
      y: number
      button?: BrowserMouseButton
      clickCount?: number
      modifiers?: string[]
    }
  | {
      type: 'wheel'
      x: number
      y: number
      dx: number
      dy: number
    }
  | {
      type: 'key'
      kind: 'down' | 'up'
      key: string
      code: string
      modifiers?: string[]
    }
  | {
      type: 'text'
      text: string
    }
  | {
      type: 'paste'
      text: string
    }

export type BrowserEmptyResponse = Record<string, never>

export interface BrowserResizeResponse {
  viewport: BrowserViewport
}

export interface BrowserTakeoverParams {
  botId: string
  sessionId: string
  on: boolean
  resumeBot?: boolean
}

export interface BrowserTakeoverResponse {
  state: BrowserSessionState
}

export interface BrowserCloseParams {
  sessionId: string
  stopBrowser?: boolean
}

export type BrowserStreamEvent =
  | {
      type: 'frame'
      seq: number
      mime: 'image/jpeg'
      data: string
      w: number
      h: number
      ts: number
    }
  | {
      type: 'meta'
      url: string
      title: string
      loading: boolean
      canGoBack: boolean
      canGoForward: boolean
      state: BrowserSessionState
    }
  | {
      type: 'closed'
      reason: string
    }

export interface CanvasRect {
  left: number
  top: number
  width: number
  height: number
}

export interface MoveRateGate {
  canSend(nowMs: number): boolean
  remainingMs(nowMs: number): number
  markSent(nowMs: number): void
  reset(): void
}

const MAX_DIMENSION = 16_384
const BASE64_PATTERN = /^[A-Za-z0-9+/=\r\n]+$/
const SCHEME_PREFIX_PATTERN = /^[a-zA-Z][a-zA-Z0-9+.-]*:/
const BARE_DOMAIN_WITH_PORT_PATTERN = /^[a-zA-Z0-9-]+(\.[a-zA-Z0-9-]+)+:\d{1,5}(?:[/?#]|$)/
const NAMED_DOM_KEYS = new Set([
  'Enter',
  'Tab',
  'Escape',
  'Backspace',
  'Delete',
  'ArrowLeft',
  'ArrowUp',
  'ArrowRight',
  'ArrowDown',
  'Home',
  'End',
  'PageUp',
  'PageDown',
])

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === 'object' && value !== null && !Array.isArray(value)
}

function hasControlOrNull(value: string): boolean {
  for (let i = 0; i < value.length; i++) {
    const code = value.charCodeAt(i)
    if (code <= 0x1f || (code >= 0x7f && code <= 0x9f)) return true
  }
  return false
}

function optionalString(value: unknown): string | undefined | null {
  if (value === undefined || value === null) return undefined
  return typeof value === 'string' ? value : null
}

function positiveInt(value: unknown, max = MAX_DIMENSION): number | null {
  return typeof value === 'number' && Number.isInteger(value) && value >= 1 && value <= max ? value : null
}

/** Validates a remote browser session identifier so it cannot carry path separators, traversal, or control chars. */
export function isValidBrowserSessionId(value: unknown): value is string {
  if (typeof value !== 'string') return false
  if (value.length < 1 || value.length > MAX_BROWSER_SESSION_ID_LEN) return false
  if (value.trim() !== value) return false
  if (value.includes('/') || value.includes('\\') || value.includes('..')) return false
  return !hasControlOrNull(value)
}

export function isBrowserSessionState(value: unknown): value is BrowserSessionState {
  return value === 'idle' || value === 'botActive' || value === 'humanTakeover'
}

export function parseBrowserViewport(raw: unknown): BrowserViewport | null {
  if (!isRecord(raw)) return null
  const width = positiveInt(raw.width)
  const height = positiveInt(raw.height)
  if (width === null || height === null) return null
  return { width, height }
}

export function parseBrowserStatusResponse(raw: unknown): BrowserStatusResponse | null {
  if (!isRecord(raw)) return null
  if (typeof raw.available !== 'boolean' || typeof raw.running !== 'boolean' || !isBrowserSessionState(raw.state)) {
    return null
  }
  const binary = optionalString(raw.binary)
  const url = optionalString(raw.url)
  const title = optionalString(raw.title)
  if (binary === null || url === null || title === null) return null

  let sessionId: string | undefined
  if (raw.sessionId !== undefined && raw.sessionId !== null) {
    if (!isValidBrowserSessionId(raw.sessionId)) return null
    sessionId = raw.sessionId
  }

  return {
    available: raw.available,
    ...(binary !== undefined ? { binary } : {}),
    running: raw.running,
    state: raw.state,
    ...(sessionId !== undefined ? { sessionId } : {}),
    ...(url !== undefined ? { url } : {}),
    ...(title !== undefined ? { title } : {}),
  }
}

export function parseBrowserOpenResponse(raw: unknown): BrowserOpenResponse | null {
  if (!isRecord(raw)) return null
  if (!isValidBrowserSessionId(raw.sessionId)) return null
  if (typeof raw.url !== 'string' || typeof raw.title !== 'string' || !isBrowserSessionState(raw.state)) return null
  const viewport = parseBrowserViewport(raw.viewport)
  if (!viewport) return null
  return {
    sessionId: raw.sessionId,
    url: raw.url,
    title: raw.title,
    state: raw.state,
    viewport,
  }
}

export function parseBrowserNavigateResponse(raw: unknown): BrowserNavigateResponse | null {
  if (!isRecord(raw)) return null
  if (typeof raw.url !== 'string' || typeof raw.title !== 'string') return null
  return { url: raw.url, title: raw.title }
}

export function parseBrowserInputResponse(raw: unknown): BrowserEmptyResponse | null {
  return isRecord(raw) ? {} : null
}

export function parseBrowserResizeResponse(raw: unknown): BrowserResizeResponse | null {
  if (!isRecord(raw)) return null
  const viewport = parseBrowserViewport(raw.viewport)
  return viewport ? { viewport } : null
}

export function parseBrowserFrameAckResponse(raw: unknown): BrowserEmptyResponse | null {
  return isRecord(raw) ? {} : null
}

export function parseBrowserTakeoverResponse(raw: unknown): BrowserTakeoverResponse | null {
  if (!isRecord(raw) || !isBrowserSessionState(raw.state)) return null
  return { state: raw.state }
}

export function parseBrowserCloseResponse(raw: unknown): BrowserEmptyResponse | null {
  return isRecord(raw) ? {} : null
}

export function parseBrowserStreamEvent(raw: unknown): BrowserStreamEvent | null {
  if (!isRecord(raw) || typeof raw.type !== 'string') return null
  switch (raw.type) {
    case 'frame': {
      if (raw.mime !== 'image/jpeg') return null
      if (typeof raw.seq !== 'number' || !Number.isSafeInteger(raw.seq) || raw.seq < 0) return null
      if (
        typeof raw.data !== 'string' ||
        raw.data.length === 0 ||
        raw.data.length > MAX_BROWSER_FRAME_DATA_LEN ||
        !BASE64_PATTERN.test(raw.data)
      ) {
        return null
      }
      const w = positiveInt(raw.w)
      const h = positiveInt(raw.h)
      if (w === null || h === null) return null
      if (typeof raw.ts !== 'number' || !Number.isFinite(raw.ts) || raw.ts < 0) return null
      return {
        type: 'frame',
        seq: raw.seq,
        mime: 'image/jpeg',
        data: raw.data,
        w,
        h,
        ts: raw.ts,
      }
    }
    case 'meta': {
      if (
        typeof raw.url !== 'string' ||
        typeof raw.title !== 'string' ||
        typeof raw.loading !== 'boolean' ||
        typeof raw.canGoBack !== 'boolean' ||
        typeof raw.canGoForward !== 'boolean' ||
        !isBrowserSessionState(raw.state)
      ) {
        return null
      }
      return {
        type: 'meta',
        url: raw.url,
        title: raw.title,
        loading: raw.loading,
        canGoBack: raw.canGoBack,
        canGoForward: raw.canGoForward,
        state: raw.state,
      }
    }
    case 'closed': {
      if (typeof raw.reason !== 'string') return null
      return { type: 'closed', reason: raw.reason }
    }
    default:
      return null
  }
}

export function parseBrowserStreamLine(line: string): BrowserStreamEvent | null {
  let parsed: unknown
  try {
    parsed = JSON.parse(line)
  } catch {
    return null
  }
  return parseBrowserStreamEvent(parsed)
}

/**
 * Validates and normalizes an address bar entry for the isolated remote browser.
 * Only `http://`, `https://`, and `about:blank` are permitted; bare hostnames auto-prefix `https://`.
 */
export function normalizeRemoteBrowserUrl(raw: string): string | null {
  const trimmed = raw.trim()
  if (!trimmed || trimmed.length > MAX_BROWSER_URL_LEN) return null
  if (hasControlOrNull(trimmed) || /\s/.test(trimmed)) return null
  if (trimmed.toLowerCase() === 'about:blank') return 'about:blank'

  const lower = trimmed.toLowerCase()
  if (lower.startsWith('http://') || lower.startsWith('https://')) {
    try {
      const parsed = new URL(trimmed)
      if ((parsed.protocol === 'http:' || parsed.protocol === 'https:') && parsed.hostname.length > 0) {
        return parsed.href
      }
      return null
    } catch {
      return null
    }
  }

  if (trimmed.includes('://')) return null
  if (SCHEME_PREFIX_PATTERN.test(trimmed) && !BARE_DOMAIN_WITH_PORT_PATTERN.test(trimmed)) {
    return null
  }

  const hostSegment = trimmed.split(/[/?#]/, 1)[0] ?? ''
  const hostOnly = hostSegment.split(':', 1)[0] ?? ''
  if (!hostOnly.includes('.') || hostOnly.split('.').some((label) => label.length === 0)) {
    return null
  }

  try {
    const parsed = new URL(`https://${trimmed}`)
    if (
      parsed.protocol === 'https:' &&
      parsed.hostname.includes('.') &&
      parsed.hostname.split('.').every((label) => label.length > 0)
    ) {
      return parsed.href
    }
    return null
  } catch {
    return null
  }
}

export function clampBrowserViewport(width: number, height: number): BrowserViewport {
  if (!Number.isFinite(width) || !Number.isFinite(height) || width <= 0 || height <= 0) {
    return { ...DEFAULT_BROWSER_VIEWPORT }
  }
  return {
    width: Math.min(MAX_BROWSER_VIEWPORT, Math.max(MIN_BROWSER_VIEWPORT, Math.round(width))),
    height: Math.min(MAX_BROWSER_VIEWPORT, Math.max(MIN_BROWSER_VIEWPORT, Math.round(height))),
  }
}

/**
 * Maps client coordinates over the `<canvas>` to viewport coordinates, matching `object-fit: contain`
 * letterboxing and clamping strictly inside `[0, viewport.width] x [0, viewport.height]`.
 */
export function mapCanvasPointToViewport(
  clientX: number,
  clientY: number,
  canvasRect: CanvasRect,
  viewport: BrowserViewport,
  picture: BrowserViewport = viewport,
  options?: { clampOutside?: boolean },
): { x: number; y: number } | null {
  if (
    !Number.isFinite(clientX) ||
    !Number.isFinite(clientY) ||
    canvasRect.width <= 0 ||
    canvasRect.height <= 0 ||
    viewport.width <= 0 ||
    viewport.height <= 0 ||
    picture.width <= 0 ||
    picture.height <= 0
  ) {
    return null
  }

  const scale = Math.min(canvasRect.width / picture.width, canvasRect.height / picture.height)
  const shownWidth = picture.width * scale
  const shownHeight = picture.height * scale
  if (shownWidth <= 0 || shownHeight <= 0) return null

  const shownLeft = canvasRect.left + (canvasRect.width - shownWidth) / 2
  const shownTop = canvasRect.top + (canvasRect.height - shownHeight) / 2

  const rawU = (clientX - shownLeft) / shownWidth
  const rawV = (clientY - shownTop) / shownHeight
  if (!options?.clampOutside && (rawU < 0 || rawU > 1 || rawV < 0 || rawV > 1)) {
    return null
  }

  const u = Math.min(1, Math.max(0, rawU))
  const v = Math.min(1, Math.max(0, rawV))
  return {
    x: Math.min(viewport.width, Math.max(0, Math.round(u * viewport.width))),
    y: Math.min(viewport.height, Math.max(0, Math.round(v * viewport.height))),
  }
}

function truncateSafeUtf16(value: string, maxLen: number): string {
  if (value.length <= maxLen) return value
  if (maxLen <= 0) return ''
  const lastCode = value.charCodeAt(maxLen - 1)
  if (lastCode >= 0xd800 && lastCode <= 0xdbff) {
    return value.slice(0, maxLen - 1)
  }
  return value.slice(0, maxLen)
}

export function sanitizeBrowserTextInput(text: string, maxLen = MAX_BROWSER_TEXT_LEN): string | null {
  const cleaned = text.replaceAll('\u0000', '')
  if (!cleaned) return null
  const truncated = truncateSafeUtf16(cleaned, maxLen)
  return truncated.length > 0 ? truncated : null
}

export function sanitizeBrowserPasteInput(text: string, maxLen = MAX_BROWSER_PASTE_LEN): string | null {
  return sanitizeBrowserTextInput(text, maxLen)
}

/** Adapts `screen-input.ts`'s `keyInput` output into the remote browser `key` payload `{ key, code, modifiers }`. */
export function mapBrowserKeyEvent(
  press: { key: string; code: string },
  screenKey: { key: string; modifiers: string[] } | null,
): { key: string; code: string; modifiers: string[] } | null {
  if (!screenKey) return null
  let key: string
  if (NAMED_DOM_KEYS.has(press.key) || /^F([1-9]|1[0-2])$/.test(press.key)) {
    key = press.key
  } else if (screenKey.key === 'space') {
    key = ' '
  } else {
    key = /^[a-z0-9]$/i.test(press.key) ? press.key : screenKey.key
  }
  const code = press.code || (screenKey.key === 'space' ? 'Space' : key)
  if (!key || key.length > MAX_BROWSER_KEY_LEN || code.length > MAX_BROWSER_KEY_LEN) {
    return null
  }
  return { key, code, modifiers: [...screenKey.modifiers] }
}

export function createMoveRateGate(minIntervalMs = MOUSE_MOVE_MIN_INTERVAL_MS): MoveRateGate {
  let lastSentAt = -Infinity
  return {
    canSend(nowMs: number) {
      return nowMs - lastSentAt >= minIntervalMs
    },
    remainingMs(nowMs: number) {
      return Math.max(0, minIntervalMs - (nowMs - lastSentAt))
    },
    markSent(nowMs: number) {
      lastSentAt = nowMs
    },
    reset() {
      lastSentAt = -Infinity
    },
  }
}

export function resolveBrowserMode(input: {
  isLocalComputer: boolean
  hasDevServers: boolean
  hasSavedLocalUrl: boolean
  remoteAvailable: boolean
  remoteRunning: boolean
  userChoice: 'remote' | 'local' | null
}): 'remote' | 'local' {
  if (!input.remoteAvailable) return 'local'
  if (input.userChoice !== null) return input.userChoice
  if (!input.isLocalComputer) return 'remote'
  if (input.remoteRunning) return 'remote'
  if (input.hasDevServers || input.hasSavedLocalUrl) return 'local'
  return 'remote'
}
