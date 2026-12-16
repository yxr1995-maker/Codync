import type { PreviewLayoutIssue } from '@shared/preview'

export interface RenderedPageLayoutMetric {
  page: number
  clientWidth: number
  scrollWidth: number
  clientHeight: number
  scrollHeight: number
  textLength: number
  lineCount: number
  hasMedia: boolean
  overflowingTables: number
}

/** Pure layout diagnostics over rendered paginated sheets (works for both DOCX sections and paged Markdown). */
export function evaluateRenderedPageMetrics(metrics: readonly RenderedPageLayoutMetric[]): PreviewLayoutIssue[] {
  const issues: PreviewLayoutIssue[] = []
  for (const m of metrics) {
    if (m.overflowingTables > 0 || m.scrollWidth > m.clientWidth + 4) {
      issues.push({
        severity: 'warning',
        page: m.page,
        code: 'horizontal_overflow',
        message: `Page ${m.page} overflows horizontally (${Math.max(0, Math.round(m.scrollWidth - m.clientWidth))}px).`,
      })
    }
    if (m.clientHeight > 0 && m.scrollHeight > m.clientHeight + 8) {
      issues.push({
        severity: 'warning',
        page: m.page,
        code: 'vertical_overflow',
        message: `Page ${m.page} content exceeds fixed page height by ${Math.round(m.scrollHeight - m.clientHeight)}px.`,
      })
    }
    if (metrics.length > 1 && m.textLength === 0 && !m.hasMedia) {
      issues.push({
        severity: 'warning',
        page: m.page,
        code: 'blank_page',
        message: `Page ${m.page} appears blank.`,
      })
    }
  }
  if (metrics.length > 1) {
    const last = metrics[metrics.length - 1]!
    if (last.textLength > 0 && last.lineCount <= 2 && last.textLength < 80) {
      issues.push({
        severity: 'warning',
        page: last.page,
        code: 'sparse_trailing_page',
        message: `Final page ${last.page} has only ${last.lineCount} short lines.`,
      })
    }
  }
  return issues
}

/** Collects DOM layout metrics from rendered `section.codync-docx` elements. */
export function inspectDocxDomPages(sections: readonly HTMLElement[]): PreviewLayoutIssue[] {
  const metrics: RenderedPageLayoutMetric[] = sections.map((section, idx) => {
    const text = (section.innerText || section.textContent || '').trim()
    const nonEmptyLines = text.split(/\r?\n/).filter((l) => l.trim().length > 0)
    const tables = [...section.querySelectorAll('table')]
    const sectionRect = section.getBoundingClientRect()
    const overflowingTables = tables.filter((tbl) => {
      const tr = tbl.getBoundingClientRect()
      return tbl.scrollWidth > section.clientWidth + 2 || (sectionRect.width > 0 && tr.right > sectionRect.right + 2)
    }).length
    const hasMedia = section.querySelector('img, svg, canvas') !== null
    return {
      page: idx + 1,
      clientWidth: section.clientWidth,
      scrollWidth: section.scrollWidth,
      clientHeight: section.clientHeight,
      scrollHeight: section.scrollHeight,
      textLength: text.length,
      lineCount: nonEmptyLines.length,
      hasMedia,
      overflowingTables,
    }
  })
  return evaluateRenderedPageMetrics(metrics)
}
