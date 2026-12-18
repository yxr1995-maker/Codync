import { useRef, useState } from 'react'
import { showsAsImage, showsAsVideo, type Entry, type SharedFile } from '@shared/models'
import { canOpenAttachmentPreview } from '@shared/plugin-slots'
import { useStore } from '../../store/context'
import { Icon } from '../../components/Icon'
import { Button, Spinner } from '../../components/Controls'
import { AnchoredMenu, useContextMenu, type MenuItem } from '../../components/Menu'
import { IconButtonBase } from '../../components/Overlay'
import { HStack, VStack } from '../../components/Stack'
import { Text } from '../../components/Text'
import { AttachmentImage, AttachmentViewer, attachmentSymbol, type ImageSource } from './Attachments'
import { FilePreview } from './FilePreview'
import { byteCount, cardActions, cardDetail, cardKeyAction, clickRunsFirstAction, downloadAction, downloadDetail } from './file-card'
import { FilePreviewCardSurface, useFilePreviewSnippet } from './FilePreviewCard'
import { prepareAndStartFileDrag, prepareSharedDragSource } from './drag-out.ts'
import { ImageContextMenu } from './ImageContextMenu'
import { imageCopyItems, type MessageMenu } from './use-image-actions'
import { analytics } from '../../store/analytics'
import { imageActionEvent } from '../../lib/image-analytics.ts'
import type { AudioSnapshot } from './shared-audio'
import { useSharedAudio } from './use-shared-audio'
import { useVideoPreview } from './use-video-preview'
import { useTr } from '../../lib/use-language'
import './attachments.css'

export function FileDownloadCard({ entry, file, menu, onPreview }: { entry: Entry; file: SharedFile; menu: MessageMenu; onPreview?: (file: SharedFile) => void }) {
  if (showsAsVideo(file)) return <VideoFileCard entry={entry} file={file} menu={menu} />
  return file.playsInChat ? <AudioFileCard entry={entry} file={file} menu={menu} /> : <FileCard entry={entry} file={file} menu={menu} onPreview={onPreview} />
}

/** A small video's card: the file stays downloadable beside a native player that loads on demand. */
function VideoFileCard({ entry, file, menu }: { entry: Entry; file: SharedFile; menu: MessageMenu }) {
  const { preview, loading, failed, start, retry, playbackFailure, generation } = useVideoPreview(file, entry.id)
  const store = useStore()
  const tr = useTr()
  const state = store.fileDownloads.states.get(file.id)
  const download = () => store.fileDownloads.toggle(store.client, entry.id, file)
  const menuState = useContextMenu()
  const [seenPlaybackFailure, setSeenPlaybackFailure] = useState(-1)
  const [playbackFailed, setPlaybackFailed] = useState(false)
  const captions = [
    ...(preview ? [{ title: tr('Refresh'), icon: 'arrow.clockwise', action: retry }] : []),
    { title: downloadAction(state), icon: state?.kind === 'downloading' ? 'xmark' : 'arrow.down.to.line', action: download },
  ]
  const onError = () => {
    if (seenPlaybackFailure === playbackFailure) return
    setSeenPlaybackFailure(playbackFailure)
    setPlaybackFailed(true)
    analytics.track({ event: 'chat_video_preview_played', outcome: 'failed', error: 'playback' })
  }
  const onPlay = () => { preview?.reportPlay(); setPlaybackFailed(false); setSeenPlaybackFailure(playbackFailure) }
  return <>
    <div className="video-file-card" role="group" aria-label={tr('Preview')} tabIndex={0}
      onContextMenu={menuState.onContextMenu}
      onKeyDown={(e) => {
        if (e.key === 'ContextMenu' || (e.shiftKey && e.key === 'F10')) {
          e.preventDefault()
          const { left, bottom } = e.currentTarget.getBoundingClientRect()
          menuState.openAt({ x: left, y: bottom })
        }
      }}>
      {preview ? (
        <video key={generation} className="video-file-preview" controls autoPlay={false} preload="metadata"
          aria-label={file.name} src={preview.url} onPlay={onPlay} onError={onError} />
      ) : (
        <div className="video-file-placeholder">
          <Button kind="secondary" onClick={() => void start()} disabled={loading}>
            {loading ? <Spinner size={16} /> : tr('Play')}
          </Button>
        </div>
      )}
      {failed || playbackFailed ? <Text as="div" size="caption2" tone="danger" role="alert">{tr("Couldn't play. Click to retry.")}</Text> : null}
      {failed || playbackFailed ? <Button kind="secondary" onClick={retry}>{tr('Refresh')}</Button> : null}
      <HStack gap={10}>
        <Text as="div" size="caption2" tone="secondary" className="file-card-detail">{cardDetail(state, file)}</Text>
        <IconButtonBase title={downloadAction(state)} icon={state?.kind === 'downloading' ? 'xmark' : 'arrow.down.to.line'} size={30}
          onClick={(event) => { event.stopPropagation(); download() }} />
      </HStack>
    </div>
    <AnchoredMenu open={menuState.open} onClose={menuState.close} point={menuState.point} reactions={menu.reactions}
      items={() => [...captions, ...withDivider([...menu.items()])] as MenuItem[]} />
  </>
}

/** A voice note's card: its play state (and a spinner while it loads) in place of the file icon. */
function AudioFileCard({ entry, file, menu }: { entry: Entry; file: SharedFile; menu: MessageMenu }) {
  const { snapshot, toggle, seek } = useSharedAudio(file, entry.id)
  return <FileCard entry={entry} file={file} menu={menu} audio={snapshot} toggle={toggle} seek={seek} icon={<AudioIcon snapshot={snapshot} toggle={toggle} />} />
}

/** A message's voice note, at the top of its bubble: the play button, the progress bar and the clock on one row. */
export function VoiceNotePlayer({ entry, file, menu }: { entry: Entry; file: SharedFile; menu: MessageMenu }) {
  const tr = useTr()
  const { snapshot, toggle, seek } = useSharedAudio(file, entry.id)
  const stop = useFileStop(entry, file, menu, snapshot, toggle, seek)
  return <>
    <div className="voice-note" {...stop.props} aria-label={`${tr('Voice note')}, ${stop.detail}`}>
      <HStack gap={10} aria-hidden>
        <AudioIcon snapshot={snapshot} toggle={toggle} />
        <AudioProgress snapshot={snapshot} seek={seek} />
        <Text as="div" size="caption2" tone={stop.failed ? 'danger' : 'secondary'} className="file-card-detail">{stop.detail}</Text>
      </HStack>
    </div>
    {stop.overlays}
  </>
}

/**
 * One screen-reader and keyboard stop, as on the phones: the card reads its name and caption, a click, Enter or
 * Space does its first action, the arrow keys move a voice note's playhead, and its menu (right-click, Shift-F10,
 * VoiceOver's Show menu) offers all of them, then the message's own (Reply, Copy, reactions).
 * The buttons and bar inside are for the pointer only.
 */
function FileCard({ entry, file, menu, audio, toggle, seek, icon, onPreview }: {
  entry: Entry; file: SharedFile; menu: MessageMenu; audio?: AudioSnapshot; toggle?: () => void; seek?: (seconds: number) => void; icon?: React.ReactNode; onPreview?: (file: SharedFile) => void
}) {
  const store = useStore()
  const cardRef = useRef<HTMLDivElement>(null)
  const stop = useFileStop(entry, file, menu, audio, toggle, seek, onPreview)
  const canPreview = Boolean(
    onPreview && (showsAsImage(file) || canOpenAttachmentPreview({ plugins: store.plugins, computerId: store.computer.id, fileName: file.name })),
  )
  const previewCard = Boolean(!showsAsImage(file) && !audio && canPreview)
  const snippet = useFilePreviewSnippet({
    cardRef,
    cacheKey: `shared:${file.sha256 || file.id}`,
    fileName: file.name,
    size: file.size,
    enabled: previewCard,
    readBytes: () => store.sharedFileData(file, entry.id),
  })
  const downloadBtn = (
    <IconButtonBase
      title={downloadAction(stop.state)}
      icon={stop.busy ? 'xmark' : 'arrow.down.to.line'}
      size={36}
      tabIndex={-1}
      onClick={(event) => {
        event.stopPropagation()
        stop.download()
      }}
    />
  )
  return <>
    <div
      ref={cardRef}
      className={previewCard ? 'file-card file-preview-card' : 'file-card'}
      {...stop.props}
      aria-label={`${file.name}, ${stop.detail}`}
    >
      {previewCard ? (
        <FilePreviewCardSurface
          fileName={file.name}
          sizeLabel={byteCount(file.size)}
          iconName={attachmentSymbol(file.name)}
          detail={stop.detail}
          failed={stop.failed}
          snippet={snippet}
          trailing={downloadBtn}
        />
      ) : (
        <VStack gap={12} aria-hidden>
          {showsAsImage(file) ? <ImageContextMenu source={stop.image} menu={menu} className="file-card-image-menu">
            <button className="file-card-image" tabIndex={-1} onClick={onPreview ? () => onPreview(file) : stop.view}>
              <AttachmentImage source={stop.image} fit="thumbnail" />
            </button>
          </ImageContextMenu> : null}
          <HStack gap={12}>
            {icon ?? <Icon name={attachmentSymbol(file.name)} size={24} color="var(--secondary)" />}
            <VStack grow>
              <Text as="div" size="subheadline" weight="semibold" truncate title={file.name}>{file.name}</Text>
              <Text as="div" size="caption2" tone={stop.failed ? 'danger' : 'secondary'} className="file-card-detail">{stop.detail}</Text>
              {audio && seek ? <AudioProgress snapshot={audio} seek={seek} /> : null}
            </VStack>
            {downloadBtn}
          </HStack>
        </VStack>
      )}
    </div>
    {stop.overlays}
  </>
}

/** A shared file's keyboard and screen-reader stop: its caption, its actions with their menu, and the picture viewer. */
function useFileStop(entry: Entry, file: SharedFile, message: MessageMenu, audio?: AudioSnapshot, toggle?: () => void, seek?: (seconds: number) => void, onPreview?: (file: SharedFile) => void) {
  const store = useStore()
  const tr = useTr()
  const state = store.fileDownloads.states.get(file.id)
  const busy = state?.kind === 'downloading'
  const [viewing, setViewing] = useState(false)
  const menu = useContextMenu()
  const image: ImageSource = { file, entryId: entry.id }
  const view = () => setViewing(true)
  const [previewing, setPreviewing] = useState(false)
  const download = () => store.fileDownloads.toggle(store.client, entry.id, file)
  // A document opens the preview only when this computer can show it (natively, or through a plugin that claims it),
  // falling back to the built-in FilePreview sheet when preview metadata is stamped.
  const workbenchPreview = onPreview && (showsAsImage(file) || canOpenAttachmentPreview({ plugins: store.plugins, computerId: store.computer.id, fileName: file.name }))
    ? () => onPreview(file)
    : undefined
  const preview = workbenchPreview ?? (file.preview ? () => setPreviewing(true) : undefined)
  const actions = () => cardActions({ state, audio, toggle, view: showsAsImage(file) ? (workbenchPreview ?? view) : undefined, preview, download })
  const onKeyDown = (e: React.KeyboardEvent<HTMLDivElement>) => {
    if (e.target !== e.currentTarget) return
    const action = cardKeyAction(e, menu.open, seek ? audio : undefined)
    if (!action) return
    e.preventDefault()
    if (action.kind === 'seek') seek?.(action.seconds)
    else if (action.kind === 'first') actions()[0].action?.()
    else {
      const { left, bottom } = e.currentTarget.getBoundingClientRect()
      menu.openAt({ x: left, y: bottom })
    }
  }
  return {
    state,
    busy,
    failed: state?.kind === 'failed' || audio?.phase === 'failed',
    detail: cardDetail(state, file, audio, tr),
    image,
    view,
    download,
    props: {
      role: 'button',
      tabIndex: 0,
      draggable: true,
      onDragStart: (e: React.DragEvent<HTMLDivElement>) => {
        e.preventDefault()
        e.dataTransfer.effectAllowed = 'copy'
        void prepareAndStartFileDrag(`shared:${file.sha256}`, () =>
          prepareSharedDragSource((f, eid) => store.sharedFileData(f, eid), file, entry.id),
        ).catch(() => undefined)
      },
      onClick: (e: React.MouseEvent) => clickRunsFirstAction(e.target as Element) && actions()[0].action?.(),
      onKeyDown,
      onContextMenu: menu.onContextMenu,
    },
    overlays: <>
      <AnchoredMenu open={menu.open} onClose={menu.close} point={menu.point} reactions={message.reactions}
        items={() => [...actions(), ...withDivider([...(showsAsImage(file) ? imageCopyItems(store, image) : []), ...message.items()])]} />
      {file.preview ? <FilePreview entryId={entry.id} file={file} open={previewing} close={() => setPreviewing(false)} /> : null}
      <AttachmentViewer
        source={viewing ? image : null}
        close={() => setViewing(false)}
        menu={message}
        actions={<ViewerDownloadButton entry={entry} file={file} />}
        note={state ? <Text as="div" size="caption2" tone={state.kind === 'failed' ? 'danger' : 'secondary'} role={state.kind === 'failed' ? 'alert' : 'status'} className="attachment-viewer-note">{downloadDetail(state, file)}</Text> : undefined}
      />
    </>,
  }
}

/** The card menu's items after its own: the first one starts a new group. */
function withDivider(items: MenuItem[]) {
  return items.map((item, i) => i === 0 ? { ...item, divider: true } : item)
}

/** Saves a shared file (or stops that) beside the close button of its full-size picture; reported once the save ends, a cancel says nothing. */
function ViewerDownloadButton({ entry, file }: { entry: Entry; file: SharedFile }) {
  const store = useStore()
  const state = store.fileDownloads.states.get(file.id)
  const busy = state?.kind === 'downloading'
  const start = async () => {
    if (busy) return store.fileDownloads.cancel(file.id)
    const outcome = await store.fileDownloads.save(store.client, entry.id, file)
    if (outcome !== 'cancelled') analytics.track(imageActionEvent('download', 'viewer', outcome === 'failed' ? 'transfer' : undefined))
  }
  return <IconButtonBase title={downloadAction(state)} icon={busy ? 'xmark' : 'arrow.down.to.line'} size={28} onClick={() => void start()} />
}

/** The play/pause button, or the spinner while the sound comes over, in the file icon's 24 px slot. */
function AudioIcon({ snapshot, toggle }: { snapshot: AudioSnapshot; toggle: () => void }) {
  return <div className="file-card-play">
    {snapshot.phase === 'loading'
      ? <Spinner size={18} />
      : <IconButtonBase title={snapshot.phase === 'playing' ? 'Pause' : 'Play'} icon={snapshot.phase === 'playing' ? 'pause.circle' : 'play.circle'} size={36} tabIndex={-1} onClick={toggle} />}
  </div>
}

/** The bar beside or under the caption: how much of a loaded voice note has played; click or drag it to move there. */
function AudioProgress({ snapshot, seek }: { snapshot: AudioSnapshot; seek: (seconds: number) => void }) {
  if (snapshot.duration <= 0) return null
  return <input type="range" className="file-card-progress" tabIndex={-1} min={0} max={snapshot.duration} step="any"
    value={snapshot.elapsed} style={{ '--played': snapshot.elapsed / snapshot.duration } as React.CSSProperties}
    onChange={(e) => seek(Number(e.target.value))} />
}
