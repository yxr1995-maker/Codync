import { promises as fs } from 'node:fs'
import { basename, join } from 'node:path'
import { fileURLToPath } from 'node:url'
import { app, clipboard, ipcMain, nativeImage } from 'electron'
import type { DragFileSource, PickedFile } from '../shared/ipc'
import { DragTempCache } from './drag-temp-cache'

// 16x16 solid accent PNG fallback so WebContents.startDrag never receives an empty icon.
const FALLBACK_DRAG_ICON = nativeImage.createFromBuffer(
  Buffer.from('iVBORw0KGgoAAAANSUhEUgAAABAAAAAQCAYAAAAf8/9hAAAAGUlEQVR4nGNQTX79nxLMMGrAqAGjBgwXAwBTenIf6qOsqQAAAABJRU5ErkJggg==', 'base64'),
)

export async function readFiles(paths: string[]) {
  const out: PickedFile[] = []
  for (const path of paths) {
    try {
      out.push({ name: basename(path), data: new Uint8Array(await fs.readFile(path)) })
    } catch (error) {
      console.error('files: could not read a picked file', error)
    }
  }
  return out
}

// Copied files on every platform (macOS's `public.file-url` included): `clipboard.read()` never lists the raw type.
const fileURLFormat = 'text/uri-list'

/** ⌘V with a copied file or image: the files it holds (the text field alone would paste a name). */
export async function readClipboardFiles() {
  const items = await clipboard.read()
  const urls: string[] = []
  for (const item of items) {
    if (item.types.includes(fileURLFormat)) {
      const text = await ((await item.getType(fileURLFormat)) as Blob).text()
      urls.push(...text.split(/\r?\n/).filter((l) => l.startsWith('file://')))
    }
  }
  if (urls.length) return readFiles(urls.map((u) => fileURLToPath(u.replace(/\0+$/, ''))))
  const out: PickedFile[] = []
  for (const item of items) {
    const image = item.types.find((t) => t === 'image/png' || t === 'image/jpeg')
    if (image && !item.types.includes('text/plain')) {
      const blob = (await item.getType(image)) as Blob
      out.push({ name: `pasted-${Math.floor(Date.now() / 1000)}.${image === 'image/png' ? 'png' : 'jpg'}`, data: new Uint8Array(await blob.arrayBuffer()) })
    }
  }
  return out
}

export function registerDragFiles() {
  const cache = new DragTempCache(join(app.getPath('temp'), 'codync-drag'))
  void cache.init().catch((err) => console.error('Failed to initialize drag temp cache', err))
  app.once('will-quit', () => {
    void cache.clear().catch((err) => console.error('Failed to clear drag temp cache', err))
  })

  ipcMain.handle('files:prepareTempForDrag', async (_event, source: DragFileSource) => {
    return cache.prepare(source)
  })

  ipcMain.handle('files:startDrag', async (event, dragId: string) => {
    if (event.sender.isDestroyed()) return false
    const entry = await cache.get(dragId)
    if (!entry || event.sender.isDestroyed()) return false
    let icon = FALLBACK_DRAG_ICON
    try {
      const fileIcon = await app.getFileIcon(entry.filePath, { size: 'normal' })
      if (!fileIcon.isEmpty()) icon = fileIcon
    // eslint-disable-next-line no-restricted-syntax -- fallback PNG icon guarantees WebContents.startDrag always gets a non-empty icon
    } catch {}
    if (event.sender.isDestroyed()) return false
    event.sender.startDrag({ file: entry.filePath, icon })
    return true
  })
}
