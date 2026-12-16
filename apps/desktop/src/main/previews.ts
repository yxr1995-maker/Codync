import { app, BrowserWindow, dialog, ipcMain, protocol, type WebContents } from 'electron'
import { readFile, stat, writeFile } from 'node:fs/promises'
import { basename, join } from 'node:path'

/**
 * A shared PDF shown in the chat window (`docs/features/file-attachments.md`): served from `codync-preview://<file id>`,
 * an origin apart from the app's, kept in memory only while its sheet is open, and always typed as a PDF.
 */
export const PREVIEW_SCHEME = 'codync-preview'
const shown = new Map<string, Uint8Array>()

export const isPreviewURL = (url: string | undefined) => url?.startsWith(`${PREVIEW_SCHEME}:`) ?? false
export const previewing = () => shown.size > 0

function safeExportFilename(raw: string, fallbackExt: string): string {
  const leaf = basename(String(raw || '').trim()).replace(/[\x00-\x1f\\/:*?"<>|]/g, '_')
  if (!leaf) return `document.${fallbackExt}`
  return leaf.includes('.') ? leaf : `${leaf}.${fallbackExt}`
}

export function registerPreviews() {
  protocol.handle(PREVIEW_SCHEME, (request) => {
    const pdf = shown.get(new URL(request.url).hostname)
    if (!pdf) return new Response('', { status: 404 })
    return new Response(pdf as Uint8Array<ArrayBuffer>, { headers: { 'content-type': 'application/pdf' } })
  })
  ipcMain.handle('previews:show', (e, id: string, pdf: Uint8Array) => {
    if (!/^[0-9a-f-]{36}$/.test(id) || !(pdf instanceof Uint8Array)) throw new Error('Invalid preview')
    forgetWithPage(e.sender)
    shown.set(id, pdf)
    return `${PREVIEW_SCHEME}://${id}`
  })
  ipcMain.handle('previews:hide', (_e, id: string) => void shown.delete(id))
  ipcMain.handle('previews:saveBytes', async (e, filename: string, bytes: Uint8Array) => {
    if (!(bytes instanceof Uint8Array)) throw new Error('Invalid export payload')
    const window = BrowserWindow.fromWebContents(e.sender)
    if (!window) throw new Error('Window closed')
    const cleanName = safeExportFilename(filename, 'docx')
    const result = await dialog.showSaveDialog(window, {
      defaultPath: join(app.getPath('downloads'), cleanName),
      buttonLabel: 'Save',
    })
    if (result.canceled || !result.filePath) return { saved: false }
    await writeFile(result.filePath, bytes)
    return { saved: true, filename: basename(result.filePath) }
  })
  ipcMain.handle('previews:exportPdf', async (e, filename: string, html: string) => {
    if (typeof html !== 'string' || !html.trim()) throw new Error('Invalid print HTML')
    const window = BrowserWindow.fromWebContents(e.sender)
    if (!window) throw new Error('Window closed')
    const cleanName = safeExportFilename(filename, 'pdf').replace(/\.[^.]+$/, '') + '.pdf'
    const result = await dialog.showSaveDialog(window, {
      defaultPath: join(app.getPath('downloads'), cleanName),
      filters: [{ name: 'PDF', extensions: ['pdf'] }],
      buttonLabel: 'Export PDF',
    })
    if (result.canceled || !result.filePath) return { saved: false }

    const printWin = new BrowserWindow({
      show: false,
      width: 794,
      height: 1123,
      webPreferences: {
        sandbox: true,
        contextIsolation: true,
        nodeIntegration: false,
        javascript: false,
      },
    })
    try {
      await printWin.loadURL(`data:text/html;charset=utf-8,${encodeURIComponent(html)}`)
      const pdfBuffer = await printWin.webContents.printToPDF({
        printBackground: true,
        pageSize: 'A4',
        preferCSSPageSize: true,
      })
      await writeFile(result.filePath, pdfBuffer)
      return { saved: true, filename: basename(result.filePath) }
    } finally {
      if (!printWin.isDestroyed()) printWin.close()
    }
  })
  ipcMain.handle('previews:pickDocx', async (e) => {
    const window = BrowserWindow.fromWebContents(e.sender)
    if (!window) throw new Error('Window closed')
    const result = await dialog.showOpenDialog(window, {
      properties: ['openFile'],
      filters: [{ name: 'Word Document', extensions: ['docx'] }],
      buttonLabel: 'Import Template',
    })
    if (result.canceled || !result.filePaths.length) return null
    const filePath = result.filePaths[0]!
    const info = await stat(filePath)
    if (info.size > 16 * 1024 * 1024) {
      throw new Error('Selected .docx exceeds 16 MB limit')
    }
    const bytes = await readFile(filePath)
    return {
      filename: basename(filePath),
      dataBase64: bytes.toString('base64'),
    }
  })
}

const watched = new WeakSet<WebContents>()

/** A page that crashed or reloaded with a preview open never says it closed: its previews end with it. */
function forgetWithPage(contents: WebContents) {
  if (watched.has(contents)) return
  watched.add(contents)
  contents.on('did-navigate', () => shown.clear())
  contents.on('render-process-gone', () => shown.clear())
}
