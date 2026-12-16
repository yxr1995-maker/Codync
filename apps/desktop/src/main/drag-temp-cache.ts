import { createHash, randomUUID } from 'node:crypto'
import { mkdir, rm, stat, writeFile } from 'node:fs/promises'
import { join, posix } from 'node:path'
import type { DragFileSource, PreparedDragFile } from '../shared/ipc'
import { validateSharedFile } from '../shared/files.ts'
import { sanitizeExportFilename } from '../shared/plugin-v21.ts'

export const MAX_DRAG_FILES = 8
export const MAX_DRAG_TOTAL_BYTES = 90 * 1024 * 1024

export interface DragCacheEntry extends PreparedDragFile {
  cacheKey: string
  dirPath: string
  filePath: string
}

export interface VerifiedDragPayload {
  sha256: string
  filename: string
  bytes: Uint8Array
}

export function validateWorkspaceRelPath(raw: unknown): string {
  if (typeof raw !== 'string') throw new Error('Invalid workspace relative path')
  const trimmed = raw.trim()
  if (!trimmed || trimmed.length > 1024) throw new Error('Invalid workspace relative path')
  if (trimmed.startsWith('/') || trimmed.includes('\\') || /[\x00-\x1f\x7f]/.test(trimmed)) {
    throw new Error('Invalid workspace relative path')
  }
  const segments = trimmed.split('/')
  if (segments.some((seg) => !seg || seg === '.' || seg === '..')) {
    throw new Error('Invalid workspace relative path')
  }
  return trimmed
}

function normalizeBytes(raw: unknown): Uint8Array {
  if (!(raw instanceof Uint8Array)) throw new Error('Drag file payload must be binary bytes')
  if (raw.byteLength > MAX_DRAG_TOTAL_BYTES) {
    throw new Error('File exceeds 90 MiB drag cache limit')
  }
  return raw
}

export function verifyAndPrepareDragSource(source: DragFileSource): VerifiedDragPayload {
  if (!source || typeof source !== 'object') throw new Error('Invalid drag file source')
  const bytes = normalizeBytes((source as { bytes?: unknown }).bytes)
  const actualSha = createHash('sha256').update(bytes).digest('hex')

  if (source.kind === 'shared') {
    validateSharedFile(source.file)
    if (bytes.byteLength !== source.file.size) {
      throw new Error('Shared file size does not match verified metadata')
    }
    if (actualSha !== source.file.sha256) {
      throw new Error('Shared file integrity check failed')
    }
    return {
      sha256: actualSha,
      filename: sanitizeExportFilename(source.file.name),
      bytes,
    }
  }

  if (source.kind === 'workspace') {
    const safeRel = validateWorkspaceRelPath(source.relativePath)
    if (typeof source.sha256 !== 'string' || !/^[a-f0-9]{64}$/.test(source.sha256)) {
      throw new Error('Invalid workspace file digest')
    }
    if (actualSha !== source.sha256) {
      throw new Error('Workspace file integrity check failed')
    }
    const rawName = typeof source.filename === 'string' && source.filename.trim()
      ? source.filename
      : posix.basename(safeRel)
    return {
      sha256: actualSha,
      filename: sanitizeExportFilename(rawName),
      bytes,
    }
  }

  throw new Error('Unsupported drag file source')
}

/**
 * Bounded LRU temp-file cache for Electron native OS drag-out (`webContents.startDrag`).
 * Enforces both MAX_DRAG_FILES (8) and MAX_DRAG_TOTAL_BYTES (90 MiB), purging evicted temp dirs.
 */
export class DragTempCache {
  readonly rootDir: string
  readonly maxFiles: number
  readonly maxTotalBytes: number
  private readonly entries = new Map<string, DragCacheEntry>()
  private totalBytes = 0
  private queue: Promise<void> = Promise.resolve()

  constructor(rootDir: string, maxFiles = MAX_DRAG_FILES, maxTotalBytes = MAX_DRAG_TOTAL_BYTES) {
    this.rootDir = rootDir
    this.maxFiles = Math.max(1, maxFiles)
    this.maxTotalBytes = Math.max(1, maxTotalBytes)
  }

  private runSerialized<T>(fn: () => Promise<T>): Promise<T> {
    const next = this.queue.then(fn, fn)
    this.queue = next.then(
      () => undefined,
      () => undefined,
    )
    return next
  }

  private async removeEntryDir(entry: DragCacheEntry): Promise<void> {
    await rm(entry.dirPath, { recursive: true, force: true })
  }

  async init(): Promise<void> {
    await this.runSerialized(async () => {
      this.entries.clear()
      this.totalBytes = 0
      await rm(this.rootDir, { recursive: true, force: true })
      await mkdir(this.rootDir, { recursive: true, mode: 0o700 })
    })
  }

  async prepare(source: DragFileSource): Promise<PreparedDragFile> {
    const verified = verifyAndPrepareDragSource(source)
    if (verified.bytes.byteLength > this.maxTotalBytes) {
      throw new Error('File exceeds drag cache size limit')
    }
    return this.runSerialized(async () => {
      const cacheKey = `${verified.sha256}:${verified.filename}`
      for (const existing of this.entries.values()) {
        if (existing.cacheKey !== cacheKey) continue
        try {
          const info = await stat(existing.filePath)
          if (info.isFile() && info.size === existing.size) {
            this.entries.delete(existing.dragId)
            this.entries.set(existing.dragId, existing)
            return {
              dragId: existing.dragId,
              filename: existing.filename,
              size: existing.size,
              sha256: existing.sha256,
            }
          }
        // eslint-disable-next-line no-restricted-syntax -- missing temp file falls through to cache eviction and recreation
        } catch {}
        this.entries.delete(existing.dragId)
        this.totalBytes = Math.max(0, this.totalBytes - existing.size)
        await this.removeEntryDir(existing)
        break
      }

      const dragId = randomUUID()
      const dirPath = join(this.rootDir, dragId)
      const filePath = join(dirPath, verified.filename)
      await mkdir(dirPath, { recursive: true, mode: 0o700 })
      await writeFile(filePath, verified.bytes, { mode: 0o600 })

      const entry: DragCacheEntry = {
        dragId,
        cacheKey,
        filename: verified.filename,
        size: verified.bytes.byteLength,
        sha256: verified.sha256,
        dirPath,
        filePath,
      }
      this.entries.set(dragId, entry)
      this.totalBytes += entry.size

      while (this.entries.size > this.maxFiles || this.totalBytes > this.maxTotalBytes) {
        const oldestKey = this.entries.keys().next().value
        if (!oldestKey || oldestKey === dragId) break
        const oldest = this.entries.get(oldestKey)
        if (!oldest) break
        this.entries.delete(oldestKey)
        this.totalBytes = Math.max(0, this.totalBytes - oldest.size)
        await this.removeEntryDir(oldest)
      }

      return {
        dragId: entry.dragId,
        filename: entry.filename,
        size: entry.size,
        sha256: entry.sha256,
      }
    })
  }

  async get(dragId: string): Promise<DragCacheEntry | null> {
    if (typeof dragId !== 'string' || !dragId || dragId.length > 128) return null
    return this.runSerialized(async () => {
      const entry = this.entries.get(dragId)
      if (!entry) return null
      try {
        const info = await stat(entry.filePath)
        if (!info.isFile() || info.size !== entry.size) {
          this.entries.delete(dragId)
          this.totalBytes = Math.max(0, this.totalBytes - entry.size)
          await this.removeEntryDir(entry)
          return null
        }
      } catch {
        this.entries.delete(dragId)
        this.totalBytes = Math.max(0, this.totalBytes - entry.size)
        return null
      }
      this.entries.delete(dragId)
      this.entries.set(dragId, entry)
      return entry
    })
  }

  stats(): { count: number; totalBytes: number; keys: string[] } {
    return {
      count: this.entries.size,
      totalBytes: this.totalBytes,
      keys: [...this.entries.keys()],
    }
  }

  async clear(): Promise<void> {
    await this.runSerialized(async () => {
      this.entries.clear()
      this.totalBytes = 0
      await rm(this.rootDir, { recursive: true, force: true })
    })
  }
}
