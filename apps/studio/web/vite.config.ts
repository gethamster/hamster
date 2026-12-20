import { readFile, readFileSync } from 'node:fs'
import path from 'node:path'
import { fileURLToPath } from 'node:url'
import { defineConfig, type Plugin, type PreviewServer, type ViteDevServer } from 'vite'
import react from '@vitejs/plugin-react'
import tailwindcss from '@tailwindcss/vite'
// Studio's public routes; System MCP and its OAuth discovery match hosted installs.
const backend = (process.env.STUDIO_DEV_BACKEND ?? process.env.STUDIO_DEV_BACKEND) || "http://127.0.0.1:17310"
const viewVersion = readFileSync(new URL('./chatgpt-view-version', import.meta.url), 'utf8').trim()
const serveLocalCardAssets = (server: ViteDevServer | PreviewServer) => {
    server.middlewares.use((request, response, next) => {
      const url = request.url?.split('?')[0]
      const file = url === `/chatgpt/${viewVersion}/view.js` ? 'view.js'
        : url === `/chatgpt/${viewVersion}/view.css` ? 'view.css' : null
      if (!file) return next()
      readFile(path.resolve(server.config.root, server.config.build.outDir, 'chatgpt', viewVersion, file), (error, bytes) => {
        if (error && error.code !== 'ENOENT') return next(error)
        response.setHeader('Access-Control-Allow-Origin', '*')
        response.setHeader('Cache-Control', 'no-cache')
        if (error) {
          response.statusCode = 404
          response.setHeader('Content-Type', 'text/plain; charset=utf-8')
          response.end(`Missing built card asset ${file}. Run npm --prefix apps/studio/web run build from the repository root.\n`)
          return
        }
        response.setHeader('Content-Type', file === 'view.js' ? 'text/javascript; charset=utf-8' : 'text/css; charset=utf-8')
        response.end(bytes)
      })
    })
}
const localCardAssets: Plugin = {
  name: 'local-card-assets',
  configureServer: serveLocalCardAssets,
  configurePreviewServer: serveLocalCardAssets,
}
const consentHeaders: Plugin = {
  name: 'consent-security-headers',
  configureServer(server) {
    server.middlewares.use((request, response, next) => {
      if (['/agent-consent', '/git-device'].includes(request.url?.split('?')[0] ?? '')) {
        response.setHeader('X-Frame-Options', 'DENY')
        response.setHeader('Referrer-Policy', 'no-referrer')
        response.setHeader('Cache-Control', 'no-store')
        // Development HMR needs Vite's inline preamble. The installed server
        // additionally restricts scripts, styles and connections on this route.
        response.setHeader('Content-Security-Policy', "frame-ancestors 'none'; base-uri 'none'; form-action 'self'; object-src 'none'")
      }
      next()
    })
  },
}
export default defineConfig({
  plugins: [localCardAssets, consentHeaders, react(), tailwindcss()],
  build: {
    rolldownOptions: {
      output: {
        codeSplitting: {
          groups: [
            {
              name: 'vendor-markdown',
              test: /node_modules\/(react-markdown|remark-gfm|remark-|rehype-|unified|mdast-|micromark|hast-|unist-|vfile|property-information|space-separated-tokens|comma-separated-tokens|html-url-attributes|decode-named-character-reference|character-entities|bail|trough|is-plain-obj|devlop|longest-streak|ccount|escape-string-regexp|markdown-table|trim-lines|zwitch)/,
            },
            {
              name: 'vendor-query',
              test: /node_modules\/@tanstack\/(react-query|query-core)/,
            },
            {
              name: 'vendor-base-ui',
              test: /node_modules\/@base-ui\/react/,
            },
          ],
        },
      },
    },
  },
  server: {proxy:{"/api":{target:backend,ws:true},"/otlp":{target:backend},"/auth":{target:backend},"/oauth":{target:backend},"^/device($|\\?)":{target:backend},"/.well-known":{target:backend},"/mcp":{target:backend},"/install.sh":{target:backend},"/connect.md":{target:backend},"/agent-kit":{target:backend},"/git/":{target:backend},"/chatgpt":{target:backend},"^/m/":{target:backend}}},
  resolve: { alias: { '@': path.resolve(path.dirname(fileURLToPath(import.meta.url)), 'src') } },
})
