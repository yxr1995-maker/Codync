/** Whether `error` indicates the connected host lacks this RPC method (old-host graceful degradation). */
export function isUnknownMethodError(error: unknown): boolean {
  if (!error || typeof error !== 'object') return false
  const record = error as { status?: unknown; message?: unknown }
  if (record.status === 404) return true
  return typeof record.message === 'string' && /unknown method/i.test(record.message)
}
