import { defineConfig } from 'vitest/config';
import react from '@vitejs/plugin-react';
import { fileURLToPath, URL } from 'node:url';

// Tauri drives this dev server; it expects a fixed port and unmangled output.
const DEV_PORT = 1420;

const isTauriDebug = process.env['TAURI_ENV_DEBUG'] === 'true';

export default defineConfig({
  plugins: [react()],

  resolve: {
    alias: {
      '@': fileURLToPath(new URL('./src', import.meta.url)),
      // The overlays and the Android mirror render the same events. The logic
      // that decides what they show is one package, not two that agree today.
      '@mirror/protocol': fileURLToPath(
        new URL('./packages/mirror-protocol/src/index.ts', import.meta.url),
      ),
    },
  },

  // Tauri prints its own diagnostics; do not wipe them.
  clearScreen: false,

  server: {
    port: DEV_PORT,
    strictPort: true,
    host: false,
    watch: {
      // The Rust side has its own watcher.
      ignored: ['**/src-tauri/**', '**/target/**'],
    },
  },

  envPrefix: ['VITE_', 'TAURI_ENV_'],

  build: {
    // Windows 11 only: WebView2 is evergreen Chromium.
    target: 'chrome110',
    minify: isTauriDebug ? false : 'esbuild',
    sourcemap: isTauriDebug,
  },

  test: {
    environment: 'node',
    include: [
      'src/**/*.test.ts',
      'src/**/*.test.tsx',
      'packages/**/*.test.ts',
      // The mobile app's pure logic -- the connection state machine and the
      // layout resolution. Both are decided without React Native, and both
      // are the kind of thing that only fails on a device somebody else owns.
      'mobile/src/**/*.test.ts',
    ],
  },
});
