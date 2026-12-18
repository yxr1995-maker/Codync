import assert from 'node:assert/strict'
import { test } from 'node:test'
import { maySendSetupFailure, trackBody, workflowApprovalFailure } from './analytics.ts'

test('a host setup failure is sent only when the owner can’t have turned analytics off', () => {
  assert.equal(maySendSetupFailure(true, true), true)
  assert.equal(maySendSetupFailure(undefined, false), true, 'a first install: nothing stored yet, so on')
  assert.equal(maySendSetupFailure(false, false), false)
  assert.equal(maySendSetupFailure(false, true), false)
  assert.equal(maySendSetupFailure(undefined, true), false, 'an older app never kept the host’s setting')
})

test('workflow approval failures classify safely and build desktop track bodies', () => {
  assert.equal(workflowApprovalFailure({ status: 404, message: 'Not found' }), 'not_found')
  assert.equal(workflowApprovalFailure({ status: 400, message: 'This step was deleted' }), 'not_found')
  assert.equal(workflowApprovalFailure({ status: 400, message: 'Bad request' }), 'refused')
  assert.equal(workflowApprovalFailure({ status: 0, message: 'offline' }), 'network')
  assert.equal(workflowApprovalFailure(new Error('unexpected boom')), 'other')

  assert.deepEqual(
    trackBody({ event: 'workflow_approval_answered', approved: true, outcome: 'answered' }),
    { event: 'workflow_approval_answered', approved: true, outcome: 'answered', app: 'desktop' },
  )
  assert.deepEqual(
    trackBody({ event: 'workflow_run_opened', from: 'handoff_card' }),
    { event: 'workflow_run_opened', from: 'handoff_card', app: 'desktop' },
  )
})
