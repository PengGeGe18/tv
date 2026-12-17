import { defineConfig } from 'vite';
import react from '@vitejs/plugin-react';
import path from 'node:path';

// Tauri 期望前端构建产物输出到 src-tauri/../dist（由 tauri.conf.json frontendDist 指向）
export default defineConfig({
  plugins: [react()],
  resolve: {
    alias: {
      '@': path.resolve(__dirname, './src'),
    },
  },
  // 静态构建：不依赖 Node 服务器，产物由 Rust 端内嵌服务托管
  build: {
    outDir: 'dist',
    emptyOutDir: true,
    target: 'es2021',
  },
  // Tauri dev 时由 Vite 提供前端，Rust 后端在 127.0.0.1 随机端口；
  // 页面由 axum 同源托管，前端直接用相对路径 fetch('/api/...') 即可。
  clearScreen: false,
  server: {
    port: 1420,
    strictPort: true,
    host: '127.0.0.1',
    // 页面从 axum 端口加载时，HMR 客户端直连 Vite 本身
    hmr: { host: '127.0.0.1', port: 1420 },
  },
});
