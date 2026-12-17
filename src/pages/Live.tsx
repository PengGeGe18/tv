import { useEffect, useMemo, useRef, useState, type FormEvent } from 'react';
import { Link } from 'react-router-dom';
import { api, type LiveProbeResult } from '@/lib/client-api';
import { useStatus } from '@/lib/status';
import { useLiveSources } from '@/lib/store';
import type { LiveChannel, LiveEpgResponse, LivePlaylistResponse, LiveSourceConfig } from '@/lib/types';
import Player from '@/components/Player';

/** 列表最多渲染的频道数：几千频道的订阅一次性铺开既卡也没有意义 */
const RENDER_LIMIT = 400;
/** 单批测活上限（与服务端一致） */
const PROBE_BATCH = 50;

function fmtTime(ms?: number): string {
  if (!ms) return '';
  const d = new Date(ms);
  const hh = String(d.getHours()).padStart(2, '0');
  const mm = String(d.getMinutes()).padStart(2, '0');
  return `${hh}:${mm}`;
}

function statusClass(r?: LiveProbeResult): string {
  if (!r) return 'bg-gray-600';
  if (r.ok) {
    if (typeof r.kbps === 'number' && r.kbps < 800) return 'bg-amber-400';
    return 'bg-green-500';
  }
  return r.timedOut ? 'bg-amber-500' : 'bg-red-500';
}

function statusTitle(r?: LiveProbeResult): string {
  if (!r) return '未测活';
  if (r.ok) {
    const parts = [`可播（${r.level || 'head'}）`];
    if (typeof r.ms === 'number') parts.push(`${r.ms}ms`);
    if (typeof r.kbps === 'number') parts.push(`${r.kbps}kbps`);
    if (r.codec) parts.push(r.codec);
    return parts.join(' · ');
  }
  return r.error || '不可用';
}

export default function Live() {
  const { liveSources, load, add, remove, seedIfEmpty } = useLiveSources();
  const { status } = useStatus();

  const [activeKey, setActiveKey] = useState('');
  const [playlist, setPlaylist] = useState<LivePlaylistResponse | null>(null);
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState('');

  const [group, setGroup] = useState('');
  const [query, setQuery] = useState('');
  const [probeResults, setProbeResults] = useState<Record<string, LiveProbeResult>>({});
  const [probing, setProbing] = useState(false);
  const probeCtrl = useRef<AbortController | null>(null);

  const [playing, setPlaying] = useState<LiveChannel | null>(null);
  const [playError, setPlayError] = useState('');
  const [epg, setEpg] = useState<LiveEpgResponse | null>(null);

  const [name, setName] = useState('');
  const [url, setUrl] = useState('');
  const [epgUrl, setEpgUrl] = useState('');
  const [showAdd, setShowAdd] = useState(false);
  const [msg, setMsg] = useState('');

  useEffect(() => {
    void load();
  }, [load]);

  useEffect(() => {
    const defaults = status?.defaultLiveSources;
    if (defaults && defaults.length > 0) {
      void seedIfEmpty(defaults);
    }
  }, [status, seedIfEmpty]);

  // 默认选中第一个直播源
  useEffect(() => {
    if (!activeKey && liveSources.length > 0) setActiveKey(liveSources[0].key);
  }, [activeKey, liveSources]);

  const activeSource: LiveSourceConfig | undefined = useMemo(
    () => liveSources.find((s) => s.key === activeKey),
    [liveSources, activeKey]
  );

  const loadPlaylist = (force = false) => {
    if (!activeSource) return;
    const ctrl = new AbortController();
    setLoading(true);
    setError('');
    setPlaylist(null);
    setProbeResults({});
    setPlaying(null);
    setPlayError('');
    setGroup('');
    void api
      .livePlaylist(activeSource.url, force, ctrl.signal)
      .then((p) => setPlaylist(p))
      .catch((err) => {
        if (ctrl.signal.aborted) return;
        setError(err instanceof Error ? err.message : '直播订阅加载失败');
      })
      .finally(() => setLoading(false));
  };

  useEffect(() => {
    if (!activeSource) return;
    const ctrl = new AbortController();
    setLoading(true);
    setError('');
    setPlaylist(null);
    setProbeResults({});
    setPlaying(null);
    setPlayError('');
    setGroup('');
    void api
      .livePlaylist(activeSource.url, false, ctrl.signal)
      .then((p) => setPlaylist(p))
      .catch((err) => {
        if (ctrl.signal.aborted) return;
        setError(err instanceof Error ? err.message : '直播订阅加载失败');
      })
      .finally(() => setLoading(false));
    return () => ctrl.abort();
    // 只在切换订阅时重新拉取
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [activeSource?.url]);

  // 播放时按需拉取 EPG
  useEffect(() => {
    const channel = playing;
    if (!channel || !activeSource?.epg || !channel.tvgId) {
      setEpg(null);
      return;
    }
    let cancelled = false;
    const ctrl = new AbortController();
    void api
      .liveEpg(activeSource.epg, channel.tvgId, false, ctrl.signal)
      .then((e) => {
        if (!cancelled) setEpg(e);
      })
      .catch(() => {
        if (!cancelled) setEpg(null);
      });
    return () => {
      cancelled = true;
      ctrl.abort();
    };
  }, [playing, activeSource?.epg]);

  const channels = playlist?.channels ?? [];
  const filtered = useMemo(() => {
    const q = query.trim().toLowerCase();
    return channels.filter((c) => {
      if (group && c.group !== group) return false;
      if (!q) return true;
      return c.name.toLowerCase().includes(q) || (c.tvgId || '').toLowerCase().includes(q);
    });
  }, [channels, group, query]);

  const visible = filtered.slice(0, RENDER_LIMIT);

  const probe = (list: LiveChannel[]) => {
    if (!list.length || probing) return;
    probeCtrl.current?.abort();
    const ctrl = new AbortController();
    probeCtrl.current = ctrl;
    setProbing(true);
    const targets = list.slice(0, PROBE_BATCH).map((c) => c.url);
    void api
      .liveProbeStream(
        targets,
        (r) => setProbeResults((prev) => ({ ...prev, [r.url]: r })),
        ctrl.signal
      )
      .catch((err) => {
        if (ctrl.signal.aborted) return;
        setMsg(err instanceof Error ? err.message : '测活失败');
      })
      .finally(() => {
        if (probeCtrl.current === ctrl) setProbing(false);
      });
  };

  const submitSource = async (e: FormEvent) => {
    e.preventDefault();
    const n = name.trim();
    const u = url.trim();
    const epgValue = epgUrl.trim();
    if (!n || !u) {
      setMsg('名称与订阅地址不能为空');
      return;
    }
    if (!/^https?:\/\//i.test(u) || (epgValue && !/^https?:\/\//i.test(epgValue))) {
      setMsg('地址必须以 http:// 或 https:// 开头');
      return;
    }
    await add({ name: n, url: u, epg: epgValue || undefined });
    setName('');
    setUrl('');
    setEpgUrl('');
    setMsg('已添加');
    setShowAdd(false);
  };

  const probedOk = Object.values(probeResults).filter((r) => r.ok).length;

  return (
    <div>
      <div className="mb-4 flex flex-wrap items-center justify-between gap-3">
        <div className="flex items-center gap-3">
          <h1 className="text-xl font-semibold">直播</h1>
          <Link to="/" className="text-xs text-gray-400 hover:text-gray-200">
            ← 返回首页
          </Link>
        </div>
        <div className="flex items-center gap-2">
          <button
            type="button"
            onClick={() => setShowAdd((v) => !v)}
            className="rounded border border-white/10 px-3 py-1 text-xs text-gray-300 hover:bg-surface-hover"
          >
            {showAdd ? '收起' : '+ 添加直播源'}
          </button>
          {activeSource && (
            <a
              href={api.liveExportUrl(activeSource.url)}
              className="rounded border border-white/10 px-3 py-1 text-xs text-gray-300 hover:bg-surface-hover"
            >
              导出 M3U
            </a>
          )}
          <Link to="/sources" className="text-xs text-primary hover:underline">
            订阅导入 →
          </Link>
        </div>
      </div>

      {showAdd && (
        <form onSubmit={submitSource} className="mb-4 grid gap-2 rounded-lg border border-white/5 bg-surface p-3 sm:grid-cols-[1fr_2fr_2fr_auto]">
          <input
            value={name}
            onChange={(e) => setName(e.target.value)}
            placeholder="订阅名称"
            className="rounded-lg border border-gray-700 bg-black/30 px-3 py-2 text-sm outline-none focus:border-primary"
          />
          <input
            value={url}
            onChange={(e) => setUrl(e.target.value)}
            placeholder="M3U 订阅地址（https://.../list.m3u）"
            className="rounded-lg border border-gray-700 bg-black/30 px-3 py-2 text-sm outline-none focus:border-primary"
          />
          <input
            value={epgUrl}
            onChange={(e) => setEpgUrl(e.target.value)}
            placeholder="XMLTV 节目单地址（可选）"
            className="rounded-lg border border-gray-700 bg-black/30 px-3 py-2 text-sm outline-none focus:border-primary"
          />
          <button type="submit" className="rounded-lg bg-primary px-4 py-2 text-sm font-medium text-white">
            添加
          </button>
        </form>
      )}
      {msg && <p className="mb-3 text-xs text-gray-400">{msg}</p>}

      {liveSources.length === 0 ? (
        <div className="rounded-lg border border-dashed border-white/10 p-8 text-center text-sm text-gray-500">
          还没有直播源。可在上方添加 M3U 订阅，或在「源管理」中通过订阅链接批量导入。
        </div>
      ) : (
        <div className="grid gap-4 lg:grid-cols-[260px_1fr]">
          <aside className="space-y-1">
            {liveSources.map((s) => (
              <div
                key={s.key}
                className={`flex items-center gap-2 rounded-lg px-3 py-2 ${
                  s.key === activeKey ? 'bg-primary/20 text-white' : 'bg-surface text-gray-300 hover:bg-surface-hover'
                }`}
              >
                <button type="button" onClick={() => setActiveKey(s.key)} className="min-w-0 flex-1 text-left">
                  <div className="truncate text-sm">{s.name}</div>
                  <div className="truncate text-[11px] text-gray-500">{s.epg ? '含 EPG' : '无节目单'}</div>
                </button>
                <button
                  type="button"
                  onClick={() => {
                    if (!confirm(`确定删除「${s.name}」？`)) return;
                    void remove(s.key);
                    if (s.key === activeKey) setActiveKey('');
                  }}
                  className="rounded px-1 text-xs text-red-400 hover:bg-red-500/10"
                >
                  删除
                </button>
              </div>
            ))}
          </aside>

          <section>
            <div className="mb-3 flex flex-wrap items-center gap-2">
              <select
                value={group}
                onChange={(e) => setGroup(e.target.value)}
                className="rounded-lg border border-gray-700 bg-black/30 px-2 py-1.5 text-xs outline-none focus:border-primary"
              >
                <option value="">全部分组</option>
                {(playlist?.groups ?? []).map((g) => (
                  <option key={g} value={g}>
                    {g}
                  </option>
                ))}
              </select>
              <input
                value={query}
                onChange={(e) => setQuery(e.target.value)}
                placeholder="搜索频道"
                className="w-40 rounded-lg border border-gray-700 bg-black/30 px-2 py-1.5 text-xs outline-none focus:border-primary"
              />
              <button
                type="button"
                onClick={() => probe(visible)}
                disabled={probing || visible.length === 0}
                className="rounded-lg bg-primary px-3 py-1.5 text-xs font-medium text-white disabled:opacity-50"
              >
                {probing ? '测活中…' : `测活本组（≤${PROBE_BATCH}）`}
              </button>
              <button
                type="button"
                onClick={() => loadPlaylist(true)}
                disabled={loading}
                className="rounded border border-white/10 px-3 py-1.5 text-xs text-gray-300 hover:bg-surface-hover disabled:opacity-50"
              >
                刷新订阅
              </button>
              <span className="text-[11px] text-gray-500">
                {filtered.length} 个频道
                {Object.keys(probeResults).length > 0 && ` · 可播 ${probedOk}/${Object.keys(probeResults).length}`}
              </span>
            </div>

            {loading && <div className="py-10 text-center text-sm text-gray-500">正在加载订阅…</div>}
            {error && (
              <div className="rounded-lg border border-red-500/30 bg-red-500/10 px-4 py-3 text-sm text-red-300">
                <p>{error}</p>
                <div className="mt-2 flex flex-wrap items-center gap-3">
                  <Link
                    to="/"
                    className="rounded border border-white/20 px-3 py-1 text-xs text-gray-200 hover:bg-white/10"
                  >
                    ← 返回首页
                  </Link>
                  <button
                    type="button"
                    onClick={() => loadPlaylist(true)}
                    className="text-xs text-primary hover:underline"
                  >
                    重试
                  </button>
                  <span className="text-[11px] text-gray-500">也可以在左侧切换其它直播源</span>
                </div>
              </div>
            )}

            {playing && (
              <div className="mb-4">
                <div className="mb-1 flex items-center justify-between gap-3 text-sm">
                  <span className="truncate font-medium text-gray-100">{playing.name}</span>
                  <button
                    type="button"
                    onClick={() => {
                      setPlaying(null);
                      setPlayError('');
                    }}
                    className="shrink-0 rounded border border-white/10 px-2 py-1 text-xs text-gray-300 hover:bg-surface-hover"
                  >
                    ← 返回频道列表
                  </button>
                </div>
                <Player
                  key={playing.url}
                  url={playing.url}
                  live
                  onError={() => setPlayError('该频道源加载失败（可能已失效或需要特定网络环境）')}
                />
                {playError && (
                  <div className="mt-2 flex flex-wrap items-center gap-3 rounded-lg border border-red-500/30 bg-red-500/10 px-3 py-2 text-xs text-red-300">
                    <span>{playError}</span>
                    <button
                      type="button"
                      onClick={() => {
                        setPlaying(null);
                        setPlayError('');
                      }}
                      className="rounded border border-white/20 px-2 py-0.5 text-gray-200 hover:bg-white/10"
                    >
                      ← 返回频道列表
                    </button>
                  </div>
                )}
                {epg?.current && (
                  <div className="mt-2 rounded-lg bg-surface px-3 py-2 text-xs text-gray-400">
                    正在播出：{fmtTime(epg.current.start)} {epg.current.title}
                    {epg.next && ` · 下一档 ${fmtTime(epg.next.start)} ${epg.next.title}`}
                  </div>
                )}
                {!epg?.current && activeSource?.epg && playing.tvgId && (
                  <div className="mt-2 text-[11px] text-gray-600">节目单暂无该频道数据</div>
                )}
              </div>
            )}

            {!loading && !error && playlist && visible.length === 0 && (
              <div className="py-10 text-center text-sm text-gray-500">没有匹配的频道</div>
            )}

            {!loading && !error && channels.length > 0 && (
              <ul className="max-h-[65vh] overflow-y-auto rounded-lg border border-white/5">
                {visible.map((c) => {
                  const r = probeResults[c.url];
                  return (
                    <li
                      key={c.id + c.url}
                      className={`flex items-center gap-2 border-b border-white/5 px-3 py-2 last:border-0 ${
                        playing?.url === c.url ? 'bg-primary/10' : ''
                      }`}
                    >
                      <span className={`h-2 w-2 shrink-0 rounded-full ${statusClass(r)}`} title={statusTitle(r)} />
                      <button
                        type="button"
                        onClick={() => {
                          setPlaying(c);
                          setPlayError('');
                        }}
                        className="min-w-0 flex-1 text-left"
                        title={c.url}
                      >
                        <div className="truncate text-sm text-gray-100">{c.name}</div>
                        <div className="truncate text-[11px] text-gray-500">
                          {c.group || '未分组'}
                          {c.tvgId ? ` · ${c.tvgId}` : ''}
                          {r?.ok && typeof r.kbps === 'number' ? ` · ${r.kbps}kbps` : ''}
                          {r?.ok && r.codec ? ` · ${r.codec.split(',')[0]}` : ''}
                        </div>
                      </button>
                      <button
                        type="button"
                        onClick={() => probe([c])}
                        disabled={probing}
                        className="rounded px-2 py-1 text-[11px] text-gray-400 hover:bg-surface-hover disabled:opacity-40"
                      >
                        测活
                      </button>
                    </li>
                  );
                })}
              </ul>
            )}

            {filtered.length > RENDER_LIMIT && (
              <p className="mt-2 text-[11px] text-gray-600">
                仅显示前 {RENDER_LIMIT} 个频道，可用分组或搜索缩小范围
              </p>
            )}
          </section>
        </div>
      )}
    </div>
  );
}
