import { computeLineDiff, type LineDiffOptions, type LineDiffResult } from '../../../shared/line-diff.ts'
import type { MemoryFileDetail, MemoryFileVersion } from '../../store/memory-store'

export type RollbackPreview =
  | { readonly kind: 'none' }
  | { readonly kind: 'deleted'; readonly version: MemoryFileVersion }
  | {
      readonly kind: 'ready'
      readonly version: MemoryFileVersion
      readonly canRestore: boolean
      readonly diff: LineDiffResult
    }

/** Whether a historical version holds content different from what is on disk now and can be restored. */
export function isRestorableVersion(
  version: Pick<MemoryFileVersion, 'content'>,
  currentContent: string | null,
): boolean {
  return version.content !== null && version.content !== currentContent
}

/** Picks the first restorable version by default, falling back to the newest version when none can be restored. */
export function defaultSelectedVersionId(
  detail: Pick<MemoryFileDetail, 'content' | 'versions'>,
): number | null {
  const restorable = detail.versions.find((version) => isRestorableVersion(version, detail.content))
  return restorable?.id ?? detail.versions[0]?.id ?? null
}

/** Builds a safe preview comparing the live file (`currentContent`) to the selected target `version`. */
export function buildRollbackPreview(
  currentContent: string | null,
  version: MemoryFileVersion | null,
  options?: LineDiffOptions,
): RollbackPreview {
  if (!version) return { kind: 'none' }
  if (version.content === null) return { kind: 'deleted', version }
  const canRestore = isRestorableVersion(version, currentContent)
  const diff = computeLineDiff({
    current: currentContent ?? '',
    target: version.content,
    options,
  })
  return { kind: 'ready', version, canRestore, diff }
}
