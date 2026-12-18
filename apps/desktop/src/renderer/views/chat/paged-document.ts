export interface PagedDocumentPage {
  page: number
  blocksHtml: string
  lineCount: number
}

const MAX_PAGE_WEIGHT = 44

function escapeHtml(text: string): string {
  return text
    .replace(/&/g, '&amp;')
    .replace(/</g, '&lt;')
    .replace(/>/g, '&gt;')
    .replace(/"/g, '&quot;')
    .replace(/'/g, '&#39;')
}

function renderInlineMarkdown(raw: string): string {
  let escaped = escapeHtml(raw)
  escaped = escaped.replace(/`([^`]+)`/g, '<code>$1</code>')
  escaped = escaped.replace(/\*\*([^*]+)\*\*/g, '<strong>$1</strong>')
  escaped = escaped.replace(/\*([^*]+)\*/g, '<em>$1</em>')
  return escaped
}

function estimateWeight(text: string, base: number): number {
  const wrapped = Math.max(1, Math.ceil(text.length / 42))
  return Math.max(base, wrapped)
}

function isTableSeparator(line: string): boolean {
  const trimmed = line.trim()
  return trimmed.startsWith('|') && trimmed.includes('-') && /^[|\s:-]+$/.test(trimmed)
}

function splitTableRow(line: string): string[] {
  return line.trim().replace(/^\|/, '').replace(/\|$/, '').split('|').map((cell) => cell.trim())
}

/** Splits Markdown or plain text into sanitized A4-proportioned HTML pages. */
export function buildPagedDocumentPages(rawText: string): PagedDocumentPage[] {
  const lines = rawText.replace(/\r\n/g, '\n').split('\n')
  const blocks: Array<{ html: string; weight: number; pageBreak?: boolean; lines: number }> = []

  let i = 0
  while (i < lines.length) {
    const line = lines[i]!
    const trimmed = line.trim()

    if (trimmed === '---pagebreak---' || trimmed === '\f') {
      blocks.push({ html: '', weight: 0, pageBreak: true, lines: 0 })
      i += 1
      continue
    }
    if (!trimmed) {
      i += 1
      continue
    }

    if (trimmed.startsWith('```')) {
      const codeLines: string[] = []
      i += 1
      while (i < lines.length && !lines[i]!.trim().startsWith('```')) {
        codeLines.push(lines[i]!)
        i += 1
      }
      if (i < lines.length) i += 1
      blocks.push({
        html: `<pre class="paged-doc-pre"><code>${escapeHtml(codeLines.join('\n'))}</code></pre>`,
        weight: Math.max(3, codeLines.length + 1),
        lines: Math.max(1, codeLines.length),
      })
      continue
    }

    if (trimmed.startsWith('|') && i + 1 < lines.length && isTableSeparator(lines[i + 1]!)) {
      const header = splitTableRow(trimmed)
      const rows: string[][] = []
      i += 2
      while (i < lines.length && lines[i]!.trim().startsWith('|')) {
        rows.push(splitTableRow(lines[i]!))
        i += 1
      }
      const cols = Math.max(header.length, ...rows.map((r) => r.length), 1)
      const thead = `<thead><tr>${Array.from({ length: cols }, (_, c) => `<th>${renderInlineMarkdown(header[c] ?? '')}</th>`).join('')}</tr></thead>`
      const tbody = `<tbody>${rows.map((row) => `<tr>${Array.from({ length: cols }, (_, c) => `<td>${renderInlineMarkdown(row[c] ?? '')}</td>`).join('')}</tr>`).join('')}</tbody>`
      blocks.push({
        html: `<table class="paged-doc-table">${thead}${tbody}</table>`,
        weight: Math.max(4, rows.length * 2 + 2),
        lines: rows.length + 1,
      })
      continue
    }

    if (trimmed.startsWith('# ')) {
      const body = trimmed.slice(2).trim()
      blocks.push({ html: `<h1>${renderInlineMarkdown(body)}</h1>`, weight: 4, lines: 1 })
      i += 1
      continue
    }
    if (trimmed.startsWith('## ')) {
      const body = trimmed.slice(3).trim()
      blocks.push({ html: `<h2>${renderInlineMarkdown(body)}</h2>`, weight: 3, lines: 1 })
      i += 1
      continue
    }
    if (trimmed.startsWith('### ')) {
      const body = trimmed.slice(4).trim()
      blocks.push({ html: `<h3>${renderInlineMarkdown(body)}</h3>`, weight: 2.5, lines: 1 })
      i += 1
      continue
    }
    if (/^[-*]\s+/.test(trimmed)) {
      const items: string[] = []
      let weight = 0
      while (i < lines.length && /^[-*]\s+/.test(lines[i]!.trim())) {
        const itemText = lines[i]!.trim().replace(/^[-*]\s+/, '')
        items.push(`<li>${renderInlineMarkdown(itemText)}</li>`)
        weight += estimateWeight(itemText, 1.4)
        i += 1
      }
      blocks.push({ html: `<ul>${items.join('')}</ul>`, weight, lines: items.length })
      continue
    }
    if (/^\d+\.\s+/.test(trimmed)) {
      const items: string[] = []
      let weight = 0
      while (i < lines.length && /^\d+\.\s+/.test(lines[i]!.trim())) {
        const itemText = lines[i]!.trim().replace(/^\d+\.\s+/, '')
        items.push(`<li>${renderInlineMarkdown(itemText)}</li>`)
        weight += estimateWeight(itemText, 1.4)
        i += 1
      }
      blocks.push({ html: `<ol>${items.join('')}</ol>`, weight, lines: items.length })
      continue
    }
    if (trimmed.startsWith('> ')) {
      const quoteText = trimmed.slice(2).trim()
      blocks.push({
        html: `<blockquote>${renderInlineMarkdown(quoteText)}</blockquote>`,
        weight: estimateWeight(quoteText, 2),
        lines: 1,
      })
      i += 1
      continue
    }

    blocks.push({
      html: `<p>${renderInlineMarkdown(trimmed)}</p>`,
      weight: estimateWeight(trimmed, 1.5),
      lines: 1,
    })
    i += 1
  }

  const pages: PagedDocumentPage[] = []
  let currentHtml: string[] = []
  let currentWeight = 0
  let currentLines = 0

  const flush = () => {
    if (currentHtml.length === 0 && pages.length > 0) return
    pages.push({
      page: pages.length + 1,
      blocksHtml: currentHtml.join('\n'),
      lineCount: currentLines,
    })
    currentHtml = []
    currentWeight = 0
    currentLines = 0
  }

  for (const block of blocks) {
    if (block.pageBreak) {
      flush()
      continue
    }
    if (currentWeight > 0 && currentWeight + block.weight > MAX_PAGE_WEIGHT) {
      flush()
    }
    currentHtml.push(block.html)
    currentWeight += block.weight
    currentLines += block.lines
  }
  if (currentHtml.length > 0 || pages.length === 0) {
    flush()
  }

  return pages
}

/** Builds a self-contained script-free A4 HTML document for Electron printToPDF export. */
export function buildPrintableDocumentHtml(params: { title: string; pages: readonly PagedDocumentPage[] }): string {
  const title = escapeHtml(params.title || 'Document')
  const sections = params.pages
    .map(
      (page) => `<section class="print-page">
  <div class="print-page-body">${page.blocksHtml}</div>
  <footer class="print-page-footer"><span>${title}</span><span>${page.page} / ${params.pages.length}</span></footer>
</section>`,
    )
    .join('\n')

  return `<!DOCTYPE html>
<html lang="zh-CN">
<head>
<meta charset="utf-8">
<title>${title}</title>
<style>
@page { size: A4; margin: 0; }
* { box-sizing: border-box; }
body { margin: 0; padding: 0; background: #ffffff; color: #18181b; font-family: -apple-system, BlinkMacSystemFont, "PingFang SC", "Helvetica Neue", Arial, sans-serif; font-size: 10.5pt; line-height: 1.65; }
.print-page { width: 210mm; min-height: 297mm; padding: 20mm 22mm 18mm; display: flex; flex-direction: column; justify-content: space-between; page-break-after: always; }
.print-page:last-child { page-break-after: auto; }
.print-page-body h1 { font-size: 18pt; margin: 0 0 10pt; font-weight: 700; }
.print-page-body h2 { font-size: 14pt; margin: 14pt 0 7pt; font-weight: 600; }
.print-page-body h3 { font-size: 11.5pt; margin: 11pt 0 5pt; font-weight: 600; }
.print-page-body p { margin: 0 0 8pt; }
.print-page-body ul, .print-page-body ol { margin: 0 0 8pt; padding-left: 18pt; }
.print-page-body blockquote { margin: 8pt 0; padding: 6pt 10pt; border-left: 3pt solid #cbd5e1; color: #52525b; background: #f8fafc; }
.print-page-body pre { background: #f4f4f5; padding: 8pt; border-radius: 4pt; font-size: 9pt; white-space: pre-wrap; }
.print-page-body table { width: 100%; border-collapse: collapse; margin: 8pt 0; font-size: 9.5pt; }
.print-page-body th, .print-page-body td { border: 1px solid #cbd5e1; padding: 5pt 7pt; text-align: left; }
.print-page-body th { background: #f8fafc; font-weight: 600; }
.print-page-footer { margin-top: 12pt; padding-top: 6pt; border-top: 1px solid #e4e4e7; display: flex; justify-content: space-between; font-size: 8.5pt; color: #71717a; }
</style>
</head>
<body>${sections}</body>
</html>`
}
