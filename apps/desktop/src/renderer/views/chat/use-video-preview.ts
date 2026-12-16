import { useCallback, useEffect, useRef, useState } from 'react'
import { showsAsVideo, type SharedFile } from '@shared/models'
import { analytics } from '../../store/analytics'
import { useStore } from '../../store/context'

type Preview = { url: string; cleanup: () => void; reportPlay: () => void }

/** A chat video's preview: its bytes are fetched only when the user asks to play, never when a chat opens. */
export function useVideoPreview(file: SharedFile, entryId: string) {
  const store = useStore()
  const [preview, setPreview] = useState<Preview | null>(null)
  const [loading, setLoading] = useState(false)
  const [failed, setFailed] = useState(false)
  const [generation, setGeneration] = useState(0)
  const [playbackFailure, setPlaybackFailure] = useState(0)
  const live = useRef({ active: true, generation: 0 })
  const activePreview = useRef<Preview | null>(null)

  useEffect(() => {
    const state = live.current
    state.active = true
    return () => {
      state.active = false
      state.generation += 1
      activePreview.current?.cleanup()
      activePreview.current = null
    }
  }, [])

  const replace = useCallback((next: Preview | null, nextGeneration: number) => {
    activePreview.current?.cleanup()
    activePreview.current = next
    setPreview(next)
    setGeneration(nextGeneration)
  }, [])

  const start = useCallback(async () => {
    if (!showsAsVideo(file) || live.current.generation > generation) return
    if (loading) return
    setLoading(true)
    setFailed(false)
    const state = live.current
    const started = state.generation
    let reported = false
    try {
      const data = await store.sharedFileData(file, entryId)
      if (!state.active || state.generation !== started) return
      if (!data?.length) throw new Error('empty video')
      const url = URL.createObjectURL(new Blob([data as BlobPart], { type: videoType(file.name) }))
      replace({
        url,
        cleanup: () => URL.revokeObjectURL(url),
        reportPlay: () => {
          if (reported) return
          reported = true
          analytics.track({ event: 'chat_video_preview_played', outcome: 'played' })
        },
      }, started)
    } catch {
      if (!state.active || state.generation !== started) return
      setFailed(true)
      analytics.track({ event: 'chat_video_preview_played', outcome: 'failed', error: 'load' })
    } finally {
      if (state.active && state.generation === started) setLoading(false)
    }
  }, [file, entryId, generation, loading, replace, store])

  const retry = useCallback(() => {
    setPlaybackFailure((count) => count + 1)
    const video = document.querySelector<HTMLVideoElement>(`video[aria-label=${JSON.stringify(file.name)}]`)
    if (video) {
      video.load()
      // The element's own onError reports a failed playback; an autoplay refusal needs nothing.
      // eslint-disable-next-line no-restricted-syntax -- play().catch() suppresses browser autoplay refusal while onError handles playback errors
      void video.play().catch(() => {})
    }
  }, [file.name])

  return { preview, loading, failed, start, retry, playbackFailure, generation, eligible: showsAsVideo(file) }
}

/** A codec or player failure after the bytes loaded; never includes the file name or bytes. */
export function reportVideoFailure(error: 'load' | 'playback' = 'playback') {
  analytics.track({ event: 'chat_video_preview_played', outcome: 'failed', error })
}

function videoType(name: string) {
  switch (name.split('.').pop()?.toLowerCase()) {
    case 'mp4': case 'm4v': return 'video/mp4'
    case 'mov': return 'video/quicktime'
    case 'webm': return 'video/webm'
    default: return 'application/octet-stream'
  }
}
