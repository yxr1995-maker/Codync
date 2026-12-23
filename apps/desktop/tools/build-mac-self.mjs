// Build a self-contained macOS arm64 app without Xcode, from this worktree. Usage:
//   node tools/build-mac-self.mjs [--env=dev|main]   (default: dev)
//
// The native host is compiled here; the icon, screen helper and speech helper are copied read-only from the
// installed Codync.app (they need Xcode / a Developer ID to rebuild). Nothing in /Applications is written,
// and the running host on 19222 is never touched: Gate 2 starts a packaged app copy on separate
// port 19299 with its own process, CODYNC_HOME and Electron user data directory.
import { execFile, execFileSync, spawn, spawnSync } from 'node:child_process'
import { createHash } from 'node:crypto'
import { chmodSync, closeSync, copyFileSync, existsSync, lstatSync, mkdirSync, mkdtempSync, openSync, readFileSync, readdirSync, rmSync, statSync, writeFileSync } from 'node:fs'
import { homedir, tmpdir } from 'node:os'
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

// Signing identity: explicit CODYNC_SIGN_IDENTITY wins and is fail-closed when absent from keychains; otherwise
// the local fork self-signed cert is auto-used when present; else fall back to ad-hoc (original untagged behavior).
const sha256Hex = (data) => createHash('sha256').update(data).digest('hex')
const fileSha256 = (path) => sha256Hex(readFileSync(path))
const loginKeychain = join(homedir(), 'Library/Keychains/login.keychain-db')
const localSignKeychain = join(homedir(), 'Library/Keychains/codync-local-fork-signing.keychain-db')
const localCertName = 'Codync Local Fork Code Signing'
const localKeychainPwFile = join(homedir(), '.config', 'codync-fork-signing', 'keychain-password')
const unlockLocalKeychain = () => {
  if (!existsSync(localSignKeychain) || !existsSync(localKeychainPwFile)) return false
  const pw = readFileSync(localKeychainPwFile, 'utf8').trim()
  execFileSync('security', ['unlock-keychain', '-p', pw, localSignKeychain], { stdio: ['ignore', 'ignore', 'pipe'] })
  return true
}
const identityLines = (kc) =>
  out('security', ['find-identity', '-p', 'codesigning', kc], { allowFail: true })
    .split('\n')
    .map((line) => /([0-9A-Fa-f]{40})\s+"([^"]+)"/.exec(line))
    .filter(Boolean)
    .map((m) => ({ sha1: m[1].toUpperCase(), label: m[2] }))
unlockLocalKeychain()
const kcCandidates = [...(existsSync(localSignKeychain) ? [localSignKeychain] : []), loginKeychain]
const explicitIdentity = process.env.CODYNC_SIGN_IDENTITY?.trim() || ''
let signer = null
if (explicitIdentity) {
  const all = kcCandidates.flatMap((kc) => identityLines(kc).map((i) => ({ ...i, keychain: kc })))
  const req = explicitIdentity.replace(/^v/, '')
  signer = all.find((i) => i.sha1.toLowerCase() === req.toLowerCase() || i.label === explicitIdentity)
  if (!signer) throw new Error(`CODYNC_SIGN_IDENTITY "${explicitIdentity}" was not found as a codesigning identity in keychains`)
} else {
  const localPemCheck = out('security', ['find-certificate', '-c', localCertName, '-p', loginKeychain], { allowFail: true })
  if (localPemCheck.includes('BEGIN CERTIFICATE')) {
    for (const kc of kcCandidates) {
      const hit = identityLines(kc).find((i) => i.label === localCertName)
      if (hit) { signer = { ...hit, keychain: kc }; break }
    }
  }
}
if (signer && signer.keychain === localSignKeychain) unlockLocalKeychain()
const certPemToDer = (pem) => {
  const m = /-----BEGIN CERTIFICATE-----\s*([A-Za-z0-9+/=\s]+?)\s*-----END CERTIFICATE-----/.exec(pem)
  if (!m) throw new Error('certificate PEM not found for selected signing identity')
  return Buffer.from(m[1].replace(/\s+/g, ''), 'base64')
}
let forkCertSha256 = null
let signKeychainArg = []
if (signer) {
  const pem = out('security', ['find-certificate', '-c', signer.label, '-p', signer.keychain])
  forkCertSha256 = sha256Hex(certPemToDer(pem))
  if (signer.keychain !== loginKeychain && signer.label === localCertName) {
    // Prefer the dedicated non-interactive signing keychain for codesign lookup; its leaf is byte-identical.
    signKeychainArg = ['--keychain', signer.keychain]
  }
  console.log(`$ signing identity ${signer.label} (SHA-1 ${signer.sha1}); leaf SHA-256 ${forkCertSha256}`)
} else {
  console.log('$ signing identity none: ad-hoc self-build without fork certificate pinning')
}

const leafShaOfSigned = (target) => {
  const tmp = mkdtempSync(join(tmpdir(), 'codync-leaf-'))
  try {
    const prefix = join(tmp, 'leaf')
    run('codesign', ['-d', `--extract-certificates=${prefix}`, target])
    const leafFile = `${prefix}0`
    if (!existsSync(leafFile)) throw new Error(`no signing certificate embedded in ${target}`)
    return fileSha256(leafFile)
  } finally {
    rmSync(tmp, { recursive: true, force: true })
  }
}
const signOne = (target, identifier) => {
  const args = [...signKeychainArg, '--force', '--sign', signer ? signer.sha1 : '-']
  if (identifier) args.push('--identifier', identifier)
  args.push('--timestamp=none', target)
  run('codesign', args)
}
const parseCodesignInfo = (target) => {
  const r = spawnSync('codesign', ['-d', '--verbose=4', target], { encoding: 'utf8' })
  const info = {}
  for (const line of (r.stderr || '').split('\n')) {
    const idx = line.indexOf('=')
    if (idx > 0) info[line.slice(0, idx).trim()] = line.slice(idx + 1).trim()
  }
  return info
}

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
if (forkCertSha256) envVars.CODYNC_FORK_SIGNING_CERT_SHA256 = forkCertSha256
else delete envVars.CODYNC_FORK_SIGNING_CERT_SHA256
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
for (const [from, to] of [['Contents/Resources/codync-speech', 'codync-speech']]) {
  const src = join(installed, from)
  if (!existsSync(src)) throw new Error(`the installed app has no ${from}; cannot self-build without Xcode`)
  cp(src, join(native, to))
}
// CodyncScreen.app is compiled from apps/screen-macos with swiftc (Command Line Tools has Swift 6.4.2).
// Read-only reuse from the installed screen bundle: cua-driver (never re-signed), icons and resources.
const isDev = env === 'dev'
const screenName = isDev ? 'CodyncDevScreen' : 'CodyncScreen'
const screenBundleId = isDev ? 'com.pokai.Codync.dev.screen' : 'com.pokai.Codync.screen'
const srcScreen = join(installed, 'Contents/Library/LoginItems', 'CodyncScreen.app')
const srcCua = join(srcScreen, 'Contents/Helpers/cua-driver')
if (!existsSync(srcCua)) throw new Error(`the installed app has no ${srcCua}`)
const srcCuaSha = fileSha256(srcCua)
const screenBuild = join(native, `${screenName}.app`)
rmSync(screenBuild, { recursive: true, force: true })
for (const sub of ['Contents/MacOS', 'Contents/Frameworks', 'Contents/Helpers', 'Contents/Resources']) {
  mkdirSync(join(screenBuild, sub), { recursive: true })
}
cp(srcCua, join(screenBuild, 'Contents/Helpers/cua-driver'))
chmodSync(join(screenBuild, 'Contents/Helpers/cua-driver'), 0o755)
if (fileSha256(join(screenBuild, 'Contents/Helpers/cua-driver')) !== srcCuaSha) throw new Error('cua-driver changed during copy')
for (const rel of ['Contents/PkgInfo', 'Contents/Resources/AppIcon.icns', 'Contents/Resources/Assets.car', 'Contents/Resources/cua-driver.LICENSE']) {
  const src = join(srcScreen, rel)
  if (existsSync(src)) cp(src, join(screenBuild, rel))
}
// swiftc needs WebRTC's Clang module map (stripped from shipped bundles); take the exact pinned stasel/WebRTC xcframework.
const projectYml = readFileSync(join(repoRoot, 'apps/project.yml'), 'utf8')
const webrtcPin = /WebRTC:\s*\n\s*url:[^\n]+\n\s*exactVersion:\s*"?([\d.]+)"?/.exec(projectYml)?.[1]
const artifactsDir = join(homedir(), 'Library/Caches/org.swift.swiftpm/artifacts')
const spmZip = readdirSync(artifactsDir).filter((n) => n.includes('stasel_WebRTC') && webrtcPin && n.includes(webrtcPin.replace(/\./g, '_'))).sort().pop()
if (!spmZip) throw new Error(`no SwiftPM cached stasel/WebRTC ${webrtcPin} xcframework zip in ${artifactsDir}`)
const sdkDir = join(native, 'webrtc-sdk')
mkdirSync(sdkDir, { recursive: true })
run('/usr/bin/unzip', ['-q', '-o', join(artifactsDir, spmZip), 'WebRTC.xcframework/macos-x86_64_arm64/*'], { cwd: sdkDir })
const sdkParent = join(sdkDir, 'WebRTC.xcframework/macos-x86_64_arm64')
const sdkFramework = join(sdkParent, 'WebRTC.framework')
if (!existsSync(join(sdkFramework, 'Modules/module.modulemap'))) throw new Error('extracted WebRTC.framework lacks module.modulemap')
cp(sdkFramework, join(screenBuild, 'Contents/Frameworks/WebRTC.framework'))
// Drop development-only headers/modules from the bundle copy before signing; compile uses sdkParent.
for (const rel of ['Headers', 'Modules', 'Versions/A/Headers', 'Versions/A/Modules', 'Versions/Current/Headers', 'Versions/Current/Modules']) {
  rmSync(join(screenBuild, 'Contents/Frameworks/WebRTC.framework', rel), { recursive: true, force: true })
}
const infoObj = {
  CFBundleDevelopmentRegion: 'en',
  CFBundleDisplayName: isDev ? 'Codync Dev Screen' : 'Codync Screen',
  CFBundleExecutable: screenName,
  CFBundleIconFile: 'AppIcon',
  CFBundleIconName: 'AppIcon',
  CFBundleIdentifier: screenBundleId,
  CFBundleInfoDictionaryVersion: '6.0',
  CFBundleName: screenName,
  CFBundlePackageType: 'APPL',
  CFBundleShortVersionString: forkVersion ?? desktopPkg.version,
  CFBundleSupportedPlatforms: ['MacOSX'],
  CFBundleVersion: forkVersion ?? desktopPkg.version,
  CodyncDataFolder: isDev ? '.codync-dev' : '.codync',
  CodyncEnvironment: env,
  CodyncTeamID: '7FUM8A8H72',
  LSMinimumSystemVersion: '14.0',
  LSUIElement: true,
}
if (forkCertSha256) infoObj.CodyncForkSigningCertSHA256 = forkCertSha256
const screenJson = join(native, 'screen-info.json')
writeFileSync(screenJson, JSON.stringify(infoObj, null, 2))
run('plutil', ['-convert', 'xml1', '-o', join(screenBuild, 'Contents/Info.plist'), screenJson])
const swiftFiles = readdirSync(join(repoRoot, 'apps/screen-macos')).filter((f) => f.endsWith('.swift')).sort()
  .map((f) => join(repoRoot, 'apps/screen-macos', f))
run('/usr/bin/swiftc', ['-swift-version', '6', '-strict-concurrency=complete', '-O', '-target', 'arm64-apple-macosx14.0',
  '-F', sdkParent, '-Xlinker', '-rpath', '-Xlinker', '@executable_path/../Frameworks', ...swiftFiles, '-o',
  join(screenBuild, 'Contents/MacOS', screenName)])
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
      { from: screenBuild, to: `Library/LoginItems/${screenName}.app` },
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
const bundled = join(appDir, 'Contents/Resources/codync-host')
const bundledScreen = join(appDir, 'Contents/Library/LoginItems', `${screenName}.app`)
const cuaInBundle = join(bundledScreen, 'Contents/Helpers/cua-driver')
if (fileSha256(cuaInBundle) !== srcCuaSha) throw new Error('packaged cua-driver differs from installed cua-driver before signing')
// Remove stale _CodeSignature copied from the read-only source helper before sealing the rebuilt helper.
rmSync(join(bundledScreen, 'Contents/_CodeSignature'), { recursive: true, force: true })
const fwInBundle = join(bundledScreen, 'Contents/Frameworks/WebRTC.framework')
// Inside-out signing with no --deep on any containing bundle: cua-driver is never passed to codesign.
run('codesign', [...signKeychainArg, '--force', '--sign', signer ? signer.sha1 : '-', '--timestamp=none', fwInBundle])
signOne(join(bundledScreen, 'Contents/MacOS', screenName), screenBundleId)
signOne(bundledScreen, screenBundleId)
// Electron's nested frameworks/helpers were moved out of their original seal by packaging: re-seal each
// one individually (never --deep, never touching cua-driver or CodyncScreen.app from outside).
const electronFrameworksDir = join(appDir, 'Contents/Frameworks')
if (existsSync(electronFrameworksDir)) {
  for (const name of readdirSync(electronFrameworksDir).sort()) {
    if (name.endsWith('.framework') || name.endsWith('.app')) signOne(join(electronFrameworksDir, name), null)
  }
}
signOne(bundled, 'codync-host')
signOne(appDir, config.appId)
for (const target of [appDir, bundled, bundledScreen, cuaInBundle]) run('codesign', ['--verify', '--strict', target])
if (fileSha256(cuaInBundle) !== srcCuaSha) throw new Error('cua-driver signature/bytes were modified!')
if (signer) {
  for (const target of [appDir, bundled, bundledScreen]) {
    const leaf = leafShaOfSigned(target)
    if (leaf !== forkCertSha256) throw new Error(`leaf certificate SHA-256 mismatch on ${target}: ${leaf} != ${forkCertSha256}`)
  }
  const refCua = parseCodesignInfo(srcCua)
  const gotCua = parseCodesignInfo(cuaInBundle)
  if (refCua.TeamIdentifier !== gotCua.TeamIdentifier || (refCua.Authority || '') !== (gotCua.Authority || '')) {
    throw new Error('cua-driver Authority/TeamIdentifier differs from the installed baseline')
  }
  console.log(`  ok three components share leaf SHA-256 ${forkCertSha256}; cua-driver preserved (${srcCuaSha.slice(0, 16)}..., TeamIdentifier=${gotCua.TeamIdentifier || 'none'})`)
}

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
