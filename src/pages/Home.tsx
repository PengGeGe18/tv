import { useState } from 'react';
import { useNavigate } from 'react-router-dom';
import { useQuery } from '@tanstack/react-query';
import { useStatus } from '@/lib/status';
import { api } from '@/lib/client-api';
import PosterImage from '@/components/PosterImage';
import type { DoubanItem } from '@/lib/types';

const RECOMMEND_TABS = [
  { id: 'douban-movie', label: '热门电影' },
  { id: 'douban-tv', label: '热门剧集' },
  { id: 'bangumi', label: '新番放送' },
  { id: 'hot', label: '电影周榜' },
] as const;

type RecommendTab = (typeof RECOMMEND_TABS)[number]['id'];

/** 首页推荐区：豆瓣 / Bangumi / 热榜三种数据源，点击卡片跳到搜索页按标题搜索 */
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
    <section className="">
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
                <PosterImage
                  src={item.cover}
                  alt={item.title}
                  mode={imageMode}
                  className="h-full w-full object-cover transition group-hover:scale-105"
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
  const navigate = useNavigate();
  const { status } = useStatus();

  const goSearch = (title?: string) => {
    navigate(title ? `/search?s=${encodeURIComponent(title)}` : '/search');
  };

  return (
    <div>
      <RecommendSection
        initialTab={
          status?.defaultRecommendSource === 'bangumi'
            ? 'bangumi'
            : status?.defaultRecommendSource === 'hot-list'
              ? 'hot'
              : 'douban-movie'
        }
        imageMode={status?.defaultImageMode}
        onPick={(title) => goSearch(title)}
      />
    </div>
  );
}
