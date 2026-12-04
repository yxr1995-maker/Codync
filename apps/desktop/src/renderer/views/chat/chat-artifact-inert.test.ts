import assert from "node:assert/strict"
import { readFileSync } from "node:fs"
import { test } from "node:test"

const chatViewSource = readFileSync(new URL("./ChatView.tsx", import.meta.url), "utf8")
const chatCssSource = readFileSync(new URL("./chat.css", import.meta.url), "utf8")

test("ChatView keeps ArtifactView outside the inert conversation-underlay when an artifact is open", () => {
  assert.match(chatViewSource, /<div className="conversation" inert=\{covered\}>/)
  assert.doesNotMatch(chatViewSource, /<div className="conversation" inert=\{!!artifactId \|\| covered\}>/)

  const underlayStart = chatViewSource.indexOf("<div className=\"conversation-underlay\" inert={!!artifactId}>")
  const artifactMount = chatViewSource.indexOf("{artifactId ? <ArtifactView")
  assert.ok(underlayStart > 0, "expected .conversation-underlay with inert={!!artifactId}")
  assert.ok(artifactMount > underlayStart, "expected ArtifactView after .conversation-underlay")

  // Ensure the underlay closes before ArtifactView mounts so ArtifactView is a sibling, not a descendant.
  const between = chatViewSource.slice(underlayStart, artifactMount)
  assert.match(between, /<\/div>\s*$/)
})

test("chat.css defines absolute inset styling for .conversation-underlay without static inline styles", () => {
  assert.match(chatCssSource, /\.conversation-underlay\s*\{\s*position:\s*absolute;\s*inset:\s*0;\s*\}/)
})
