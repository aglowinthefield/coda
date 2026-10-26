import path from 'node:path'
import tailwindcss from '@tailwindcss/vite'
import react from '@vitejs/plugin-react'
import { defineConfig } from 'vite'

// https://vite.dev/config/
export default defineConfig({
  plugins: [react(), tailwindcss()],
  resolve: {
    alias: { '@': path.resolve(import.meta.dirname, './src') },
  },
  // During `npm run dev` proxy API calls to the Rust server; in production the
  // SPA is embedded and served from the same origin so no proxy is needed.
  //
  // Dev is reached over Tailscale serve: https://<host>.<tailnet>.ts.net:5173
  // proxies to Vite on 127.0.0.1:5180. Vite can't share 5173 with tailscaled,
  // whose listener on the tailnet IP makes Vite's port probe pick another port.
  server: {
    host: '127.0.0.1',
    port: 5180,
    strictPort: true,
    // Vite rejects unknown Host headers.
    allowedHosts: ['.ts.net'],
    // The browser opens the HMR socket on the port it sees (Tailscale's).
    hmr: { clientPort: 5173 },
    proxy: {
      // 127.0.0.1, not localhost: Node may resolve localhost to ::1, where
      // coda-server isn't listening.
      '/api': 'http://127.0.0.1:8770',
    },
  },
  build: {
    // rust-embed serves files from this directory (ui/dist).
    outDir: 'dist',
    emptyOutDir: true,
  },
})
