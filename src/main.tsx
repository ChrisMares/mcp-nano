import { StrictMode } from 'react'
import { createRoot } from 'react-dom/client'
import './index.css'
import App from './App.tsx'
import ErrorBoundary from './components/shared/ErrorBoundary.tsx'
import { logFrontendError } from '@/utils/apicalls'

window.addEventListener("error", (event) => {
  if (!event.error && !event.message) return
  void logFrontendError(
    String(event.error?.stack ?? event.message),
    { level: "error", context: `window error: ${event.filename}:${event.lineno}:${event.colno}` },
  ).catch(() => {})
})
window.addEventListener("unhandledrejection", (event) => {
  const reason = event.reason instanceof Error
    ? (event.reason.stack ?? event.reason.message)
    : String(event.reason)
  void logFrontendError(reason, { level: "error", context: "unhandled promise rejection" }).catch(() => {})
})

createRoot(document.getElementById('root')!).render(
  <StrictMode>
    <ErrorBoundary>
      <App />
    </ErrorBoundary>
  </StrictMode>,
)
