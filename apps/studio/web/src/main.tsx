import { Toaster } from "./components/ui/sonner"
import React from 'react'
import ReactDOM from 'react-dom/client'
import App from './App'
import { initializeAppearance } from './appearance.mjs'
import { AuthBoundary } from './auth/AuthBoundary'
import { AgentConsent } from './AgentConsent'
import { GitDevice } from './GitDevice'
import { migrateBrowserStorage } from './storage-migration.mjs'
import { finishAuthorizationPopup } from './authorization-window.mjs'
import { installClientErrorBeacon } from './onboarding-beacon'
import './index.css'
import './workflow.css'
installClientErrorBeacon()
let storageReady = true
const consent = window.location.pathname === '/agent-consent'
const gitDevice = window.location.pathname === '/git-device'
const closingAuthorizationPopup = !consent && !gitDevice && finishAuthorizationPopup()
try { if (!consent && !gitDevice) migrateBrowserStorage(window) } catch {
  storageReady = false
  document.getElementById('root')!.textContent = 'Saved browser state needs recovery before continuing. Restore browser storage and reload to keep pending actions and drafts.'
}
if (storageReady && !closingAuthorizationPopup) {
  initializeAppearance(window, document)
  ReactDOM.createRoot(document.getElementById('root')!).render(<React.StrictMode>{consent ? <AgentConsent /> : gitDevice ? <GitDevice /> : <AuthBoundary><App /></AuthBoundary>}<Toaster /></React.StrictMode>)
}
