import { expect, type Page } from '@playwright/test'
import { spawn, type ChildProcess } from 'node:child_process'
import { createWriteStream, existsSync, mkdtempSync, readFileSync, rmSync } from 'node:fs'
import { createServer } from 'node:net'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { fixtureCommand } from './fixture-command.ts'
import { api, echoAgent } from './sandbox.ts'

/**
 * A second computer for one test: this worktree's host run again, from a temporary folder of its own, joined to a
 * `private` network with the sandbox (what `host/tests/network_e2e.rs` does with two test hosts). Direct connections
 * only, so nothing leaves this Mac. It has the sandbox host's own isolation (no cloud, no system credential store,
 * the stand-in agent CLIs), so it touches neither the sandbox's data nor Codync Dev's. It lives for the test alone;
 * `stop` ends it and removes its folder. The network it joined stays in the sandbox until the test leaves it
 * (`leaveNetwork`).
 */
export interface SecondComputer {
  /** What the other computer is called in the network. */
  readonly name: string
  /** The sandbox's network, for its own network calls. */
  readonly network: string
  /** The other computer's agents as the sandbox's host lists them, by the bot name each was made with. */
  readonly handles: ReadonlyMap<string, string>
  /** `POST /api/<method>` on the other computer's host. */
  call<T>(method: string, body: unknown): Promise<T>
  /** A bot on the other computer that answers each message with its text. */
  echoBot(name: string): Promise<{ id: string }>

  /** Stops the other computer's host and removes its folder. */
  stop(): Promise<void>
}

type ListedComputer = { name: string; agents: { id: string; name: string }[] }
type NetworkView = { networks: { id: string; computers: ListedComputer[] }[] }

/** The network the sandbox owns, as its host lists it. */
const networkOf = (page: Page, network: string) =>
  api<NetworkView>(page, 'networkView', { network }).then((view) => view.networks[0])

/**
 * Starts a second computer named `name` beside the sandbox and joins it to a new `private` network the sandbox
 * owns, with an echo bot for each of `agents` on it. Returns once the sandbox's host lists the other computer
 * offering that many agents; what each is addressed as is the host's to say (an address name is lowercased, has
 * at most 40 characters and may be numbered), so `handles` gives the addresses as the sandbox's host lists them.
 * Both computers then let any bot in the network message any bot of theirs without asking, as the host's own test
 * does (`host/tests/network_e2e.rs`): a request between bots is answered, not held for approval.
 */
export async function secondComputer(page: Page, name: string, agents: string[]): Promise<SecondComputer> {
  const before = await api<NetworkView>(page, 'networkView', {})
  expect(before.networks, "the sandbox is already in a network: a test's other computer would mix with it").toHaveLength(0)
  const { network } = await api<{ network: string }>(page, 'networkCreate', { name: 'sandbox', connector: 'private' })
  const { invite } = await api<{ invite: string }>(page, 'networkInvite', { network })

  const binary = hostBinary()
  const folder = mkdtempSync(join(tmpdir(), 'codync-e2e-computer-'))
  const running = await serve(binary, folder).catch((error: unknown) => {
    rmSync(folder, { recursive: true, force: true })
    throw error
  })
  const call = <T>(method: string, body: unknown) => peerCall<T>(running.port, folder, method, body)
  const handles = new Map<string, string>()
  const computer: SecondComputer = {
    name,
    network,
    handles,
    call,
    echoBot: async (botName) => (await call<{ bot: { id: string } }>('createBot', echoBotBody(botName))).bot,
    stop: () => stop(running.child, folder),
  }
  try {
    await call('networkJoin', { invite, name, connector: 'private' })
    // Computers already in a network are kept when the default became `auto` (as host/tests/network_e2e.rs does).
    const allow = { rules: [{ fromComputer: '*', fromAgent: '*', toAgent: '*', access: 'allow' }] }
    await call('setNetworkRules', allow)
    await api(page, 'setNetworkRules', { network, ...allow })
    for (const agent of agents) await call('createBot', echoBotBody(agent))
    await expect.poll(async () => {
      const listed = (await networkOf(page, network))?.computers.find((c) => c.name === name)
      const byName = new Map(listed?.agents.map((a) => [a.name, a.id]))
      return agents.length > 0 && agents.every((agent) => byName.has(agent)) && listed?.agents.length === agents.length
    }, { timeout: 60_000, message: `the sandbox lists ${name} with its ${agents.length} agents` }).toBe(true)
    const listed = (await networkOf(page, network))!.computers.find((c) => c.name === name)!
    for (const agent of listed.agents) handles.set(agent.name, agent.id)
  } catch (error) {
    await computer.stop()
    await leaveNetwork(page, network)
    throw error
  }
  return computer
}

/** The sandbox leaves its network `network`, which forgets the other computer's rows in its roster. */
export async function leaveNetwork(page: Page, network: string) {
  await api(page, 'networkLeave', { network }).catch(() => {})
  await expect.poll(async () => (await api<NetworkView>(page, 'networkView', {})).networks.length, { timeout: 20_000 }).toBe(0)
}

const echoBotBody = (name: string) => ({
  name, backend: 'custom', command: fixtureCommand(echoAgent), connectors: [], skills: [], notify: false,
})

/** The sandbox host's binary: the one it was started with, else this worktree's own build beside the app. */
function hostBinary(): string {
  const candidates = [
    process.env.CODYNC_HOST_BIN,
    join(__dirname, '..', 'build', 'native', 'codync-host'),
    join(__dirname, '..', '..', '..', 'host', 'target', 'debug', 'codync-host'),
  ]
  const found = candidates.find((path) => path && existsSync(path))
  if (!found) throw new Error('No host binary for a second computer: start the sandbox with `npm run dev -- --cdp` first.')
  return found
}

interface Running {
  child: ChildProcess
  port: number
}

/**
 * The other computer's host, started as the sandbox starts its own (`apps/desktop/tools/dev.mjs`) on a port of its
 * own. A port is free only for a moment: a host that exits at once lost it, and another port is tried.
 */
async function serve(binary: string, folder: string): Promise<Running> {
  // The Clerk key stays in the dev script: the host hands its environment to every agent it runs.
  const { CODYNC_CLERK_SECRET_KEY: _key, CODYNC_AGENT_ACCOUNT: _profile, ...env } = process.env
  const log = join(folder, 'host.log')
  for (let attempt = 0; attempt < 5; attempt++) {
    const port = await freePort()
    const child = spawn(binary, ['serve', '--bind', '127.0.0.1', '--port', String(port)], {
      env: {
        ...env,
        CODYNC_HOME: folder,
        CODYNC_CLOUD: 'off',
        CODYNC_VAULT: 'folder',
        CODYNC_AGENT_CHECKS: 'off',
        CODYNC_AGENT_SHIMS: 'off',
        CODYNC_SANDBOX: 'off',
        CODYNC_NET_PROBE: `127.0.0.1:${port}`,
        CODYNC_DEFAULT_LOGIN_USAGE: 'off',
        CODYNC_PATH_FIRST: join(__dirname, '..', '..', '..', 'host', 'tests', 'fixtures', 'bin'),
      },
      stdio: ['ignore', 'pipe', 'pipe'],
    })
    const out = createWriteStream(log, { flags: 'a' })
    child.stdout?.pipe(out)
    child.stderr?.pipe(out)
    const ready = await answered(child, port, folder, 30_000)
    if (ready) return { child, port }
    const exited = child.exitCode !== null
    child.kill('SIGTERM')
    if (!exited) {
      break
    }
  }
  throw new Error(`The second computer's host didn't start:\n${readFileSync(log, 'utf8').split('\n').slice(-20).join('\n')}`)
}

/** Whether the host on `port` answered its event stream: false while it starts, and once it has exited. */
async function answered(child: ChildProcess, port: number, folder: string, timeout: number) {
  const token = join(folder, 'token')
  const deadline = Date.now() + timeout
  while (Date.now() < deadline && child.exitCode === null) {
    const bearer = existsSync(token) ? readFileSync(token, 'utf8').trim() : null
    if (bearer) {
      const res = await fetch(`http://127.0.0.1:${port}/events?since=0&client=e2e`, {
        headers: { Authorization: `Bearer ${bearer}` }, signal: AbortSignal.timeout(1_000),
      }).catch(() => null)
      if (res?.ok) return true
    }
    await new Promise((done) => setTimeout(done, 100))
  }
  return false
}

/** A TCP port nothing listens on right now. */
function freePort(): Promise<number> {
  return new Promise((done, fail) => {
    const probe = createServer()
    probe.once('error', fail)
    probe.listen(0, '127.0.0.1', () => {
      const { port } = probe.address() as { port: number }
      probe.close(() => done(port))
    })
  })
}

/** `POST /api/<method>` on the other computer's host, with its bearer token. */
async function peerCall<T>(port: number, folder: string, method: string, body: unknown): Promise<T> {
  const res = await fetch(`http://127.0.0.1:${port}/api/${method}`, {
    method: 'POST',
    headers: { Authorization: `Bearer ${readFileSync(join(folder, 'token'), 'utf8').trim()}`, 'Content-Type': 'application/json' },
    body: JSON.stringify(body),
    signal: AbortSignal.timeout(120_000),
  })
  const value = (await res.json().catch(() => ({}))) as T & { error?: string }
  if (!res.ok) throw new Error(`${method} on the second computer: ${value.error ?? JSON.stringify(value)}`)
  return value
}

/** Stops the other computer's host as its service does (SIGTERM, so it stops its own agents), then removes its folder. */
async function stop(child: ChildProcess, folder: string) {
  if (child.exitCode === null) {
    const exited = new Promise<void>((done) => child.once('exit', () => done()))
    child.kill('SIGTERM')
    await Promise.race([exited, new Promise<void>((done) => setTimeout(done, 20_000))])
    if (child.exitCode === null) child.kill('SIGKILL')
  }
  rmSync(folder, { recursive: true, force: true, maxRetries: 5, retryDelay: 200 })
}
