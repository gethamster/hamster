import { ActionFeedbackProvider } from "./components/ActionFeedback"
import React from 'react'
import ReactDOM from 'react-dom/client'
import App from './App'
import { initializeAppearance } from './appearance.mjs'
import { StandalonePreview } from './StandalonePreview'
import './index.css'
import './workflow.css'
initializeAppearance(window, document)
ReactDOM.createRoot(document.getElementById('root')!).render(<React.StrictMode>{new URLSearchParams(window.location.search).has("preview") ? <StandalonePreview /> : <ActionFeedbackProvider><App /></ActionFeedbackProvider>}</React.StrictMode>)
