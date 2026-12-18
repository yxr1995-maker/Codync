import assert from 'node:assert/strict'
import { test } from 'node:test'
import { closeView, DEFAULT_PANEL, isPlanTab, isThreadTab, MULTI_VIEWS, multiTabs, multiView, nextSharedLayout, panelLayout, PANEL_VIEWS, planTab, previewAddress, showChooser, showView, storedPanelLayout, threadTab, toggleSplit, type PanelLayout } from './panel-layout.ts'

const one: PanelLayout = [{ tabs: ['details', 'memory', 'settings'], shown: 'memory' }]

test('a view has one tab: shown where it is, opened where asked, and gone from the other pane', () => {
  assert.deepEqual(showView(one, 'settings'), [{ tabs: ['details', 'memory', 'settings'], shown: 'settings' }])
  assert.deepEqual(showView(one, 'library'), [{ tabs: ['details', 'memory', 'settings', 'library'], shown: 'library' }], 'a new tab goes last')
  const two = toggleSplit(one)
  assert.deepEqual(two[1], { tabs: [], shown: null }, 'the new pane starts on its chooser')
  const moved = showView(two, 'memory', 1)
  assert.deepEqual(moved, [{ tabs: ['details', 'settings'], shown: 'settings' }, { tabs: ['memory'], shown: 'memory' }], 'the tab beside it takes its place above')
  assert.deepEqual(showView(moved, 'memory'), moved, 'asked for without a pane, it shows where its tab is')
  assert.deepEqual(toggleSplit(moved), [{ tabs: ['details', 'settings', 'memory'], shown: 'settings' }], 'joined, one pane holds every tab')
})

test('Preview is a multi view with a unique shortcut', () => {
  const preview = PANEL_VIEWS.find((v) => v.id === 'preview')
  assert.deepEqual(preview, { id: 'preview', label: 'Preview', icon: 'doc.richtext', key: 'p' })
  assert.equal(PANEL_VIEWS.filter((v) => v.key === preview?.key).length, 1)
  assert.equal((MULTI_VIEWS as readonly string[]).includes('preview'), true)
  assert.equal(multiView('preview:k3x9'), 'preview')
  assert.equal(multiView('preview'), null, 'the bare view is never a tab')
})

test('a browser or terminal picked opens a new tab each time', () => {
  const first = showView(one, 'terminal')
  const second = showView(first, 'terminal')
  const [a, b] = second[0]!.tabs.slice(3)
  assert.ok(a && b && a !== b, 'two tabs')
  assert.equal(multiView(a), 'terminal')
  assert.equal(second[0]!.shown, b, 'the new one shows')
  assert.deepEqual(showView(second, a), [{ tabs: second[0]!.tabs, shown: a }], 'its tab shows it again')
  assert.equal(multiView('thread:t1'), null)
  assert.deepEqual(panelLayout([{ tabs: ['terminal', a], shown: a }], () => true), [{ tabs: [a], shown: a }], 'a bare view is no tab')
  const views = (tab: string) => ['details', 'browser', 'terminal'].includes(tab)
  assert.deepEqual(toggleSplit(panelLayout(second, views)), [{ tabs: ['details', a, b], shown: b }, { tabs: [], shown: null }], 'kept with their view, split')
  assert.deepEqual(multiTabs(['details', a, 'browser:x1', b]).map((t) => [t.view, t.n]), [['terminal', 1], ['browser', 1], ['terminal', 2]], 'numbered per view')
})

test('two files opened as preview tabs coexist with settings, details and library, including split panes', () => {
  const a = showView(one, 'preview')[0]!.shown!
  const b = showView(showView(one, 'preview'), 'preview')[0]!.shown!
  assert.ok(a.startsWith('preview:') && b.startsWith('preview:') && a !== b)
  const opened = showView(showView(one, 'library'), 'preview')
  assert.equal(opened[0]!.tabs.length, 5, 'library and one preview tab share the pane')

  const two = toggleSplit(showView(one, 'library'))
  const moved = showView(two, 'preview', 1)
  assert.deepEqual(moved, [{ tabs: ['details', 'memory', 'settings', 'library'], shown: 'library' }, { tabs: [moved[1]!.shown!], shown: moved[1]!.shown! }])
  assert.deepEqual(showView(moved, 'settings', 1), [{ tabs: ['details', 'memory', 'library'], shown: 'library' }, { tabs: [moved[1]!.shown!, 'settings'], shown: 'settings' }], 'preview and settings sit in one pane')
  assert.deepEqual(closeView(moved, 1, moved[1]!.shown!), [{ tabs: ['details', 'memory', 'settings', 'library'], shown: 'library' }, { tabs: [], shown: null }])
  assert.deepEqual(panelLayout(moved, (t) => t === 'preview' || ['details', 'memory', 'settings', 'library'].includes(t)), [
    { tabs: ['details', 'memory', 'settings', 'library'], shown: 'library' },
    { tabs: [], shown: null },
  ], 'stored preview tabs never survive a remount')
})

test('a stored layout drops every session-only preview tab, including legacy values', () => {
  const legacy = [
    { tabs: ['details', 'preview:old1', 'memory'], shown: 'preview:old1' },
    { tabs: ['preview:old2', 'settings'], shown: 'preview:old2' },
  ]
  assert.deepEqual(storedPanelLayout(legacy), [
    { tabs: ['details', 'memory'], shown: null },
    { tabs: ['settings'], shown: null },
  ], 'restarting never rebuilds a preview tab from localStorage')
})

test('a plan thread keeps its own plan and side chat through shared layout commits', () => {
  const layout: PanelLayout = [{ tabs: ['plan', 'chat'], shown: 'plan' }]
  assert.deepEqual(storedPanelLayout(layout), layout)
  assert.deepEqual(nextSharedLayout(layout, showView(layout, 'chat')), [{ tabs: ['plan', 'chat'], shown: 'chat' }])
  assert.deepEqual(nextSharedLayout(layout, showView(layout, 'preview')), layout)
})

test('a session preview keeps the shared tab shown while other views can still replace it', () => {
  const base: PanelLayout = [{ tabs: ['details', 'memory'], shown: 'memory' }]
  const preview = 'preview:abc'
  const effective = [{ tabs: ['details', 'memory', preview], shown: preview }]
  assert.deepEqual(nextSharedLayout(base, effective), base, 'choosing a preview must not blank another bot\'s shared view')
  const withMemory = showView(effective, 'memory')
  assert.deepEqual(nextSharedLayout(base, withMemory), [{ tabs: ['details', 'memory'], shown: 'memory' }], 'a shared view still wins when picked')
  const closedMemory = [{ tabs: ['details', preview], shown: preview }]
  assert.deepEqual(nextSharedLayout(base, closedMemory), [{ tabs: ['details'], shown: 'details' }], 'a closed shared tab falls back to its neighbor')
  const chooser = [{ tabs: ['details', 'memory', preview], shown: null }]
  assert.deepEqual(nextSharedLayout(base, chooser), [{ tabs: ['details', 'memory'], shown: null }], 'the chooser is itself a shared state')
})

test('split and unsplit keep the shared shown tab while a preview is active', () => {
  const base: PanelLayout = [{ tabs: ['details'], shown: 'details' }, { tabs: ['settings'], shown: 'settings' }]
  const effective = [{ tabs: ['details'], shown: 'details' }, { tabs: ['settings', 'preview:abc'], shown: 'preview:abc' }]
  assert.deepEqual(nextSharedLayout(base, toggleSplit(effective)), [{ tabs: ['details', 'settings'], shown: 'details' }])
})

test('closing the tab shown shows its neighbor, then the chooser', () => {
  assert.deepEqual(closeView(one, 0, 'details'), [{ tabs: ['memory', 'settings'], shown: 'memory' }])
  assert.deepEqual(closeView(one, 0, 'memory'), [{ tabs: ['details', 'settings'], shown: 'settings' }])
  const last = closeView(closeView(one, 0, 'memory'), 0, 'settings')
  assert.deepEqual(last, [{ tabs: ['details'], shown: 'details' }])
  assert.deepEqual(closeView(last, 0, 'details'), [{ tabs: [], shown: null }])
  assert.deepEqual(showChooser(one, 0), [{ tabs: ['details', 'memory', 'settings'], shown: null }])
})

test('a stored layout is drawn only as far as it makes sense', () => {
  const known = ['details', 'memory', 'settings']
  const views = (t: string) => known.includes(t)
  assert.deepEqual(panelLayout(null, views), [{ tabs: [], shown: null }], 'nothing stored: one pane on its chooser')
  assert.deepEqual(panelLayout([{ tabs: ['memory', 'library', 'memory'], shown: 'library' }, { tabs: ['memory', 'details'], shown: 'details' }, { tabs: ['settings'] }], views),
    [{ tabs: ['memory'], shown: null }, { tabs: ['details'], shown: 'details' }], 'unknown and repeated views go, and a third pane')
  assert.deepEqual(panelLayout([{ tabs: 'x' }], views), DEFAULT_PANEL)
})

test('a thread opens as a tab, and its tab goes with it', () => {
  const tab = threadTab('t1')
  const opened = showView([{ tabs: ['details'], shown: 'details' }], tab)
  assert.deepEqual(opened, [{ tabs: ['details', tab], shown: tab }])
  assert.deepEqual(panelLayout(opened, (t) => t === 'details' || t === tab), opened, 'its bot keeps it')
  assert.deepEqual(panelLayout(opened, (t) => t === 'details'), [{ tabs: ['details'], shown: 'details' }], 'gone, its pane shows the first tab')
})

test("a plan thread's plan opens as a tab beside its thread's, and goes with it", () => {
  const thread = threadTab('t1')
  const plan = planTab('t1')
  const opened = showView([{ tabs: [thread], shown: thread }], plan)
  assert.deepEqual(opened, [{ tabs: [thread, plan], shown: plan }])
  assert.deepEqual(panelLayout(opened, (t) => t === thread || t === plan), opened, 'its bot keeps it')
  assert.deepEqual(panelLayout(opened, (t) => t === thread), [{ tabs: [thread], shown: thread }], 'gone, its pane shows the first tab')
  const keeps = (t: string) => isThreadTab(t) || isPlanTab(t) || t === 'details'
  assert.deepEqual(toggleSplit(panelLayout(opened, keeps)), [...opened, { tabs: [], shown: null }], 'it stays when the panel splits')
  assert.deepEqual(showView(panelLayout(opened, keeps), 'details'), [{ tabs: [thread, plan, 'details'], shown: 'details' }], 'and when another view opens')
  assert.deepEqual(storedPanelLayout(opened), opened, 'storedPanelLayout keeps plan tabs')
})

test('the browser shows web pages only, and never the app in itself', () => {
  const own = 'http://localhost:5173'
  assert.equal(previewAddress('localhost:3000', own), 'http://localhost:3000/')
  assert.equal(previewAddress(' example.com/docs ', own), 'https://example.com/docs')
  assert.equal(previewAddress('http://192.168.1.4:8080/x?y=1', own), 'http://192.168.1.4:8080/x?y=1')
  for (const refused of ['', 'file:///etc/passwd', 'javascript://x', 'codync-artifact://a/b', 'localhost:5173/index.html', 'http://localhost:5173', 'not a page'])
    assert.equal(previewAddress(refused, own), null, refused)
})
