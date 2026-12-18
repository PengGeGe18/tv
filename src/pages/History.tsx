import { useEffect } from 'react';
import { Link, useNavigate } from 'react-router-dom';
import PosterImage from '@/components/PosterImage';
import { historyKey, useHistory } from '@/lib/history-store';
import type { HistoryItem } from '@/lib/types';

/** 相对时间：刚刚 / N 分钟前 / N 小时前 / N 天前 / 具体日期 */
function timeAgo(ts: number): string {
  if (!ts) return '';
  const diff = Date.now() - ts;
  const minute = 60_000;
  if (diff < minute) return '刚刚';
  if (diff < 60 * minute) return `${Math.floor(diff / minute)} 分钟前`;
  if (diff < 24 * 60 * minute) return `${Math.floor(diff / (60 * minute))} 小时前`;
  if (diff < 7 * 24 * 60 * minute) return `${Math.floor(diff / (24 * 60 * minute))} 天前`;
  const d = new Date(ts);
  return `${d.getFullYear()}-${String(d.getMonth() + 1).padStart(2, '0')}-${String(d.getDate()).padStart(2, '0')}`;
}

/** 秒 → 时:分:秒 */
function fmtClock(sec: number): string {
  const s = Math.max(0, Math.floor(sec));
  const hh = Math.floor(s / 3600);
  const mm = Math.floor((s % 3600) / 60);
  const ss = s % 60;
  const pad = (n: number) => String(n).padStart(2, '0');
  return hh > 0 ? `${hh}:${pad(mm)}:${pad(ss)}` : `${pad(mm)}:${pad(ss)}`;
}

function progressText(item: HistoryItem): string {
  const parts: string[] = [];
  if ((item.total ?? 0) > 1) parts.push(`第 ${item.index + 1} 集`);
  if (item.duration && item.duration > 0) {
    parts.push(`${Math.min(100, Math.round((item.position / item.duration) * 100))}%`);
  }
  if (item.position > 1) parts.push(`看到 ${fmtClock(item.position)}`);
  return parts.join(' · ') || '未开始';
}

export default function History() {
  const navigate = useNavigate();
  const { items, path, loaded, load, remove, clear } = useHistory();

  useEffect(() => {
    if (!loaded) void load();
  }, [loaded, load]);

  /** 带着上次的集数与播放位置回到播放页 */
  const resume = (item: HistoryItem) => {
    const params = new URLSearchParams({
      source: JSON.stringify({
        key: item.sourceKey,
        name: item.sourceName,
        url: item.sourceUrl,
        isAdult: item.isAdult,
      }),
      id: item.id,
      name: item.name,
      pic: item.pic || '',
      index: String(item.index),
    });
    if (item.position > 1) params.set('t', String(Math.floor(item.position)));
    navigate(`/watch?${params.toString()}`);
  };

  return (
    <div>
      <div className="mb-3 flex items-center justify-between">
        <h1 className="text-xl font-semibold">
          观看历史
          {items.length > 0 && <span className="ml-2 text-sm text-gray-500">({items.length}/50)</span>}
        </h1>
        <div className="flex items-center gap-3">
          {items.length > 0 && (
            <button
              type="button"
              onClick={() => {
                if (confirm('确定清空全部观看历史？')) clear();
              }}
              className="rounded border border-white/10 px-3 py-1 text-xs text-gray-300 hover:bg-surface-hover"
            >
              清空
            </button>
          )}
          <Link to="/" className="text-sm text-gray-400 hover:text-gray-200">
            ← 返回首页
          </Link>
        </div>
      </div>

      {path && (
        <div className="mb-4 break-all rounded-lg border border-white/5 bg-surface px-3 py-2 text-[11px] text-gray-500">
          <span className="text-gray-400">记录文件：</span>
          {path}
          <span className="ml-1">（最多保留 50 条，改动后自动写入）</span>
        </div>
      )}

      {items.length === 0 ? (
        <div className="py-16 text-center text-sm text-gray-500">
          {loaded ? '还没有观看记录，去搜索页找点片子看吧' : '正在加载观看历史…'}
        </div>
      ) : (
        <div className="grid grid-cols-2 gap-3 sm:grid-cols-3 md:grid-cols-4 lg:grid-cols-5">
          {items.map((item) => (
            <div
              key={historyKey(item)}
              className="group relative overflow-hidden rounded-lg bg-surface transition hover:bg-surface-hover"
            >
              <button type="button" onClick={() => resume(item)} className="block w-full text-left">
                <div className="relative aspect-[2/3] w-full overflow-hidden bg-black/40">
                  <PosterImage
                    src={item.pic}
                    alt={item.name}
                    className="h-full w-full object-cover transition group-hover:scale-105"
                  />
                  <span className="absolute inset-x-0 bottom-0 bg-black/60 px-2 py-1 text-[10px] text-gray-300">
                    {progressText(item)}
                  </span>
                </div>
                <div className="p-2">
                  <div className="line-clamp-1 text-sm text-gray-100">{item.name}</div>
                  <div className="mt-0.5 line-clamp-1 text-[11px] text-gray-500">
                    {item.sourceName} · {timeAgo(item.updatedAt)}
                  </div>
                </div>
              </button>
              <button
                type="button"
                title="从历史中删除"
                onClick={() => remove(historyKey(item))}
                className="absolute right-1 top-1 hidden rounded bg-black/70 px-1.5 py-0.5 text-[10px] text-gray-300 group-hover:block hover:text-white"
              >
                删除
              </button>
            </div>
          ))}
        </div>
      )}
    </div>
  );
}
