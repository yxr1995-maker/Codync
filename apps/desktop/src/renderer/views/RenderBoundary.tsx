import { Component, type ErrorInfo, type ReactNode } from 'react'
import { EmptyState } from './HostStateView'

/** A view that throws while rendering would unmount the whole window and leave it blank: this shows an error state with a reload instead. */
export class RenderBoundary extends Component<{ children: ReactNode }, { failed: boolean }> {
  state = { failed: false }

  static getDerivedStateFromError() {
    return { failed: true }
  }

  componentDidCatch(error: Error, info: ErrorInfo) {
    console.error('[codync diagnostic] render boundary', error, info.componentStack)
    try {
      localStorage.setItem(`codyncRenderBoundary:${Date.now()}`, JSON.stringify({
        error: String(error?.stack ?? error),
        componentStack: info.componentStack,
        url: location.href,
      }))
    } catch (error) {
      console.error('[codync diagnostic] could not persist render boundary', error)
    }
  }

  render() {
    if (!this.state.failed) return this.props.children
    return <EmptyState icon="exclamationmark.triangle.fill" title="Something went wrong" action={['Try again', () => location.reload()]} />
  }
}
