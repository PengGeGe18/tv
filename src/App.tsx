import { BrowserRouter, NavLink, Route, Routes } from 'react-router-dom';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { StatusProvider } from '@/lib/status';
import DownloadPanel from '@/components/DownloadPanel';
import Home from '@/pages/Home';
import Watch from '@/pages/Watch';
import Sources from '@/pages/Sources';
import Live from '@/pages/Live';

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

export default function App() {
  return (
    <QueryClientProvider client={queryClient}>
      <BrowserRouter>
        <StatusProvider>
          <div className="flex min-h-full flex-col">
            <Header />
            <main className="mx-auto w-full max-w-6xl flex-1 px-4 py-5">
              <Routes>
                <Route path="/" element={<Home />} />
                <Route path="/live" element={<Live />} />
                <Route path="/watch" element={<Watch />} />
                <Route path="/sources" element={<Sources />} />
              </Routes>
            </main>
            <DownloadPanel />
            <footer className="border-t border-white/5 px-4 py-4 text-center text-xs text-gray-600">
              TV · Tauri + Rust 桌面版
            </footer>
          </div>
        </StatusProvider>
      </BrowserRouter>
    </QueryClientProvider>
  );
}
