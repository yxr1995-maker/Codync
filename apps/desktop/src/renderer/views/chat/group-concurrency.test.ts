import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import { test } from 'node:test'
import { groupMetaForSave, parseGroupMeta, type GroupMeta } from '../../../shared/group-meta.ts'
import {
  concurrencyChoiceForMeta,
  groupConcurrencyOptions,
  groupConcurrencyOverCap,
  hostConcurrencyCap,
  withGroupConcurrencyChoice,
} from './group-concurrency.ts'

const here = new URL('.', import.meta.url)
const details = readFileSync(new URL('./DetailsPanel.tsx', here), 'utf8')
const languages = ['de', 'es', 'fr', 'it', 'ja', 'ko', 'pt-BR', 'ru', 'zh-Hans', 'zh-Hant']
const newKeys = ['Group concurrency limit', 'Auto (up to {cap})', 'Limited by this computer']

function meta(row: Partial<GroupMeta> = {}): GroupMeta {
  return { revision: 3, replyPolicy: 'auto', adminId: '', maxConcurrency: null, ...row }
}

test('host limits filter the picker to levels this computer can run', () => {
  const t = (text: string) => text
  assert.deepEqual(groupConcurrencyOptions(4, t).map((option) => option.label), ['Auto (up to 4)', '1', '2', '4'])
  assert.deepEqual(groupConcurrencyOptions(2, t).map((option) => option.label), ['Auto (up to 2)', '1', '2'])
  assert.deepEqual(groupConcurrencyOptions(8, t).map((option) => option.label), ['Auto (up to 8)', '1', '2', '4', '6', '8'])
  assert.deepEqual(groupConcurrencyOptions(null, t).map((option) => option.label), ['Auto', '1', '2', '4', '6', '8'])
  assert.equal(hostConcurrencyCap(meta({ hostMaxConcurrency: 4 })), 4)
  assert.equal(hostConcurrencyCap(meta({ hostMaxConcurrency: 0 })), null)
  assert.equal(hostConcurrencyCap(meta({ hostMaxConcurrency: -2 })), null)
})

test('Auto and manual choices produce the right CAS payload; over-cap history is display-only', () => {
  const source = meta({ hostMaxConcurrency: 4, maxConcurrency: 2, effectiveConcurrency: 3 })
  assert.equal(concurrencyChoiceForMeta(source), '2')
  assert.deepEqual(groupMetaForSave(withGroupConcurrencyChoice(source, 'auto')), {
    revision: 3, replyPolicy: 'auto', adminId: '', maxConcurrency: null,
  })
  assert.deepEqual(groupMetaForSave(withGroupConcurrencyChoice(source, '4')), {
    revision: 3, replyPolicy: 'auto', adminId: '', maxConcurrency: 4,
  })
  const overCap = meta({ hostMaxConcurrency: 4, maxConcurrency: 8 })
  assert.equal(concurrencyChoiceForMeta(overCap), 'auto')
  assert.equal(groupConcurrencyOverCap(overCap), true)
  assert.equal(groupMetaForSave(overCap).maxConcurrency, 8)
  assert.equal(concurrencyChoiceForMeta(meta({ maxConcurrency: 8 })), '8')
  assert.equal(concurrencyChoiceForMeta(meta({ maxConcurrency: -1 })), 'auto')
})

test('parsing keeps host hints but a save sends only writable fields', () => {
  const parsed = parseGroupMeta({
    revision: 5,
    replyPolicy: 'admin',
    adminId: 'a1',
    maxConcurrency: 2,
    hostMaxConcurrency: 4,
    effectiveConcurrency: 3,
  })
  assert.deepEqual(parsed, {
    revision: 5, replyPolicy: 'admin', adminId: 'a1',
    maxConcurrency: 2, hostMaxConcurrency: 4, effectiveConcurrency: 3,
  })
  assert.deepEqual(groupMetaForSave(parsed), {
    revision: 5, replyPolicy: 'admin', adminId: 'a1', maxConcurrency: 2,
  })
  assert.deepEqual(parseGroupMeta({ revision: 1, replyPolicy: 'auto', adminId: '' }), {
    revision: 1, replyPolicy: 'auto', adminId: '',
  })
  assert.deepEqual(parseGroupMeta({ revision: 1, replyPolicy: 'auto', adminId: '', maxConcurrency: null }), {
    revision: 1, replyPolicy: 'auto', adminId: '', maxConcurrency: null,
  })
})

test('Block C has exactly one native row for the limit and no new boxed chrome', () => {
  assert.match(details, /<ValueRow label="Who answers">[\s\S]*?<ValueRow label="Group concurrency limit" detail=\{/)
  assert.match(details, /selection=\{concurrencyChoiceForMeta\(meta\)\}/)
  assert.match(details, /options=\{concurrencyOptions\}/)
  assert.match(details, /client\.groupMetaSave\(botId, groupMetaForSave\(next\)\)/)
  assert.equal((details.match(/<ValueRow label="Group concurrency limit"/g) ?? []).length, 1)
  assert.doesNotMatch(details, /accent-fill|box-shadow:\s*inset|margin[^;]*:-|padding:\s*(?:6|10|14|18)px|gap:\s*(?:6|10|14|18)px/)
})

test('Who answers and Group concurrency limit only render when meta is loaded and stay separate direct children', () => {
  const membersSection = details.slice(details.indexOf('<CardSection title="Members">'), details.indexOf('{policy === \'admin\' && meta ?'))
  assert.match(membersSection, /\{meta \? \(\s*<ValueRow label="Who answers">[\s\S]*?<\/ValueRow>\s*\) : null\}/)
  assert.match(membersSection, /\{meta \? \(\s*<ValueRow label="Group concurrency limit"[\s\S]*?<\/ValueRow>\s*\) : null\}/)
  assert.match(membersSection, /<\/ValueRow>\s*\) : null\}\s*\{meta \? \(\s*<ValueRow label="Group concurrency limit"/)
  assert.doesNotMatch(membersSection, /\{meta \? \(\s*<>/)
  assert.equal((membersSection.match(/<ValueRow label="Who answers">/g) ?? []).length, 1)
  assert.equal((membersSection.match(/<ValueRow label="Group concurrency limit"/g) ?? []).length, 1)
})

test('ten language catalogs carry real translations of every new key', () => {
  const catalogs = languages.map((language) => {
    const raw = readFileSync(new URL(`../../../../../ios/Kit/Sources/CodyncKit/Resources/Languages/${language}.json`, import.meta.url), 'utf8')
    return JSON.parse(raw) as Record<string, string>
  })
  const keySets = catalogs.map((catalog) => Object.keys(catalog).sort().join('\n'))
  assert.equal(new Set(keySets).size, 1)
  for (const catalog of catalogs) {
    for (const key of newKeys) {
      assert.equal(typeof catalog[key], 'string', key)
      assert.ok(catalog[key].length > 0, key)
      assert.notEqual(catalog[key], key)
    }
    assert.match(catalog['Auto (up to {cap})'], /\{cap\}/)
    assert.doesNotMatch(catalog['Auto (up to {cap})'], /^Auto \(up to/)
    assert.ok(Object.values(catalog).every((value) => typeof value === 'string' && value.length > 0))
  }
})
