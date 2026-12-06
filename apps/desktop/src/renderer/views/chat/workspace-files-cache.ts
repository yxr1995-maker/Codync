import type { PreviewFile } from '../../../shared/preview.ts'

export const WORKSPACE_FILES_CACHE_TTL_MS = 15_000

export interface WorkspaceFilesCacheOptions {
  ttlMs?: number
  now?: () => number
}

export function workspaceFilesScopeKey(computerId: string, botId: string): string {
  return `${computerId}\0${botId}`
}

/**
 * Lazy per-`(computerId, botId)` cache for `@` workspace file listings: keeps fresh snapshots for `ttlMs` (15s),
 * deduplicates concurrent fetches for the same scope, isolates scopes strictly across bots/computers, and falls back
 * cleanly to `[]` if a host does not support or errors on `previewFiles`.
 */
export class WorkspaceFilesCache {
  private readonly ttlMs: number
  private readonly now: () => number
  private readonly entries = new Map<string, { files: PreviewFile[]; fetchedAt: number }>()
  private readonly inflight = new Map<string, Promise<PreviewFile[]>>()

  constructor(options: WorkspaceFilesCacheOptions = {}) {
    this.ttlMs = options.ttlMs ?? WORKSPACE_FILES_CACHE_TTL_MS
    this.now = options.now ?? (() => Date.now())
  }

  peek(computerId: string, botId: string): PreviewFile[] | null {
    const key = workspaceFilesScopeKey(computerId, botId)
    const entry = this.entries.get(key)
    if (!entry) return null
    if (this.now() - entry.fetchedAt >= this.ttlMs) {
      this.entries.delete(key)
      return null
    }
    return entry.files
  }

  async load(
    computerId: string,
    botId: string,
    fetcher: () => Promise<PreviewFile[]>,
  ): Promise<PreviewFile[]> {
    const fresh = this.peek(computerId, botId)
    if (fresh !== null) return fresh

    const key = workspaceFilesScopeKey(computerId, botId)
    const pending = this.inflight.get(key)
    if (pending) return pending

    const request = Promise.resolve()
      .then(fetcher)
      .then((files) => {
        const normalized = Array.isArray(files) ? files : []
        this.entries.set(key, { files: normalized, fetchedAt: this.now() })
        return normalized
      })
      .catch(() => [] as PreviewFile[])
      .finally(() => {
        if (this.inflight.get(key) === request) {
          this.inflight.delete(key)
        }
      })

    this.inflight.set(key, request)
    return request
  }

  invalidate(computerId: string, botId: string): void {
    const key = workspaceFilesScopeKey(computerId, botId)
    this.entries.delete(key)
    this.inflight.delete(key)
  }

  clear(): void {
    this.entries.clear()
    this.inflight.clear()
  }
}

export const workspaceFilesCache = new WorkspaceFilesCache()
