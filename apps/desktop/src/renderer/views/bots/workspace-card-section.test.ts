import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import { test } from 'node:test'

const source = readFileSync(new URL('./BotEditorView.tsx', import.meta.url), 'utf8')
const limits = readFileSync(new URL('./Limits.tsx', import.meta.url), 'utf8')
const controls = readFileSync(new URL('../../components/Controls.tsx', import.meta.url), 'utf8')
const css = readFileSync(new URL('../../components/controls.css', import.meta.url), 'utf8')

function workspaceSection(): string {
  const start = source.indexOf('<CardSection title="Workspace"')
  assert.notEqual(start, -1)
  const end = source.indexOf('</CardSection>', start)
  assert.notEqual(end, -1)
  return source.slice(start, end)
}

test('Workspace settings rows are direct CardSection children, not one horizontal row fragment', () => {
  const workspace = workspaceSection()

  assert.match(workspace, /<CardSection title="Workspace"/)
  assert.doesNotMatch(workspace, /\{!remote\s*\?\s*<>/)
  assert.doesNotMatch(workspace, /<\/\>\s*:\s*null\}/)

  assert.match(workspace, /\{!remote && store\.hasProjects \? \[/)
  assert.match(workspace, /\{!remote && !store\.hasProjects \? \(/)
  assert.match(limits, /saved\.maxThreads !== null/)
  assert.doesNotMatch(workspace, /saved\.maxThreads !== null/)
  assert.doesNotMatch(limits, /saved\.slowNearLimit !== null/)
  assert.match(limits, /saved\.pauseNearLimit !== null/)
  assert.match(workspace, /\{!remote && !store\.hasProjects && saved\?\.gitRepo/)

  assert.match(limits, /<ValueRow label="Threads at once"/)
  assert.match(limits, /className="field-box threads-input"/)
  assert.doesNotMatch(workspace, /<ValueRow label="Threads at once">/)
  assert.doesNotMatch(limits, /spec=\{SLOW\}/)
  assert.match(limits, /spec=\{PAUSE\}/)
  assert.match(workspace, /title="Worktree per thread"/)

  assert.match(controls, /const rows = Children\.toArray\(children\)/)
  assert.match(controls, /<div className="card-row">\{row\}<\/div>/)
  assert.match(css, /\.card-row\s*\{[^}]*display:\s*flex/)
  assert.match(css, /\.card-row\s*>\s*\*\s*\{[^}]*flex:\s*1/)
})
