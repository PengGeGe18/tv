import { create } from 'zustand';
import { api } from './client-api';
import type { HistoryItem } from './types';

/** 与后端保持一致：最多保留 50 条 */
const MAX_ITEMS = 50;
let persistTimer: ReturnType<typeof setTimeout> | null = null;

/** 同一条记录的唯一键：同一个源里的同一个视频（去尾斜杠，与后端规则一致） */
export const historyKey = (item: Pick<HistoryItem, 'sourceUrl' | 'id'>) =>
  `${item.sourceUrl.replace(/\/+$/, '')}|${item.id}`;

/** 按时间倒序去重，最多 50 条 */
function merge(items: HistoryItem[]): HistoryItem[] {
  const sorted = [...items].sort((a, b) => b.updatedAt - a.updatedAt);
  const seen = new Set<string>();
  const out: HistoryItem[] = [];
  for (const it of sorted) {
    const key = historyKey(it);
    if (seen.has(key)) continue;
    seen.add(key);
    out.push(it);
    if (out.length >= MAX_ITEMS) break;
  }
  return out;
}

async function persist(): Promise<void> {
  try {
    await api.saveHistory(useHistory.getState().items);
  } catch {
    // 落盘失败不影响本次浏览
  }
}

/** 变更后延迟合并写盘，避免播放进度每几秒都写一次文件 */
export function schedulePersistHistory(): void {
  if (persistTimer) clearTimeout(persistTimer);
  persistTimer = setTimeout(() => {
    persistTimer = null;
    void persist();
  }, 500);
}

interface HistoryState {
  items: HistoryItem[];
  loaded: boolean;
  /** 落盘路径（展示在历史页面） */
  path: string;
  load: () => Promise<void>;
  /** 写入/更新一条记录（同一视频只保留最新） */
  upsert: (item: HistoryItem) => void;
  remove: (key: string) => void;
  clear: () => void;
}

export const useHistory = create<HistoryState>((set, get) => ({
  items: [],
  loaded: false,
  path: '',

  load: async () => {
    try {
      const res = await api.loadHistory();
      set({ items: merge(res.items), loaded: true, path: res.path });
    } catch {
      set({ loaded: true });
    }
  },

  upsert: (item) => {
    if (!item.id || !item.sourceUrl) return;
    set({ items: merge([item, ...get().items]) });
    schedulePersistHistory();
  },

  remove: (key) => {
    set({ items: get().items.filter((it) => historyKey(it) !== key) });
    schedulePersistHistory();
  },

  clear: () => {
    set({ items: [] });
    schedulePersistHistory();
  },
}));
