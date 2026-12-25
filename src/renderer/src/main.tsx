import React from 'react'
import ReactDOM from 'react-dom/client'
import App from './App'
import { importLegacyPreferences } from './lib/api'
import { setupShell } from './lib/shell'
import './assets/main.css'

async function start(): Promise<void> {
  await importLegacyPreferences()

  // Default to dark theme; restore saved preference if present.
  const saved = localStorage.getItem('theme')
  if (saved === 'light') document.documentElement.classList.remove('dark')
  else document.documentElement.classList.add('dark')

  setupShell()
  ReactDOM.createRoot(document.getElementById('root') as HTMLElement).render(
    <React.StrictMode>
      <App />
    </React.StrictMode>
  )
}

void start()
