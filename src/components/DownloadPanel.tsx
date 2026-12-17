import { useState } from 'react';
import { useQuery, useQueryClient } from '@tanstack/react-query';
import { api } from '@/lib/client-api';
import type { DownloadTask } from '@/lib/types';

export const DOWNLOAD_QUERY_KEY = ['downloads'] as const;

const ACTIVE: DownloadTask['status'][] = ['queued', 'downloading', 'processing'];

function statusText(t: DownloadTask): string {
  switch (t.status) {
    case 'queued':
      return '排队中';
    case 'downloading':
      return t.total > 0 ? `${Math.round((t.current / t.total) * 100)}%` : '下载中';
    case 'processing':
      return '正在合并…';
    case 'done':
      return '已完成';
    case 'canceled':
      return '已取消';
    default:
      return '失败';
  }
}

function percentOf(t: DownloadTask): number {
  if (t.status === 'done') return 100;
  if (t.total > 0) return Math.min(100, Math.round((t.current / t.total) * 100));
  return t.current > 0 ? 8 : 0;
}

function fmtBytes(bytes: number): string {
  if (bytes < 1024) return `${bytes}B`;
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(0)}KB`;
  if (bytes < 1024 * 1024 * 1024) return `${(bytes / 1024 / 1024).toFixed(1)}MB`;
  return `${(bytes / 1024 / 1024 / 1024).toFixed(2)}GB`;
}

/**
 * 全局下载管理器：右下角浮层。
 * 桌面版下载由后端执行并落盘到 ~/Downloads/tv/，这里只轮询任务进度。
 */
export default function DownloadPanel() {
  const qc = useQueryClient();
  const [collapsed, setCollapsed] = useState(false);

  const { data } = useQuery({
    queryKey: DOWNLOAD_QUERY_KEY,
    queryFn: () => api.downloadList(),
    // 有进行中的任务才轮询，空闲时不再打扰后端
    refetchInterval: (query) => {
      const list = query.state.data as DownloadTask[] | undefined;
      return list?.some((t) => ACTIVE.includes(t.status)) ? 1000 : false;
    },
  });

  const tasks = data ?? [];
  if (tasks.length === 0) return null;

  const activeCount = tasks.filter((t) => ACTIVE.includes(t.status)).length;

  return (
    <div className="fixed bottom-4 right-4 z-40 w-80 overflow-hidden rounded-xl border border-white/10 bg-surface/95 shadow-xl backdrop-blur">
      <button
        type="button"
        onClick={() => setCollapsed((v) => !v)}
        className="flex w-full items-center justify-between px-3 py-2 text-xs font-medium text-gray-200 hover:bg-surface-hover"
      >
        <span>
          下载任务
          {activeCount > 0 && <span className="ml-1 text-primary">（{activeCount} 进行中）</span>}
        </span>
        <span className="text-gray-500">{collapsed ? '展开' : '收起'}</span>
      </button>

      {!collapsed && (
        <ul className="max-h-72 divide-y divide-white/5 overflow-y-auto">
          {tasks.map((t) => (
            <li key={t.id} className="px-3 py-2">
              <div className="flex items-center justify-between gap-2">
                <span className="min-w-0 flex-1 truncate text-xs text-gray-200" title={t.title}>
                  {t.title}
                </span>
                <span
                  className={`shrink-0 text-[11px] ${
                    t.status === 'error'
                      ? 'text-red-400'
                      : t.status === 'done'
                        ? 'text-green-400'
                        : 'text-gray-400'
                  }`}
                >
                  {statusText(t)}
                </span>
              </div>

              {ACTIVE.includes(t.status) && (
                <div className="mt-1 h-1 w-full overflow-hidden rounded bg-white/10">
                  <div className="h-full bg-primary transition-all" style={{ width: `${percentOf(t)}%` }} />
                </div>
              )}

              {t.status === 'error' && t.error && (
                <p className="mt-1 break-words text-[11px] text-red-400/90">{t.error}</p>
              )}

              {t.status === 'done' && t.filePath && (
                <p className="mt-1 break-all text-[11px] text-gray-500">
                  已保存：{t.filePath}
                  {t.bytes > 0 && `（${fmtBytes(t.bytes)}）`}
                </p>
              )}

              <div className="mt-1 flex items-center gap-2">
                {ACTIVE.includes(t.status) && (
                  <button
                    type="button"
                    onClick={async () => {
                      await api.cancelDownload(t.id).catch(() => undefined);
                      await qc.invalidateQueries({ queryKey: DOWNLOAD_QUERY_KEY });
                    }}
                    className="rounded px-1.5 py-0.5 text-[11px] text-gray-400 hover:bg-white/10"
                  >
                    取消
                  </button>
                )}
                {['done', 'error', 'canceled'].includes(t.status) && (
                  <button
                    type="button"
                    onClick={async () => {
                      await api.startDownload(t.url, t.title).catch(() => undefined);
                      await qc.invalidateQueries({ queryKey: DOWNLOAD_QUERY_KEY });
                    }}
                    className="rounded px-1.5 py-0.5 text-[11px] text-gray-400 hover:bg-white/10"
                  >
                    重新下载
                  </button>
                )}
              </div>
            </li>
          ))}
        </ul>
      )}
    </div>
  );
}
