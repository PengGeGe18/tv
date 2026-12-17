import { useEffect, useMemo, useState, type FormEvent } from 'react';
import { Link, useSearchParams } from 'react-router-dom';
import { useQuery } from '@tanstack/react-query';
import { useLiveSources, useSources } from '@/lib/store';
import { useStatus } from '@/lib/status';
import { api, type ApiError } from '@/lib/client-api';
import { proxyUrl } from '@/lib/proxy';
import type { DoubanItem, SearchResponse, SearchResultItem, SourceSearchOutcome } from '@/lib/types';
import ResultCard from '@/components/ResultCard';

const RECOMMEND_TABS = [
  { id: 'douban-movie', label: '热门电影' },
  { id: 'douban-tv', label: '热门剧集' },
  { id: 'bangumi', label: '新番放送' },
  { id: 'hot', label: '电影周榜' },
] as const;

type RecommendTab = (typeof RECOMMEND_TABS)[number]['id'];

/** 首页推荐区：豆瓣 / Bangumi / 热榜三种数据源，点击卡片直接以标题搜索 */
function RecommendSection({
  onPick,
  initialTab,
  imageMode,
}: {
  onPick: (title: string) => void;
  initialTab?: RecommendTab;
  imageMode?: 'direct' | 'proxy' | null;
}) {
  const [tab, setTab] = useState<RecommendTab>(initialTab ?? 'douban-movie');

  const { data, isLoading, error } = useQuery({
    queryKey: ['recommend', tab],
    staleTime: 10 * 60 * 1000,
    retry: 1,
    queryFn: async (): Promise<DoubanItem[]> => {
      if (tab === 'douban-movie') return (await api.douban('movie', '热门', 0, 24)).items;
      if (tab === 'douban-tv') return (await api.douban('tv', '热门', 0, 24)).items;
      if (tab === 'hot') return (await api.hotList('douban_movie_weekly')).items;
      const calendar = await api.bangumiCalendar();
      const jsDay = new Date().getDay();
      const today = jsDay === 0 ? 7 : jsDay;
      const day = calendar.days.find((d) => d.weekday === today) ?? calendar.days[0];
      return day?.items ?? [];
    },
  });

  return (
    <section className="mt-8">
      <div className="mb-3 flex flex-wrap items-center gap-2">
        <h2 className="text-sm font-medium text-gray-200">推荐</h2>
        <div className="ml-2 flex flex-wrap gap-1">
          {RECOMMEND_TABS.map((t) => (
            <button
              key={t.id}
              type="button"
              onClick={() => setTab(t.id)}
              className={`rounded px-2.5 py-1 text-xs transition ${
                tab === t.id ? 'bg-primary text-white' : 'bg-surface text-gray-400 hover:bg-surface-hover'
              }`}
            >
              {t.label}
            </button>
          ))}
        </div>
      </div>

      {isLoading && <div className="py-8 text-center text-sm text-gray-500">正在加载推荐…</div>}
      {!!error && (
        <div className="rounded-lg border border-amber-500/30 bg-amber-500/10 px-3 py-2 text-xs text-amber-300">
          推荐获取失败：{error instanceof Error ? error.message : '未知错误'}
        </div>
      )}
      {!isLoading && !error && data?.length === 0 && (
        <div className="py-6 text-center text-sm text-gray-500">暂无推荐数据</div>
      )}
      {!!data?.length && (
        <div className="grid grid-cols-3 gap-3 sm:grid-cols-4 md:grid-cols-6">
          {data.map((item) => (
            <button
              key={item.id}
              type="button"
              onClick={() => onPick(item.title)}
              className="group overflow-hidden rounded-lg bg-surface text-left transition hover:bg-surface-hover"
              title={`搜索「${item.title}」`}
            >
              <div className="relative aspect-[2/3] w-full overflow-hidden bg-black/40">
                <img
                  src={imageMode === 'proxy' ? proxyUrl(item.cover) : item.cover}
                  alt={item.title}
                  loading="lazy"
                  referrerPolicy="no-referrer"
                  className="h-full w-full object-cover transition group-hover:scale-105"
                  onError={(e) => {
                    (e.currentTarget as HTMLImageElement).style.display = 'none';
                  }}
                />
                {item.rating && (
                  <span className="absolute right-1 top-1 rounded bg-black/70 px-1.5 py-0.5 text-[10px] text-amber-300">
                    {item.rating}
                  </span>
                )}
              </div>
              <div className="line-clamp-1 p-2 text-xs text-gray-200">{item.title}</div>
            </button>
          ))}
        </div>
      )}
    </section>
  );
}

export default function Home() {
  const [params, setParams] = useSearchParams();
  const wd = params.get('s') || '';

  const { sources, load: loadSources, seedIfEmpty, importSources } = useSources();
  const { importLiveSources } = useLiveSources();
  const { status } = useStatus();

  const [input, setInput] = useState(wd);
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState('');
  const [results, setResults] = useState<SearchResultItem[]>([]);
  const [outcomes, setOutcomes] = useState<Record<string, SourceSearchOutcome>>({});
  const [filterAdult, setFilterAdult] = useState(true);

  // 首次加载源；若部署者配置了默认源且本地为空则播种
  useEffect(() => {
    void loadSources();
  }, [loadSources]);

  useEffect(() => {
    const defaults = status?.defaultSources;
    if (defaults && defaults.length > 0) {
      void seedIfEmpty(defaults);
    }
  }, [status, seedIfEmpty]);

  // 预置订阅（DEFAULT_SUBSCRIPTIONS）：按 refreshDays 拉取并导入点播源 + 直播源
  useEffect(() => {
    const subs = status?.defaultSubscriptions;
    if (!subs || subs.length === 0) return;
    const storageKey = 'libretv:subscription-sync';
    let synced: Record<string, number> = {};
    try {
      synced = JSON.parse(localStorage.getItem(storageKey) || '{}') as Record<string, number>;
    } catch {
      synced = {};
    }
    const now = Date.now();
    for (const sub of subs) {
      const last = synced[sub.url] ?? 0;
      const refreshMs = Math.max(1, sub.refreshDays ?? 1) * 24 * 60 * 60 * 1000;
      if (now - last < refreshMs) continue;
      void api
        .fetchSourceList(sub.url)
        .then(async (payload) => {
          await importSources(payload.sources);
          await importLiveSources(payload.liveSources);
          synced[sub.url] = Date.now();
          localStorage.setItem(storageKey, JSON.stringify(synced));
        })
        .catch(() => {
          // 单个订阅失败不影响其余订阅与本地源
        });
    }
  }, [status, importSources, importLiveSources]);

  // 地址栏关键词变化时同步输入框
  useEffect(() => {
    setInput(wd);
  }, [wd]);

  const enabledSources = useMemo(() => sources, [sources]);

  const submit = (e: FormEvent) => {
    e.preventDefault();
    const v = input.trim();
    if (!v) return;
    setParams({ s: v });
  };

  useEffect(() => {
    if (!wd) {
      setResults([]);
      setOutcomes({});
      setError('');
      setLoading(false);
      return;
    }
    if (enabledSources.length === 0) {
      setError('尚未添加点播源，请先到「源管理」添加采集站');
      setResults([]);
      setLoading(false);
      return;
    }
    let cancelled = false;
    const ctrl = new AbortController();
    setLoading(true);
    setError('');
    setResults([]);
    setOutcomes({});

    void api
      .search(wd, enabledSources, filterAdult, {
        signal: ctrl.signal,
        onSource: (o) => {
          if (cancelled) return;
          setOutcomes((prev) => ({ ...prev, [o.sourceKey]: o }));
        },
      })
      .then((resp: SearchResponse) => {
        if (cancelled) return;
        setResults(resp.list);
      })
      .catch((err) => {
        if (cancelled) return;
        const ae = err as ApiError;
        setError(ae?.message || '搜索失败');
      })
      .finally(() => {
        if (!cancelled) setLoading(false);
      });

    return () => {
      cancelled = true;
      ctrl.abort();
    };
  }, [wd, enabledSources, filterAdult]);

  const sourceList = Object.values(outcomes);
  const doneCount = sourceList.length;
  const totalCount = enabledSources.length;

  return (
    <div>
      <form onSubmit={submit} className="flex gap-2">
        <input
          value={input}
          onChange={(e) => setInput(e.target.value)}
          placeholder="搜索影片名称，如：庆余年"
          className="flex-1 rounded-lg border border-gray-700 bg-surface px-4 py-2.5 outline-none focus:border-primary"
        />
        <button
          type="submit"
          disabled={loading}
          className="rounded-lg bg-primary px-5 py-2.5 font-medium text-white disabled:opacity-50"
        >
          {loading ? '搜索中…' : '搜索'}
        </button>
      </form>

      <div className="mt-3 flex flex-wrap items-center gap-3 text-xs text-gray-500">
        <label className="flex items-center gap-1.5">
          <input
            type="checkbox"
            checked={filterAdult}
            onChange={(e) => setFilterAdult(e.target.checked)}
            className="accent-primary"
          />
          过滤成人内容
        </label>
        <span>
          已启用 {enabledSources.length} 个采集站
        </span>
        {wd && (
          <span>
            进度：{doneCount}/{totalCount}
          </span>
        )}
        <Link to="/sources" className="ml-auto text-primary hover:underline">
          管理源 →
        </Link>
      </div>

      {/* 逐源健康度 */}
      {sourceList.length > 0 && (
        <div className="mt-3 flex flex-wrap gap-2">
          {sourceList.map((o) => (
            <span
              key={o.sourceKey}
              className={`rounded px-2 py-0.5 text-[11px] ${
                o.ok
                  ? 'bg-green-500/15 text-green-400'
                  : o.timedOut
                    ? 'bg-amber-500/15 text-amber-400'
                    : 'bg-red-500/15 text-red-400'
              }`}
              title={o.error}
            >
              {o.ok ? '✓' : o.timedOut ? '⏱' : '✕'} {o.sourceKey}
              {typeof o.ms === 'number' ? ` ${o.ms}ms` : ''}
            </span>
          ))}
        </div>
      )}

      {error && (
        <div className="mt-4 rounded-lg border border-red-500/30 bg-red-500/10 px-4 py-3 text-sm text-red-300">
          {error}
        </div>
      )}

      {loading && results.length === 0 && (
        <div className="mt-10 text-center text-sm text-gray-500">正在搜索…</div>
      )}

      {!loading && !error && wd && results.length === 0 && (
        <div className="mt-10 text-center text-sm text-gray-500">未找到相关结果</div>
      )}

      {results.length > 0 && (
        <div className="mt-5 grid grid-cols-2 gap-3 sm:grid-cols-3 md:grid-cols-4 lg:grid-cols-5">
          {results.map((item) => (
            <ResultCard
              key={`${item.sourceKey}_${item.vodId}`}
              item={item}
            />
          ))}
        </div>
      )}

      {!wd && (
        <RecommendSection
          initialTab={
            status?.defaultRecommendSource === 'bangumi'
              ? 'bangumi'
              : status?.defaultRecommendSource === 'hot-list'
                ? 'hot'
                : 'douban-movie'
          }
          imageMode={status?.defaultImageMode}
          onPick={(title) => {
            setInput(title);
            setParams({ s: title });
          }}
        />
      )}
    </div>
  );
}
