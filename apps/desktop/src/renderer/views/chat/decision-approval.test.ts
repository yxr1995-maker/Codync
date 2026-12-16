import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import { test } from 'node:test'

const component = readFileSync(new URL('./DecisionCard.tsx', import.meta.url), 'utf8')
const copy = readFileSync(new URL('./decision-approval-copy.ts', import.meta.url), 'utf8')
const styles = readFileSync(new URL('./permission-card.css', import.meta.url), 'utf8')

test('structured decision cards render approval details and durable pending status', () => {
  assert.match(component, /approval \? <ApprovalDetails approval=\{approval\} durable=\{d\.durable === true\} pending=\{pending\} \/> : null/)
  for (const field of ['approval.title', 'approval.action', 'approval.target', 'approval.summary', 'approval.details', 'approval.rollback', 'approval.evidence']) {
    assert.ok(component.includes(field), `renders ${field}`)
  }
  assert.match(component, /decision-durable-hint/)
  assert.match(component, /risk-\$\{approval\.risk\}/)
  assert.match(copy, /'Durable signoff · stays pending across restarts'/)
  for (const risk of ['Low', 'Medium', 'High', 'Critical']) assert.match(copy, new RegExp(`${risk}: \\{`))
  assert.match(styles, /\.decision-risk\.risk-high,[\s\S]*?\.decision-risk\.risk-critical/)
  assert.match(styles, /color-mix\(in srgb, var\(--warning\)/)
  assert.match(styles, /color-mix\(in srgb, var\(--danger\)/)
})

test('ordinary decision cards retain their original question and choice rows without approval markup', () => {
  assert.match(component, /\{d\.question \?\? ''\}/)
  assert.match(component, /choices\.map\(\(choice, i\)/)
  assert.match(component, /approval \? <ApprovalDetails/)
})
