import { defineConfig } from 'vite'
import react from '@vitejs/plugin-react'

// Tauri 期望前端产物在 dist/，dev 时跑在 5173 端口
export default defineConfig({
  plugins: [react()],
  clearScreen: false,
  server: {
    port: 5173,
    strictPort: true,
    // Tauri dev 进程会注入 HMR 相关环境变量
    host: '127.0.0.1'
  },
  // Tauri webview 在 Windows 上用 WebView2，需 polyfill 部分浏览器 API
  build: {
    target: 'chrome105',
    outDir: 'dist',
    emptyOutDir: true
  }
})
