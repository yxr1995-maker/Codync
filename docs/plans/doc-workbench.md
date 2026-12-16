# Document Workbench Plan (文书工作台)

Incremental extension of Codync's existing Preview Workbench (`PreviewPanel`, `DocxPreviewStage`, `PreviewToolbar`, `PreviewWorkbench`), `sideAsk` (`#800`), and Host workspace API (`host/src/api/workspace.rs`) to complete five core document-authoring workflows without altering concurrency pools, group queues, or Codync's native UI language.

## 1. Reuse Baseline (v2.64.0)

- **Preview & Multi-Tab**: `PreviewWorkbench` (`apps/desktop/src/renderer/views/chat/preview-workbench.ts`), `PreviewPanel.tsx`, `PreviewToolbar.tsx`, `DocxPreviewStage.tsx` (with `docx-preview` paginated sheets, thumbnail rail, search, `pt`-coordinate annotations, and `docx-comments-drawer`).
- **Side-Ask (`#800`)**: `FloatingSideAskWindow.tsx`, `use-side-ask.ts`, `host/src/chat/side.rs` (`ask_read_only`).
- **Host Workspace Guards**: `resolve_preview_workspace_root`, `parse_workspace_rel_parts`, `resolve_existing_workspace_path`, `resolve_write_workspace_target`, atomic temp-file + `sync_all` + `rename` (`host/src/plugins/bridge.rs` & `host/src/api/workspace.rs`).

## 2. Five Incremental Capabilities

### 2.1 Local Editing & Targeted Rewrite (局部改稿)
- **Host**:
  - `previewWrite` (`workspace.rs`, `Caller::Local`): atomically writes UTF-8 text/Markdown/HTML/CSV/TSV workspace files with optional `baseSha256` optimistic check and automatic baseline snapshot capture in Host SQLite KV (`docrev.v1:<botId>:<hash>`).
  - `previewPatchDocx` (`docx_tools.rs`, `Caller::Local`): parses `.docx` `word/document.xml`, locates `<w:p>` by paragraph index (verifying expected text), preserves `<w:pPr>`, run styles (`<w:rPr>`), headers/footers, and tables, replaces only the target paragraph's text runs, records revision baseline, and writes back atomically.
  - `previewRead` for `.docx`: returns `paragraphs` (indexed editable summary), `comments` (`word/comments.xml`), and `revisions` (`<w:ins>` / `<w:del>` tracked changes) alongside base64 bytes.
- **Desktop**:
  - `PreviewPanel` adds an **Edit / Preview** mode for `document` (direct textarea with `⌘S` save & dirty indicator) and `.docx` (inline paragraph editor preserving all `.docx` styles/layout).
  - Text selection popover & context menu gain **Rewrite (局部改写)** beside `Annotation` and `Copy`: opens an inline rewrite popover backed by `sideAsk` (read-only context + focused excerpt), previews the proposed diff, and applies the replacement solely to the selected line range / `.docx` paragraph without regenerating the whole file.
  - `FloatingSideAskWindow` adds an **Apply to draft** action when a side-ask turn was anchored to an active editable draft excerpt.

### 2.2 Redline Diff & Revision Tracking (修订留痕)
- **Host**: Stores bounded text/paragraph snapshots in SQLite KV (`docrev.v1:...`, capped per file and total) on initial open, manual baseline save (`previewRevisionSave`), and before every `previewWrite` / `previewPatchDocx` / `previewTemplateFill`. Exposed via `previewRevisions` and `previewRevisionRestore`.
- **Desktop**:
  - Pure TypeScript word/line LCS diff engine (`doc-diff.ts`) powering a **Diff** toolbar toggle in `PreviewPanel` with red strikethrough deletions, green insertions, `+N / -M` counts, baseline selector, **Save baseline**, and **Restore**.
  - `PreviewToolbar` exposes a **Comments & Revisions** drawer toggle with badge count for `.docx` `comments` + tracked `revisions` (`w:ins` / `w:del`), and `DocxPreviewStage` enables `renderChanges: true` so Word tracked changes render on the white-paper stage too.

### 2.3 Fixed Template Straight-Fill & Layout Self-Check (固定模板直填 + 排版自检)
- **Host (`docx_tools.rs`)**:
  - `previewTemplateInspect`: scans `.docx` XML (`document.xml`, `header*.xml`, `footer*.xml`) coalescing split `<w:r>` runs inside `<w:p>` to discover `{{field}}`, `{field}`, `【field】`, and `[field]` placeholders plus table/header/footer summary.
  - `previewTemplateFill`: substitutes placeholder values across split XML runs while keeping `<w:pPr>`, `<w:rPr>`, headers, footers, and tables intact; writes target `.docx` atomically into the workspace.
  - `previewLayoutCheck`: inspects `.docx` structure (unfilled placeholders, wide tables, empty sections) and, when `soffice` is available, converts to PDF in a scratch dir to report actual page count, blank pages, and trailing orphan pages.
- **Desktop**:
  - **Template Fill** modal (`Dialog`/`Sheet`) in `PreviewPanel`: auto-lists detected placeholders, optionally drafts field values from chat context via `sideAsk`, picks output path, fills, and opens the result.
  - **Layout Check** panel/popover combines live DOM checks (`DocxPreviewStage` section overflow, table horizontal overflow, blank page, short trailing page) with Host `previewLayoutCheck` findings and click-to-jump page navigation.

### 2.4 Draft vs. Reference Isolation (底稿与素材隔离)
- **Model (`preview-workbench.ts`)**: `PreviewDocument` adds `role?: 'draft' | 'reference'`, persisted per `computerId:botId` (single Active Draft invariant per conversation; setting a new Active Draft demotes the previous one).
- **UI**:
  - Tab labels, `PreviewDocumentMenu`, and `PreviewToolbar` display clear `Draft (底稿)` vs `Reference · Read-only (参考素材·只读)` badges.
  - Reference documents enforce read-only protection (direct editing and write-back disabled with clear switch action), while supporting copy, annotation, and **Compare side-by-side (对照底稿/素材)** split stage inside `PreviewPanel`.

### 2.5 Paged Preview & Standardized Export (分页预览与规范导出)
- **Paged Preview**: `document` (Markdown/Text) adds a **Paged Paper** toggle rendering clean A4-proportioned paginated white sheets alongside line/edit mode; `.docx` keeps `DocxPreviewStage` paginated sheets.
- **Export**:
  - **Export `.docx`**: saves `.docx` directly or converts `.md`/`.txt` to structured OOXML `.docx` (`docx_tools::markdown_to_docx`) via native Save Dialog (`doc:saveFile` IPC).
  - **Export `.pdf`**: uses Host `previewExportPdf` (`soffice --headless --convert-to pdf` for `.docx` when available) with universal fallback to Electron main-process hidden `BrowserWindow` `webContents.printToPDF` (`doc:exportPdf` IPC) over sanitized print HTML, saved via native Save Dialog.

## 3. Verification Plan
- **Host**: Rust unit tests in `host/src/api/docx_tools.rs` & `host/src/api/workspace.rs`, plus `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`, `cargo test`.
- **Desktop**: `node --test` unit tests for `doc-diff.ts`, `preview-workbench.ts` role isolation, `docx-patch` / `paged-doc` / `l10n`, plus `npm run typecheck` and `npm run lint`.
- **Packaging & QA**: `build-mac-self.mjs --env=main` into `dist-doc-workbench/Codync.app`, `swap-latest-doc-workbench.sh --check`, real-app sandbox verification, and Auditor review.
