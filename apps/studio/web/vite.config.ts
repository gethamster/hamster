import path from 'node:path'
import { fileURLToPath } from 'node:url'
import { defineConfig } from 'vite'
import react from '@vitejs/plugin-react'
import tailwindcss from '@tailwindcss/vite'
export default defineConfig({ plugins: [react(), tailwindcss()], server: {proxy:{"/api":{target:(process.env.STUDIO_DEV_BACKEND ?? process.env.FOUNDRY_DEV_BACKEND) || "http://127.0.0.1:17310",ws:true},"/auth":{target:(process.env.STUDIO_DEV_BACKEND ?? process.env.FOUNDRY_DEV_BACKEND) || "http://127.0.0.1:17310"}}}, resolve: { alias: { '@': path.resolve(path.dirname(fileURLToPath(import.meta.url)), 'src') } } })
