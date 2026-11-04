import { readFileSync } from 'node:fs'
import path from 'node:path'
import { fileURLToPath } from 'node:url'
import { defineConfig } from 'vite'
import react from '@vitejs/plugin-react'
import tailwindcss from '@tailwindcss/vite'

// The MCP Apps card view: exactly view.js and view.css under the versioned path Studio serves.
// The server reads the same version file for the resource URI and the asset route.
const version = readFileSync(new URL('./chatgpt-view-version', import.meta.url), 'utf8').trim()

export default defineConfig({
  plugins: [react(), tailwindcss()],
  resolve: { alias: { '@': path.resolve(path.dirname(fileURLToPath(import.meta.url)), 'src') } },
  publicDir: false,
  build: {
    outDir: `dist/chatgpt/${version}`,
    emptyOutDir: true,
    cssCodeSplit: false,
    modulePreload: false,
    sourcemap: false,
    assetsInlineLimit: 0,
    // The acceptance budget for view.js.
    chunkSizeWarningLimit: 700,
    rolldownOptions: {
      input: 'src/mcp-apps/main.tsx',
      output: {
        entryFileNames: 'view.js',
        assetFileNames: 'view[extname]',
        codeSplitting: false,
      },
    },
  },
})
