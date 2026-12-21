import { Toaster } from "./components/ui/sonner"
import React, { lazy, Suspense } from 'react'
import ReactDOM from 'react-dom/client'
import App from './App'
import { initializeAppearance } from './appearance.mjs'
import { AuthBoundary } from './auth/AuthBoundary'
import { startSessionBootstrap } from './auth/session-bootstrap.mjs'
import { StandaloneLoadingShell } from './components/LoadingShell'
import { PageErrorBoundary } from './components/PageErrorBoundary'
import { migrateBrowserStorage } from './storage-migration.mjs'
import { finishAuthorizationPopup } from './authorization-window.mjs'
import { installClientErrorBeacon } from './onboarding-beacon'
import { preloadInitialRouteChunk } from './preload-route'
import './index.css'
import './workflow.css'

const AgentConsent = lazy(() => import('./AgentConsent').then(module => ({ default: module.AgentConsent })))
const BuildRunner = lazy(() => import('./BuildRunner'))
const GitDevice = lazy(() => import('./GitDevice').then(module => ({ default: module.GitDevice })))
const RouteFallback = <StandaloneLoadingShell label="Loading…" />

installClientErrorBeacon()
let storageReady = true
const consent = window.location.pathname === '/agent-consent'
const gitDevice = window.location.pathname === '/git-device'
const buildRunner = window.location.pathname === '/build-runner'
const closingAuthorizationPopup = !consent && !gitDevice && !buildRunner && finishAuthorizationPopup()
try { if (!consent && !gitDevice && !buildRunner) migrateBrowserStorage(window) } catch {
  storageReady = false
  document.getElementById('root')!.textContent = 'Saved browser state needs recovery before continuing. Restore browser storage and reload to keep pending actions and drafts.'
}
if (storageReady && !closingAuthorizationPopup) {
  if (!consent && !gitDevice && !buildRunner) {
    startSessionBootstrap()
    preloadInitialRouteChunk(window.location)
  }
  initializeAppearance(window, document)
  ReactDOM.createRoot(document.getElementById('root')!).render(
    <React.StrictMode>
      <PageErrorBoundary>
        {consent
          ? <Suspense fallback={RouteFallback}><AgentConsent /></Suspense>
          : gitDevice
            ? <Suspense fallback={RouteFallback}><GitDevice /></Suspense>
            : buildRunner
              ? <Suspense fallback={RouteFallback}><BuildRunner /></Suspense>
              : <AuthBoundary><App /></AuthBoundary>}
      </PageErrorBoundary>
      <Toaster />
    </React.StrictMode>,
  )
}
