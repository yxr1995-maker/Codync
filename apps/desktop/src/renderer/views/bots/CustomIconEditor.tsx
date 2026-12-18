import { useId, useMemo, useRef, useState } from 'react'
import { AVATAR_FILE_ACCEPT } from '@shared/custom-icons'
import { Button, IconButton, Spinner } from '../../components/Controls'
import { CustomIcon } from '../../components/CustomIcon'
import { HStack, VStack } from '../../components/Stack'
import { Text } from '../../components/Text'
import { useModel } from '../../lib/observable'
import { useStore } from '../../store/context'
import { IconEditor } from '../../store/icon-editor'
import { usePresence } from '../../components/Overlay'
import { useTr } from '../../lib/use-language'
import './custom-icon-editor.css'
import { SwitchRow } from './parts'

/** Changes are saved immediately, independently of the bot's text settings. */
export function CustomIconEditor({
  target,
  title = 'Custom icon',
  allowTint = true,
  showPreview = true,
  align = 'center',
}: {
  target: string
  title?: string
  allowTint?: boolean
  showPreview?: boolean
  align?: 'center' | 'start'
}) {
  const store = useStore()
  const editor = useModel(useMemo(() => new IconEditor(store, target), [store, target]))
  const [url, setURL] = useState('')
  const [showURL, setShowURL] = useState(false)
  const reveal = usePresence(showURL)
  const urlId = useId()
  const tr = useTr()
  const input = useRef<HTMLInputElement>(null)
  const icon = store.icons[target]
  const disabled = editor.busy || store.connection.kind !== 'online'
  const alignStart = align === 'start'
  if (!store.hello?.icons) return null
  return <VStack gap={10} className={alignStart ? 'custom-icon-editor align-start' : 'custom-icon-editor'}>
    <Text size="subheadline" weight="semibold">{tr(title)}</Text>
    <HStack gap={8} wrap justify={alignStart ? 'flex-start' : 'center'}>
      {showPreview ? <CustomIcon icon={icon} size={40} fallback={null} /> : null}
      <Button kind="secondary" disabled={disabled} onClick={() => input.current?.click()}>Upload from desktop</Button>
      <Button kind="secondary" disabled={disabled} onClick={() => setShowURL((shown) => !shown)}>Paste URL</Button>
      {icon && <Button disabled={disabled} onClick={() => void editor.save({ remove: true })}>Use default</Button>}
      {editor.busy && <Spinner />}
    </HStack>
    <input ref={input} type="file" hidden accept={AVATAR_FILE_ACCEPT}
      onChange={(event) => {
        const file = event.currentTarget.files?.[0]
        event.currentTarget.value = ''
        if (file) void editor.save({ file })
      }} />
    {reveal.mounted && <div className={`custom-icon-url ${reveal.shown ? 'shown' : ''}`}
      onKeyDown={(event) => { if (event.key === 'Enter' && event.target instanceof HTMLInputElement && !event.nativeEvent.isComposing) { event.preventDefault(); if (!disabled && url.trim()) void editor.save({ url: url.trim() }) } }}>
      <label htmlFor={urlId}>{tr('Image URL')}</label>
      <HStack gap={8}>
        <input id={urlId} className="field-box" type="url" placeholder="https://…" value={url} disabled={disabled}
          autoFocus onChange={(event) => setURL(event.target.value)} />
        <IconButton title="Use URL" icon="arrow.up" size={36} disabled={disabled || !url.trim()}
          onClick={() => void editor.save({ url: url.trim() })} />
      </HStack>
    </div>}
    {allowTint && icon && <SwitchRow title="Tint icon" detail="Turn off to keep the image's original colors." on={icon.tinted}
      onChange={(tinted) => { if (!disabled) void editor.save({ tinted }) }} />}
    <VStack gap={2} className="custom-icon-help">
      <Text size="caption" tone="secondary">{tr('PNG, JPEG, or WebP up to 5 MiB.')}</Text>
      <Text size="caption" tone="secondary">{tr('Saved immediately. Custom images stay still.')}</Text>
    </VStack>
    {editor.error && <Text size="caption" tone="danger">{editor.error}</Text>}
  </VStack>
}
