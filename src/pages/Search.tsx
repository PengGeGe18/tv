import { useEffect, useMemo } from 'react';
import { Link, useSearchParams } from 'react-router-dom';
import { useSources } from '@/lib/store';
import { useSearch } from '@/lib/search-store';
import ResultCard from '@/components/ResultCard';

export default function Search() {
  const [params, setParams] = useSearchParams();
  const wd = (params.get('s') || '').trim();

  const { sources, loading: sourcesLoading, load: loadSources } = useSources();
  const {
    input,
    results,
    outcomes,
    loading,
    error,
    filterAdult,
    recent,
    setInput,
    setFilterAdult,
    clearRecent,
    run,
  } = useSearch();

  // 源列表由启动引导加载；直接深链进本页时兜底再拉一次
  useEffect(() => {
    void loadSources();
  }, [loadSources]);

  // 进入页面：带关键词则发起搜索（同一关键词已有结果时直接沿用），否则恢复上次结果
  useEffect(() => {
    if (sourcesLoading) return;
    if (!wd) {
      if (useSearch.getState().wd) setInput(useSearch.getState().wd);
      return;
    }
    const state = useSearch.getState();
    if (state.wd === wd && state.results.length > 0) {
      setInput(wd);
      return;
    }
    void run(wd, sources, state.filterAdult);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [wd, sourcesLoading, sources.length]);

  const submit = (e: React.FormEvent) => {
    e.preventDefault();
    const v = input.trim();
    if (!v) return;
    if (v === wd) {
      void run(v, sources, filterAdult);
      return;
    }
    setParams({ s: v });
  };

  /** 点最近搜索词：直接搜索（已在当前页时手动触发） */
  const pickRecent = (term: string) => {
    setInput(term);
    if (term === wd) {
      void run(term, sources, filterAdult);
    } else {
      setParams({ s: term });
    }
  };

  const outcomeList = useMemo(() => Object.values(outcomes), [outcomes]);
  const doneCount = outcomeList.length;
  const totalCount = sources.length;
  const searching = loading;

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
          disabled={searching}
          className="rounded-lg bg-primary px-5 py-2.5 font-medium text-white disabled:opacity-50"
        >
          {searching ? '搜索中…' : '搜索'}
        </button>
      </form>

      {/* 最近搜索 */}
      <div className="mt-3 flex flex-wrap items-center gap-2 text-xs">
        <span className="text-gray-500">最近搜索</span>
        {recent.length === 0 && <span className="text-gray-600">暂无记录</span>}
        {recent.map((term) => (
          <button
            key={term}
            type="button"
            onClick={() => pickRecent(term)}
            className={`max-w-48 truncate rounded-full px-2.5 py-1 transition ${
              term === wd
                ? 'bg-primary/20 text-primary'
                : 'bg-surface text-gray-300 hover:bg-surface-hover'
            }`}
            title={term}
          >
            {term}
          </button>
        ))}
        {recent.length > 0 && (
          <button
            type="button"
            onClick={clearRecent}
            className="text-[11px] text-gray-600 hover:text-gray-400"
          >
            清空
          </button>
        )}
      </div>

      <div className="mt-3 flex flex-wrap items-center gap-3 text-xs text-gray-500">
        <label className="flex items-center gap-1.5">
          <input
            type="checkbox"
            checked={filterAdult}
            onChange={(e) => {
              const next = e.target.checked;
              setFilterAdult(next);
              if (wd) void run(wd, sources, next);
            }}
            className="accent-primary"
          />
          过滤成人内容
        </label>
        <span>已启用 {sources.length} 个采集站</span>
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
      {outcomeList.length > 0 && (
        <div className="mt-3 flex flex-wrap gap-2">
          {outcomeList.map((o) => (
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

      {searching && results.length === 0 && (
        <div className="mt-10 text-center text-sm text-gray-500">正在搜索…</div>
      )}

      {!searching && !error && wd && results.length === 0 && (
        <div className="mt-10 text-center text-sm text-gray-500">未找到相关结果</div>
      )}

      {results.length > 0 && (
        <div className="mt-5 grid grid-cols-2 gap-3 sm:grid-cols-3 md:grid-cols-4 lg:grid-cols-5">
          {results.map((item) => (
            <ResultCard key={`${item.sourceKey}_${item.vodId}`} item={item} />
          ))}
        </div>
      )}

      {!wd && !searching && results.length === 0 && (
        <div className="mt-10 text-center text-sm text-gray-500">
          输入片名开始搜索，或回到<Link to="/" className="mx-1 text-primary hover:underline">首页</Link>从推荐里挑一部
        </div>
      )}
    </div>
  );
}
