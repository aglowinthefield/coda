import tailwindcss from '@tailwindcss/vite'
import react from '@vitejs/plugin-react'
import { defineConfig } from 'vite'

// https://vite.dev/config/
export default defineConfig({
  plugins: [react(), tailwindcss()],
  // During `npm run dev` proxy API calls to the Rust server; in production the
  // SPA is embedded and served from the same origin so no proxy is needed.
  server: {
    // Vite rejects unknown Host headers; dev is reached over Tailscale serve
    // (https://<host>.<tailnet>.ts.net:5173).
    allowedHosts: ['.ts.net'],
    proxy: {
      '/api': 'http://localhost:8770',
    },
  },
  build: {
    // rust-embed serves files from this directory (ui/dist).
    outDir: 'dist',
    emptyOutDir: true,
  },
})
