import { ActionFeedbackProvider } from "./components/ActionFeedback"
import React from 'react'
import ReactDOM from 'react-dom/client'
import App from './App'
import { initializeAppearance } from './appearance.mjs'
import { AuthBoundary } from './auth/AuthBoundary'
import './index.css'
import './workflow.css'
initializeAppearance(window, document)
ReactDOM.createRoot(document.getElementById('root')!).render(<React.StrictMode>{<ActionFeedbackProvider><AuthBoundary><App /></AuthBoundary></ActionFeedbackProvider>}</React.StrictMode>)
