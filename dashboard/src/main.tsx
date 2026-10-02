import React from 'react'
import ReactDOM from 'react-dom/client'
import App from './App'
import { StandalonePreview } from './StandalonePreview'
import './index.css'
import './workflow.css'
ReactDOM.createRoot(document.getElementById('root')!).render(<React.StrictMode>{new URLSearchParams(window.location.search).has("preview") ? <StandalonePreview /> : <App />}</React.StrictMode>)
