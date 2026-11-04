import path from 'node:path'
import { fileURLToPath } from 'node:url'
import { defineConfig, type Plugin } from 'vite'
import react from '@vitejs/plugin-react'
import tailwindcss from '@tailwindcss/vite'
// Studio's public routes; System MCP and its OAuth discovery match hosted installs.
const backend = (process.env.STUDIO_DEV_BACKEND ?? process.env.STUDIO_DEV_BACKEND) || "http://127.0.0.1:17310"
const consentHeaders: Plugin = {
  name: 'consent-security-headers',
  configureServer(server) {
    server.middlewares.use((request, response, next) => {
      if (request.url?.split('?')[0] === '/agent-consent') {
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
export default defineConfig({ plugins: [consentHeaders, react(), tailwindcss()], server: {proxy:{"/api":{target:backend,ws:true},"/otlp":{target:backend},"/auth":{target:backend},"/oauth":{target:backend},"/.well-known":{target:backend},"/mcp":{target:backend},"/chatgpt":{target:backend}}}, resolve: { alias: { '@': path.resolve(path.dirname(fileURLToPath(import.meta.url)), 'src') } } })
