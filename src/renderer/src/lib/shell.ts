import { getCurrentWebview } from '@tauri-apps/api/webview'
import { clamp } from './prefs'

/** Makes the page behave like a program window instead of a browser tab. */
export function setupShell(): void {
  // The browser's own menu (Back, Reload, Print…) only makes sense where text is edited.
  window.addEventListener('contextmenu', (e) => {
    const el = e.target as HTMLElement
    if (!el.closest('input, textarea, [contenteditable="true"]') && !getSelection()?.toString()) e.preventDefault()
  })

  // Ctrl + / Ctrl - / Ctrl 0 zoom the whole window.
  let zoom = 1
  window.addEventListener('keydown', (e) => {
    if (!e.ctrlKey || e.altKey) return
    if (e.key === '=' || e.key === '+') zoom = clamp(zoom + 0.1, 0.5, 2)
    else if (e.key === '-') zoom = clamp(zoom - 0.1, 0.5, 2)
    else if (e.key === '0') zoom = 1
    else return
    e.preventDefault()
    void getCurrentWebview().setZoom(zoom)
  })

  // A file dropped on the window must not replace the app.
  for (const type of ['dragover', 'drop'] as const) {
    window.addEventListener(type, (e) => {
      if (e.dataTransfer?.types.includes('Files')) e.preventDefault()
    })
  }
}
