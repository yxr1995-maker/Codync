// Build a self-contained macOS arm64 app without Xcode, from this worktree. Usage:
//   node tools/build-mac-self.mjs [--env=dev|main]   (default: dev)
//
// The native host is compiled here; the icon, screen helper and speech helper are copied read-only from the
// installed Codync.app (they need Xcode / a Developer ID to rebuild). Nothing in /Applications is written,
// and the running host on 19222 is never touched: Gate 2 starts a packaged app copy on separate
// port 19299 with its own process, CODYNC_HOME and Electron user data directory.
import { execFile, execFileSync, spawn } from 'node:child_process'
import { closeSync, copyFileSync, existsSync, lstatSync, mkdirSync, mkdtempSync, openSync, readFileSync, readdirSync, rmSync, statSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { dirname, join } from 'node:path'
import { fileURLToPath } from 'node:url'
import { parse } from 'yaml'

const root = join(dirname(fileURLToPath(import.meta.url)), '..')
const host = join(root, '../../host')
const installed = '/Applications/Codync.app'
const env = (process.argv.find((a) => a.startsWith('--env=')) ?? '--env=dev').slice('--env='.length)
if (!['dev', 'main'].includes(env)) throw new Error(`unknown environment ${env}; use --env=dev or --env=main`)

const run = (cmd, args, opts = {}) => {
  console.log(`$ ${cmd} ${args.join(' ')}`)
  execFileSync(cmd, args, { cwd: root, stdio: 'inherit', ...opts })
}
const out = (cmd, args, opts = {}) => {
  const { allowFail = false, ...spawnOpts } = opts
  try {
    return execFileSync(cmd, args, { cwd: root, encoding: 'utf8', ...spawnOpts }).trim()
  } catch (e) {
    if (allowFail) return ''
    throw e
  }
}
// Fork versions: the local exact git tag vX.Y.Z-fork.a.b.c is the source of truth (CODYNC_FORK_VERSION overrides it).
// Only a fork tag / override activates the strict tag-package-host check, so untagged upstream branches are untouched.
const repoRoot = join(root, '../..')
const forkPattern = /^\d+\.\d+\.\d+-fork\.\d+\.\d+\.\d+$/
const tagRaw = process.env.CODYNC_FORK_VERSION?.trim()
  ? process.env.CODYNC_FORK_VERSION.trim().replace(/^v/, '')
  : out('git', ['describe', '--tags', '--exact-match'], { cwd: repoRoot, allowFail: true }).replace(/^v/, '')
const forkVersion = forkPattern.test(tagRaw) ? tagRaw : null
const desktopPkg = JSON.parse(readFileSync(join(root, 'package.json'), 'utf8'))
const cargoToml = readFileSync(join(host, 'Cargo.toml'), 'utf8')
const cargoVersion = /^\[package\][\s\S]*?^version = "([^"]+)"/m.exec(cargoToml)?.[1]
if (tagRaw.startsWith('2.') && tagRaw.includes('-fork.') && !forkVersion) {
  throw new Error(`invalid fork version ${tagRaw}: expected X.Y.Z-fork.a.b.c`)
}
if (forkVersion && (desktopPkg.version !== forkVersion || cargoVersion !== forkVersion)) {
  throw new Error(`fork version ${forkVersion} does not match desktop ${desktopPkg.version} / host ${cargoVersion}`)
}
console.log(`$ fork version ${forkVersion ?? 'none (untagged branch)'}: desktop=${desktopPkg.version} host=${cargoVersion}`)

const native = join(root, 'build/native')

// Everything this script writes is under the worktree. The outputs it makes are removed on exit so
// `git status -uall` is empty again (the build is a check, not an artifact) — but only what this run
// created: a `build`, `dist` or `out` that was there before is left alone.
const outputs = [join(root, 'build'), join(root, 'dist'), join(root, 'out'), join(root, 'resources/account-config.json')]
const preexisting = new Set(outputs.filter((p) => existsSync(p)))
const cleanup = () => {
  for (const p of outputs) if (!preexisting.has(p)) rmSync(p, { recursive: true, force: true })
}
process.on('exit', cleanup)

// 1. Native host: arm64 only, pinned toolchain via rustup, no CARGO_TARGET_DIR exported.
if (process.platform !== 'darwin' || process.arch !== 'arm64') throw new Error('this script builds the arm64 host on macOS arm64 only')
mkdirSync(native, { recursive: true })
const cargo = out('rustup', ['which', 'cargo'], { cwd: host })
const rustc = out('rustup', ['which', 'rustc'], { cwd: host })
const profile = env === 'dev' ? 'dev-app' : 'release'
const target = 'aarch64-apple-darwin'
const envVars = { ...process.env, CODYNC_ENV: env, RUSTC: rustc }
delete envVars.CARGO_TARGET_DIR
console.log(`$ cargo build --profile ${profile} --target ${target} (${env})`)
execFileSync(cargo, ['build', '--profile', profile, '--manifest-path', join(host, 'Cargo.toml'), '--target', target], {
  cwd: host,
  stdio: 'inherit',
  env: envVars,
})
const builtHost = join(host, 'target', target, profile, 'codync-host')
copyFileSync(builtHost, join(native, 'codync-host'))

// 2. Read-only reuse of the pieces an installed app already ships (they need Xcode / a Developer ID to rebuild).
// The icon is the installed app's icns: electron-builder's own config names an Icon Composer `.icon` that
// only Xcode produces, so the builder config below points at the icns instead.
mkdirSync(native, { recursive: true })
copyFileSync(join(installed, 'Contents/Resources/icon.icns'), join(native, 'icon.icns'))
for (const [from, to] of [
  ['Contents/Resources/codync-speech', 'codync-speech'],
  ['Contents/Library/LoginItems/CodyncScreen.app', 'CodyncScreen.app'],
]) {
  const src = join(installed, from)
  if (!existsSync(src)) throw new Error(`the installed app has no ${from}; cannot self-build without Xcode`)
  cp(src, join(native, to))
}
function cp(src, dst) {
  // `cp -R src dst` copies *into* dst when dst is already a directory, nesting the app inside itself on every
  // rebuild and leaving the bundle unsealed for codesign. Start from nothing each time.
  rmSync(dst, { recursive: true, force: true })
  if (statSync(src).isDirectory()) execFileSync('cp', ['-Rp', src, dst], { stdio: 'inherit' })
  else copyFileSync(src, dst)
}

// 3. Account config for the variant, the renderer/main bundle, then a `--dir` package signed ad hoc.
// The builder config is the dev overlay (dir target, no notarization, no timestamp server) with the product
// name and appId of the chosen variant, so a `main` build is still Codync but is never signed by Apple.
run(process.execPath, [join(root, 'tools/account-config.mjs'), env])
run('npm', ['run', 'build'])
const base = parse(readFileSync(join(root, 'electron-builder.yml'), 'utf8'))
const dev = parse(readFileSync(join(root, 'electron-builder.dev.yml'), 'utf8'))
const isDev = env === 'dev'
const screenPlist = isDev ? 'com.pokai.Codync.dev.screen.plist' : 'com.pokai.Codync.screen.plist'
const screenPlistSrc = join(root, 'resources/mac', screenPlist)
if (!existsSync(screenPlistSrc)) throw new Error(`missing screen LaunchAgent plist at ${screenPlistSrc}`)
const config = {
  ...base,
  ...(isDev ? dev : {}),
  appId: isDev ? dev.appId : base.appId,
  productName: isDev ? dev.productName : base.productName,
  mac: {
    ...base.mac,
    ...(isDev ? dev.mac : {}),
    icon: join(native, 'icon.icns'),
    target: [{ target: 'dir', arch: ['arm64'] }],
    hardenedRuntime: false,
    notarize: false,
    timestamp: 'none',
    // The pieces copied from the installed app, and this build's own host.
    extraResources: [
      { from: join(native, 'codync-host'), to: 'codync-host' },
      { from: join(native, 'codync-speech'), to: 'codync-speech' },
    ],
    extraFiles: [
      { from: join(native, 'CodyncScreen.app'), to: 'Library/LoginItems/CodyncScreen.app' },
      { from: screenPlistSrc, to: `Library/LaunchAgents/${screenPlist}` },
    ],
  },
}
delete config.mac.signIgnore
delete config.dmg
const configFile = join(native, 'self-builder.cjs')
writeFileSync(configFile, `module.exports = ${JSON.stringify(config, null, 2)}\n`)
const builderEnv = { ...process.env, CSC_IDENTITY_AUTO_DISCOVERY: 'false', CSC_NAME: '' }
console.log('$ electron-builder --mac --dir --arm64 (ad hoc)')
execFileSync(join(root, 'node_modules/.bin/electron-builder'), ['--mac', '--dir', '--arm64', '--config', configFile], {
  cwd: root,
  stdio: 'inherit',
  env: builderEnv,
})
const appDir = join(root, 'dist/mac-arm64', `${config.productName}.app`)
const asar = join(appDir, 'Contents/Resources/app.asar')
run('codesign', ['--force', '--deep', '--sign', '-', '--timestamp=none', appDir])
const bundled = join(appDir, 'Contents/Resources/codync-host')

// ---------------- Gate 1: the package is whole, not just present ----------------
// The asar header is a nested JSON tree ({ files: { name: { files: … } } }), so a path is walked, not grepped.
console.log('\n[GATE 1] app.asar contents')
if (!existsSync(asar)) throw new Error(`Gate 1: no ${asar}`)
const bytes = readFileSync(asar)
// asar layout: 4 x u32 (pickle header size, header size, string length, JSON length), then the JSON at 16.
const headerJson = JSON.parse(bytes.subarray(16, 16 + bytes.readUInt32LE(12)).toString('utf8'))
const entry = (path) => path.split('/').reduce((node, part) => node?.files?.[part], headerJson)
for (const path of ['out/main/index.js', 'out/preload/index.js', 'out/renderer/index.html', 'package.json']) {
  if (!entry(path)) throw new Error(`Gate 1: app.asar is missing ${path}`)
  console.log(`  ok ${path}`)
}
if (!entry('node_modules/electron-updater')) throw new Error('Gate 1: app.asar node_modules is missing electron-updater')
console.log('  ok node_modules/electron-updater')
const bundledPlist = join(appDir, 'Contents/Library/LaunchAgents', screenPlist)
if (!existsSync(bundledPlist)) throw new Error(`Gate 1: app bundle is missing Library/LaunchAgents/${screenPlist}`)
console.log(`  ok Library/LaunchAgents/${screenPlist}`)
console.log('[GATE 1] PASS')

// ---------------- Gate 2: an Electron cold start on an isolated home, port and user data ----------------
// This starts the packaged app itself (not its bundled host), on port 19299 with a fresh CODYNC_HOME
// and Electron user data dir. The running app/host on 19222 stays untouched: only the app process we
// start (and its direct children) are signalled, never a process looked up by name/port.
console.log('\n[GATE 2] isolated Electron cold start')
const port = 19299
if (!out('lsof', ['-nP', '-tiTCP:' + port, '-sTCP:LISTEN'], { allowFail: true })) {
  console.log(`  ok port ${port} is free`)
} else {
  throw new Error(`Gate 2: port ${port} is already in use; refusing to start a second app there`)
}
const sandbox = mkdtempSync(join(tmpdir(), 'codync-self-'))
const userData = join(sandbox, 'user-data')
const stderrFile = join(sandbox, 'app.stderr.log')
const stderr = openSync(stderrFile, 'w')
const electron = join(appDir, 'Contents/MacOS', config.productName)
if (!existsSync(electron)) throw new Error(`Gate 2: no packaged app executable at ${electron}`)
const appEnv = {
  ...process.env,
  CODYNC_HOME: sandbox,
  CODYNC_ENV: env,
  CODYNC_PORT: String(port),
  CODYNC_SHOW_INACTIVE: '1',
}
for (const k of ['CODYNC_REMOTE_DEBUG', 'CODYNC_DEV_SIGN_IN_TICKET', 'CODYNC_CLERK_SECRET_KEY']) delete appEnv[k]
// The dev build sets its own userData under CODYNC_HOME (environment.ts); a main build has no such
// override, so the switch must keep Chromium's profile in the same sandbox. Neither may touch the
// installed app's data.
const expectedUserData = env === 'dev' ? join(sandbox, 'desktop') : userData
const appProc = spawn(electron, [`--user-data-dir=${userData}`], {
  env: appEnv,
  stdio: ['ignore', 'ignore', stderr],
})
let gate2 = 'FAIL'
let liveChildren = []
try {
  await new Promise((r) => setTimeout(r, 3500))
  const log = readFileSync(stderrFile, 'utf8')
  if (/Cannot find module|Uncaught Exception/.test(log)) throw new Error(`Gate 2: app stderr reports a failure:\n${log}`)
  if (appProc.exitCode !== null) throw new Error(`Gate 2: the app exited with ${appProc.exitCode}:\n${log}`)
  const pids = out('pgrep', ['-P', String(appProc.pid)], { allowFail: true })
  liveChildren = pids.split('\n').filter(Boolean).map(Number)
  console.log(`  ok 3s cold start: pid ${appProc.pid}, child pids ${liveChildren.join(',') || '(none)'}`)
  console.log(`  ok port ${port}, CODYNC_HOME=${sandbox}`)
  // The app must have written runtime data under the isolated home. Poll briefly so a slower first
  // launch isn't failed for being early; a pre-created empty directory would not pass this.
  let entries = []
  for (let i = 0; i < 24 && entries.length === 0; i++) {
    try { entries = readdirSync(expectedUserData) } catch {}
    if (entries.length === 0) await new Promise((r) => setTimeout(r, 250))
  }
  if (entries.length === 0) throw new Error(`Gate 2: the app wrote no runtime data under ${expectedUserData}`)
  console.log(`  ok userData written by the app: ${expectedUserData} (${entries.length} entries: ${entries.slice(0, 6).join(', ')})`)
  gate2 = 'PASS'
} finally {
  // Signal only the PID we spawned and its direct children, never a process found by name or port.
  const own = new Set([appProc.pid, ...liveChildren])
  for (const pid of own) {
    try { process.kill(pid, 'SIGTERM') } catch {}
  }
  closeSync(stderr)
}
if (gate2 !== 'PASS') throw new Error('Gate 2: FAILED')
console.log('[GATE 2] PASS')

// ---------------- Gate 3: the host runs and the app is signed ----------------
console.log('\n[GATE 3] host --version and codesign --verify')
const version = out(bundled, ['--version'])
if (!version) throw new Error('Gate 3: codync-host --version gave nothing')
console.log(`  ok codync-host --version: ${version}`)
run('codesign', ['--verify', '--deep', '--strict', appDir])
console.log('  ok codesign --verify --deep --strict')
console.log('[GATE 3] PASS')

const exportApp = process.env.CODYNC_EXPORT_APP?.trim()
if (exportApp) {
  rmSync(exportApp, { recursive: true, force: true })
  mkdirSync(dirname(exportApp), { recursive: true })
  run('ditto', [appDir, exportApp])
  console.log(`  ok exported verified app bundle to ${exportApp}`)
}

const appBytes = (() => {
  let total = 0
  const walk = (dir) => {
    for (const name of readdirSync(dir)) {
      const path = join(dir, name)
      const st = lstatSync(path)
      if (st.isDirectory()) walk(path)
      else if (st.isFile() || st.isSymbolicLink()) total += st.size
    }
  }
  walk(appDir)
  return total
})()
console.log(`\nApp size: ${(appBytes / 1024 / 1024).toFixed(1)} MiB (${appBytes} bytes)`)
console.log('\nAll gates passed. Build outputs are cleaned on exit (git status stays clean).')
