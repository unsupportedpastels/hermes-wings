import { Component, type ReactNode } from 'react'

interface Props {
  children: ReactNode
  fallback: (args: { error: Error; reset: () => void }) => ReactNode
  label?: string
}

export class ErrorBoundary extends Component<Props, { error: Error | null }> {
  state = { error: null as Error | null }
  static getDerivedStateFromError = (error: unknown) => ({
    error: error instanceof Error ? error : new Error(String(error))
  })
  componentDidCatch(error: unknown) {
    console.error(`[${this.props.label ?? 'boundary'}]`, error)
  }
  render() {
    const { error } = this.state
    return error ? this.props.fallback({ error, reset: () => this.setState({ error: null }) }) : this.props.children
  }
}
