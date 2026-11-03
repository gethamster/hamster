import path from 'node:path'
import { fileURLToPath } from 'node:url'
import { defineConfig } from 'vite'
import react from '@vitejs/plugin-react'
import tailwindcss from '@tailwindcss/vite'
// Studio's public routes; System MCP and its OAuth discovery match hosted installs.
const backend = (process.env.STUDIO_DEV_BACKEND ?? process.env.STUDIO_DEV_BACKEND) || "http://127.0.0.1:17310"
export default defineConfig({ plugins: [react(), tailwindcss()], server: {proxy:{"/api":{target:backend,ws:true},"/otlp":{target:backend},"/auth":{target:backend},"/oauth":{target:backend},"/.well-known":{target:backend},"/mcp":{target:backend}}}, resolve: { alias: { '@': path.resolve(path.dirname(fileURLToPath(import.meta.url)), 'src') } } })
