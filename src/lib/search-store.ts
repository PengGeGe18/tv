import { create } from 'zustand';
import { api } from './client-api';
import type { SearchResultItem, SourceConfig, SourceSearchOutcome } from './types';

const RECENT_KEY = 'tv:recent-searches';
const MAX_RECENT = 10;

function loadRecent(): string[] {
  try {
    const raw = localStorage.getItem(RECENT_KEY);
    const arr: unknown = raw ? JSON.parse(raw) : [];
    if (!Array.isArray(arr)) return [];
    return arr.filter((x): x is string => typeof x === 'string' && x.trim() !== '').slice(0, MAX_RECENT);
  } catch {
    return [];
  }
}

function saveRecent(list: string[]): void {
  try {
    localStorage.setItem(RECENT_KEY, JSON.stringify(list));
  } catch {
    // 隐私模式等写不了就只在内存里保留
  }
}

let controller: AbortController | null = null;
let persistTimer: ReturnType<typeof setTimeout> | null = null;

/** 最近搜索词落盘（<数据目录>/ui.json），localStorage 仅作快速缓存 */
function persistRecentToFile(list: string[], lastKeyword?: string): void {
  if (persistTimer) clearTimeout(persistTimer);
  persistTimer = setTimeout(() => {
    persistTimer = null;
    void api.saveUiState({ recentSearches: list, lastKeyword }).catch(() => undefined);
  }, 300);
}

interface SearchState {
  /** 上一次成功发起搜索的关键词（用于离开再返回时恢复） */
  wd: string;
  input: string;
  results: SearchResultItem[];
  outcomes: Record<string, SourceSearchOutcome>;
  loading: boolean;
  error: string;
  filterAdult: boolean;
  recent: string[];
  setInput: (v: string) => void;
  setFilterAdult: (v: boolean) => void;
  clearRecent: () => void;
  /** 启动时用文件里的最近搜索 / 上次关键词恢复 */
  hydrateRecent: (terms: string[], lastKeyword?: string | null) => void;
  run: (wd: string, sources: SourceConfig[], filterAdult: boolean) => Promise<void>;
}

export const useSearch = create<SearchState>((set, get) => ({
  wd: '',
  input: '',
  results: [],
  outcomes: {},
  loading: false,
  error: '',
  filterAdult: true,
  recent: loadRecent(),

  setInput: (v) => set({ input: v }),

  setFilterAdult: (v) => set({ filterAdult: v }),

  clearRecent: () => {
    saveRecent([]);
    set({ recent: [] });
    persistRecentToFile([], get().wd);
  },

  hydrateRecent: (terms, lastKeyword) => {
    const list = terms
      .map((t) => t.trim())
      .filter((t) => t !== '')
      .slice(0, MAX_RECENT);
    if (list.length > 0) saveRecent(list);
    const keyword = (lastKeyword ?? '').trim();
    set({
      recent: list.length > 0 ? list : get().recent,
      ...(keyword && !get().wd ? { wd: keyword, input: keyword } : {}),
    });
  },

  run: async (wd, sources, filterAdult) => {
    const keyword = wd.trim();
    if (!keyword) return;

    // 记录搜索词（最近 10 个，去重前移）
    const recent = [keyword, ...get().recent.filter((r) => r !== keyword)].slice(0, MAX_RECENT);
    saveRecent(recent);
    persistRecentToFile(recent, keyword);

    controller?.abort();
    const ctrl = new AbortController();
    controller = ctrl;
    set({ wd: keyword, input: keyword, loading: true, error: '', results: [], outcomes: {}, recent });

    if (sources.length === 0) {
      set({ loading: false, error: '尚未添加点播源，请先到「源管理」添加采集站' });
      return;
    }

    try {
      const resp = await api.search(keyword, sources, filterAdult, {
        signal: ctrl.signal,
        onSource: (o) => {
          set((state) => ({ outcomes: { ...state.outcomes, [o.sourceKey]: o } }));
        },
      });
      if (ctrl.signal.aborted) return;
      set({ results: resp.list, loading: false });
    } catch (err) {
      if (ctrl.signal.aborted) return;
      set({ loading: false, error: err instanceof Error ? err.message : '搜索失败' });
    }
  },
}));
