import { execFileSync } from 'node:child_process'
import { cpSync, createReadStream, existsSync, mkdirSync, rmSync, statSync } from 'node:fs'
import { extname, join, resolve } from 'node:path'
import react from '@vitejs/plugin-react'
import { defineConfig } from 'electron-vite'
import type { Plugin } from 'vite'

// Fresh macOS checkouts must include SF Symbols without a separate manual icons step.
if (process.platform === 'darwin') {
  execFileSync('swift', [resolve('tools/export-symbols.swift')], { stdio: 'inherit' })
}

const PDFJS_VENDOR_SRC = resolve(__dirname, '../../plugins/pdf-annotator/ui/vendor')
const PDFJS_VENDOR_ENTRIES = ['pdf.min.mjs', 'pdf.worker.min.mjs', 'LICENSE-pdfjs.txt', 'cmaps', 'standard_fonts'] as const

const MIME_BY_EXT: Record<string, string> = {
  '.mjs': 'application/javascript; charset=utf-8',
  '.js': 'application/javascript; charset=utf-8',
  '.bcmap': 'application/octet-stream',
  '.pfb': 'application/octet-stream',
  '.ttf': 'application/octet-stream',
  '.otf': 'application/octet-stream',
  '.txt': 'text/plain; charset=utf-8',
}

/** Ships the offline pdfjs-dist@4.10.38 assets (including CJK cmaps & standard_fonts) inside out/renderer/vendor/pdfjs. */
function pdfjsVendorPlugin(): Plugin {
  return {
    name: 'codync-pdfjs-vendor',
    configureServer(server) {
      server.middlewares.use('/vendor/pdfjs', (req, res, next) => {
        const rawUrl = (req.url ?? '/').split('?')[0]
        const rel = decodeURIComponent(rawUrl).replace(/^\/+/, '')
        if (!rel || rel.includes('..')) {
          next()
          return
        }
        const candidate = resolve(PDFJS_VENDOR_SRC, rel)
        if (!candidate.startsWith(`${PDFJS_VENDOR_SRC}/`) || !existsSync(candidate) || !statSync(candidate).isFile()) {
          next()
          return
        }
        res.setHeader('Content-Type', MIME_BY_EXT[extname(candidate).toLowerCase()] ?? 'application/octet-stream')
        res.setHeader('Cache-Control', 'no-cache')
        createReadStream(candidate).pipe(res)
      })
    },
    closeBundle() {
      if (!existsSync(PDFJS_VENDOR_SRC)) {
        throw new Error(`Missing offline pdfjs vendor directory: ${PDFJS_VENDOR_SRC}`)
      }
      const outDir = resolve(__dirname, 'out/renderer/vendor/pdfjs')
      rmSync(outDir, { recursive: true, force: true })
      mkdirSync(outDir, { recursive: true })
      for (const entry of PDFJS_VENDOR_ENTRIES) {
        const src = join(PDFJS_VENDOR_SRC, entry)
        if (!existsSync(src)) {
          throw new Error(`Missing required pdfjs vendor asset: ${src}`)
        }
        cpSync(src, join(outDir, entry), { recursive: true, force: true })
      }
    },
  }
}

export default defineConfig({
  main: {},
  preload: {},
  renderer: {
    resolve: { alias: { '@shared': resolve('src/shared') } },
    server: { fs: { allow: [resolve('..')] } },
    plugins: [react(), pdfjsVendorPlugin()],
    // Readable function names in error reports; the files are local, so size doesn't matter.
    build: { minify: false },
  },
})
