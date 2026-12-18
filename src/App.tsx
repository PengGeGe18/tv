import { useEffect, useRef, useState } from 'react';
import { BrowserRouter, NavLink, Route, Routes } from 'react-router-dom';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { StatusProvider, useStatus } from '@/lib/status';
import { useLiveSources, useSources } from '@/lib/store';
import { bootstrapSources, ensureSourcesFile, syncDefaultSubscriptions } from '@/lib/sources-sync';
import { useSearch } from '@/lib/search-store';
import { useHistory } from '@/lib/history-store';
import { initApiBase } from '@/lib/api-base';
import { api } from '@/lib/client-api';
import DownloadPanel from '@/components/DownloadPanel';
import Home from '@/pages/Home';
import Search from '@/pages/Search';
import Watch from '@/pages/Watch';
import Sources from '@/pages/Sources';
import Live from '@/pages/Live';
import HistoryPage from '@/pages/History';

const queryClient = new QueryClient({
  defaultOptions: {
    queries: {
      retry: 1,
      refetchOnWindowFocus: false,
    },
  },
});

function Header() {
  const linkCls = ({ isActive }: { isActive: boolean }) =>
    `text-sm transition ${isActive ? 'text-primary' : 'text-gray-400 hover:text-gray-200'}`;
  return (
    <header className="sticky top-0 z-30 border-b border-white/5 bg-background/80 backdrop-blur">
      <div className="mx-auto flex max-w-6xl items-center gap-5 px-4 py-3">
        <NavLink to="/" className="text-lg font-semibold tracking-wide">
          TV
        </NavLink>
        <nav className="flex gap-4">
          <NavLink to="/" end className={linkCls}>
            首页
          </NavLink>
          <NavLink to="/search" className={linkCls}>
            搜索
          </NavLink>
          <NavLink to="/history" className={linkCls}>
            历史
          </NavLink>
          <NavLink to="/live" className={linkCls}>
            直播
          </NavLink>
          <NavLink to="/sources" className={linkCls}>
            源管理
          </NavLink>
        </nav>
      </div>
    </header>
  );
}

/**
 * 启动引导：加载源配置文件 → 播种默认源（仅无文件时）→ 同步预置订阅。
 * 配置以文件为准，页面里的增删改会由 store 自动回写文件。
 */
function SourcesBootstrap() {
  const { status } = useStatus();
  const started = useRef(false);

  useEffect(() => {
    if (!status || started.current) return;
    started.current = true;
    void (async () => {
      // 界面偏好（最近搜索词）与源列表分开落盘
      try {
        const ui = await api.loadUiState();
        useSearch.getState().hydrateRecent(ui.recentSearches, ui.lastKeyword);
      } catch {
        // 读取失败就退回 localStorage 缓存
      }

      // 观看历史也要在播放页可用前先读回来，避免覆盖掉已有记录
      await useHistory.getState().load();

      const result = await bootstrapSources();
      if (!result.fromFile) {
        if (status.defaultSources?.length) {
          await useSources.getState().seedIfEmpty(status.defaultSources);
        }
        if (status.defaultLiveSources?.length) {
          await useLiveSources.getState().seedIfEmpty(status.defaultLiveSources);
        }
        await ensureSourcesFile();
      }
      await syncDefaultSubscriptions(status.defaultSubscriptions);
    })();
  }, [status]);

  return null;
}

function Footer() {
  const { status } = useStatus();
  return (
    <footer className="border-t border-white/5 px-4 py-4 text-center text-xs text-gray-600">
      TV · Tauri + Rust 桌面版
      {status?.version ? <span className="ml-1">· v{status.version}</span> : null}
    </footer>
  );
}

export default function App() {
  // 移动端要先拿到内嵌服务端口，之后所有 /api 请求才有着落
  const [ready, setReady] = useState(false);
  useEffect(() => {
    void initApiBase().finally(() => setReady(true));
  }, []);
  if (!ready) return null;

  return (
    <QueryClientProvider client={queryClient}>
      <BrowserRouter>
        <StatusProvider>
          <SourcesBootstrap />
          <div className="flex min-h-full flex-col">
            <Header />
            <main className="mx-auto w-full max-w-6xl flex-1 px-4 py-5">
              <Routes>
                <Route path="/" element={<Home />} />
                <Route path="/search" element={<Search />} />
                <Route path="/live" element={<Live />} />
                <Route path="/watch" element={<Watch />} />
                <Route path="/history" element={<HistoryPage />} />
                <Route path="/sources" element={<Sources />} />
              </Routes>
            </main>
            <DownloadPanel />
            <Footer />
          </div>
        </StatusProvider>
      </BrowserRouter>
    </QueryClientProvider>
  );
}
