import { Component, type ReactNode } from "react"
import { PushButton } from "../../components/ui/PushButton"
import { reportBootstrapFailure } from "../../lib/bootstrapDiagnostics"
import type { MainActivitySnapshot } from "./MainActivitySession"

interface Props {
  children: ReactNode
  onRetry: () => void
  analysis: MainActivitySnapshot["analysis"]
  busy: boolean
}

/** Keep navigation usable if one session fails to render. Key this by session identity. */
export class SessionDetailBoundary extends Component<
  Props,
  { failed: boolean; analysis: Props["analysis"] }
> {
  state = { failed: false, analysis: this.props.analysis }

  static getDerivedStateFromProps(props: Props, state: { analysis: Props["analysis"] }) {
    if (props.analysis === state.analysis) return null
    return { analysis: props.analysis, failed: false }
  }

  static getDerivedStateFromError() {
    return { failed: true }
  }

  componentDidCatch(error: unknown) {
    reportBootstrapFailure("session_detail", error)
  }

  render() {
    if (!this.state.failed) return this.props.children
    return (
      <div
        role="alert"
        className="flex items-center gap-2 px-4 py-2 type-body text-label-secondary"
      >
        Could not display this session.
        <PushButton disabled={this.props.busy} onClick={this.props.onRetry}>
          Retry
        </PushButton>
      </div>
    )
  }
}
