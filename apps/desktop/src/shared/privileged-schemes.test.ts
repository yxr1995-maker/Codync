import assert from "node:assert/strict"
import { readFileSync } from "node:fs"
import { test } from "node:test"
import { ARTIFACT_SCHEME } from "./artifacts.ts"
import { PLUGIN_SCHEME } from "./plugin-bridge.ts"
import { PREVIEW_SCHEME, PRIVILEGED_SCHEMES } from "./privileged-schemes.ts"

test("PRIVILEGED_SCHEMES registers codync-artifact, codync-plugin, and codync-preview together with secure context", () => {
  const names = PRIVILEGED_SCHEMES.map((entry) => entry.scheme)
  assert.deepEqual(names, [ARTIFACT_SCHEME, PLUGIN_SCHEME, PREVIEW_SCHEME])

  const artifact = PRIVILEGED_SCHEMES.find((entry) => entry.scheme === ARTIFACT_SCHEME)
  assert.deepEqual(artifact?.privileges, { standard: true, secure: true })

  const plugin = PRIVILEGED_SCHEMES.find((entry) => entry.scheme === PLUGIN_SCHEME)
  assert.deepEqual(plugin?.privileges, { standard: true, secure: true, supportFetchAPI: true })

  const preview = PRIVILEGED_SCHEMES.find((entry) => entry.scheme === PREVIEW_SCHEME)
  assert.deepEqual(preview?.privileges, { standard: true, secure: true })
})

test("main/index.ts invokes protocol.registerSchemesAsPrivileged once with PRIVILEGED_SCHEMES", () => {
  const mainIndex = readFileSync(new URL("../main/index.ts", import.meta.url), "utf8")
  const mainArtifacts = readFileSync(new URL("../main/artifacts.ts", import.meta.url), "utf8")

  const mainCalls = mainIndex.match(/registerSchemesAsPrivileged\s*\(/g) ?? []
  assert.equal(mainCalls.length, 1)
  assert.match(mainIndex, /protocol\.registerSchemesAsPrivileged\(PRIVILEGED_SCHEMES\)/)
  assert.doesNotMatch(mainIndex, /registerArtifactScheme\(|registerPluginScheme\(/)
  assert.doesNotMatch(mainArtifacts, /registerSchemesAsPrivileged\s*\(/)
})
