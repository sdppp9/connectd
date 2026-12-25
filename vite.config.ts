import { resolve } from 'path'
import { defineConfig } from 'vite'
import react from '@vitejs/plugin-react'
import tailwindcss from '@tailwindcss/vite'

// The UI. The desktop program around it is in src-tauri (Rust).
export default defineConfig({
  root: 'src/renderer',
  clearScreen: false,
  plugins: [react(), tailwindcss()],
  server: { port: 5173, strictPort: true },
  build: {
    outDir: resolve(__dirname, 'dist'),
    emptyOutDir: true,
    target: 'chrome110',
    chunkSizeWarningLimit: 2000
  }
})
