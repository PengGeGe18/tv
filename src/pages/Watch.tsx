import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { Link, useSearchParams } from 'react-router-dom';
import { useQueryClient } from '@tanstack/react-query';
import { api } from '@/lib/client-api';
import { historyKey, useHistory } from '@/lib/history-store';
import type { SourceConfig, VideoDetail } from '@/lib/types';
import Player from '@/components/Player';
import { DOWNLOAD_QUERY_KEY } from '@/components/DownloadPanel';

const QUALITY_TIERS: Array<[number, string]> = [
  [2160, '4K'],
  [1440, '2K'],
  [1080, '1080P'],
  [720, '720P'],
  [540, '540P'],
  [480, '480P'],
  [360, '360P'],
];

/** 高度 → 展示档位：就近取档（15% 容差，兼容采集站裁边） */
function qualityLabel(height?: number): string | undefined {
  if (!height || height <= 0) return undefined;
  let best: [number, string] | undefined;
  for (const tier of QUALITY_TIERS) {
    if (Math.abs(tier[0] - height) > tier[0] * 0.15) continue;
    if (!best || Math.abs(tier[0] - height) < Math.abs(best[0] - height)) best = tier;
  }
  return best ? best[1] : `${height}P`;
}

function parseSource(raw: string | null): SourceConfig | null {
  if (!raw) return null;
  try {
    const parsed = JSON.parse(raw) as Partial<SourceConfig>;
    if (!parsed.key || !parsed.name || !parsed.url) return null;
    return parsed as SourceConfig;
  } catch {
    return null;
  }
}

export default function Watch() {
  const [params, setParams] = useSearchParams();
  const source = useMemo(() => parseSource(params.get('source')), [params]);
  const id = params.get('id') || '';
  const title = params.get('name') || '';
  const pic = params.get('pic') || undefined;
  // 集数：链接上带了 index 就用它，否则沿用观看历史里上次看到的集数
  const rawIndex = Number(params.get('index') ?? NaN);
  const indexParam = Number.isFinite(rawIndex) && rawIndex >= 0 ? rawIndex : null;
  // 续播位置（秒）：从观看历史进入时带上
  const rawStart = Number(params.get('t') ?? 0);
  const resumeAt = Number.isFinite(rawStart) && rawStart > 1 ? rawStart : 0;

  const [detail, setDetail] = useState<VideoDetail | null>(null);
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState('');
  /** 画质探测结果：label 有值=探到档位；error=这次没探到；都没有=源站不给画质信息 */
  const [quality, setQuality] = useState<{ label?: string; error?: string } | null>(null);

  useEffect(() => {
    if (!source || !id) return;
    let cancelled = false;
    const ctrl = new AbortController();
    setQuality(null);
    void api
      .qualityProbeStream(
        [{ source, id }],
        (r) => {
          if (cancelled) return;
          setQuality({ label: qualityLabel(r.height), error: r.error });
        },
        ctrl.signal
      )
      .catch(() => {
        if (!cancelled) setQuality({ error: '探测失败' });
      });
    return () => {
      cancelled = true;
      ctrl.abort();
    };
  }, [source, id]);

  useEffect(() => {
    if (!source || !id) return;
    let cancelled = false;
    const ctrl = new AbortController();
    setLoading(true);
    setError('');
    setDetail(null);
    void api
      .detail(id, source, ctrl.signal)
      .then((d) => {
        if (!cancelled) setDetail(d);
      })
      .catch((err) => {
        if (cancelled) return;
        setError(err instanceof Error ? err.message : '加载详情失败');
      })
      .finally(() => {
        if (!cancelled) setLoading(false);
      });
    return () => {
      cancelled = true;
      ctrl.abort();
    };
  }, [source, id]);

  const episodes = detail?.episodes ?? [];
  // 上次看到第几集：仅在链接没指定 index 时兜底
  const savedEntry = useMemo(() => {
    if (!source || !id) return undefined;
    return useHistory.getState().items.find((it) => historyKey(it) === historyKey({ sourceUrl: source.url, id }));
  }, [source, id]);
  const safeIndex = Math.min(
    Math.max(indexParam ?? savedEntry?.index ?? 0, 0),
    Math.max(episodes.length - 1, 0)
  );
  const currentUrl = episodes[safeIndex] ?? '';
  const info = detail?.videoInfo;

  /** 写观看历史：同一视频只保留一条，未提供的字段沿用上一次的记录 */
  const record = useCallback(
    (patch: { index?: number; position?: number; duration?: number }) => {
      if (!source || !id) return;
      const prev = useHistory.getState().items.find(
        (it) => historyKey(it) === historyKey({ sourceUrl: source.url, id })
      );
      useHistory.getState().upsert({
        id,
        name: info?.title || title || prev?.name || id,
        pic: pic || info?.cover || prev?.pic,
        sourceKey: source.key,
        sourceName: source.name,
        sourceUrl: source.url,
        isAdult: source.isAdult,
        index: patch.index ?? prev?.index ?? safeIndex,
        position: patch.position ?? prev?.position ?? resumeAt,
        duration: patch.duration || prev?.duration || 0,
        total: episodes.length || prev?.total || 0,
        updatedAt: Date.now(),
      });
    },
    [source, id, info, title, pic, safeIndex, resumeAt, episodes.length]
  );

  // 进入详情、切换集数时先落一条记录，保证历史页能拿到标题/封面/集数
  useEffect(() => {
    if (!detail) return;
    record({ index: safeIndex });
  }, [detail, safeIndex, record]);

  // 进度回调节流：每 10 秒最多写一次，避免频繁落盘
  const lastReportRef = useRef(0);
  const handleProgress = useCallback(
    (position: number, duration: number) => {
      const now = Date.now();
      if (now - lastReportRef.current < 10_000) return;
      lastReportRef.current = now;
      record({ position, duration });
    },
    [record]
  );

  const [dlMsg, setDlMsg] = useState('');
  const [dlStarting, setDlStarting] = useState(false);
  const queryClient = useQueryClient();

  /** 整集下载：交给后端解析播放列表并落盘，避免浏览器 Blob 下载在桌面端失效 */
  const startDownload = async () => {
    if (!currentUrl) return;
    setDlStarting(true);
    setDlMsg('');
    try {
      const name = info?.title || title || '视频';
      const suffix = episodes.length > 1 ? ` 第${safeIndex + 1}集` : '';
      await api.startDownload(currentUrl, `${name}${suffix}`);
      setDlMsg('已加入下载队列，进度见右下角');
      await queryClient.invalidateQueries({ queryKey: DOWNLOAD_QUERY_KEY });
    } catch (err) {
      setDlMsg(err instanceof Error ? err.message : '下载失败');
    } finally {
      setDlStarting(false);
    }
  };

  const selectEpisode = (i: number) => {
    setParams((prev) => {
      prev.set('index', String(i));
      return prev;
    });
  };

  return (
    <div>
      <Link to="/search" className="text-sm text-gray-400 hover:text-gray-200">
        ← 返回搜索
      </Link>

      <h1 className="mt-2 flex flex-wrap items-center gap-2 text-xl font-semibold">
        {info?.title || title || '加载中…'}
        {quality?.label && (
          <span className="rounded bg-green-500/15 px-1.5 py-0.5 text-[11px] font-normal text-green-400" title="解析播放列表得到的档位">
            {quality.label}
          </span>
        )}
        {quality && !quality.label && (
          <span
            className="rounded bg-white/5 px-1.5 py-0.5 text-[11px] font-normal text-gray-400"
            title={quality.error ? `本次没测到画质：${quality.error}` : '单码率或直链，播放列表里没有画质信息'}
          >
            {quality.error ? '未测到' : '画质未知'}
          </span>
        )}
      </h1>
      {(info?.year || info?.area || info?.typeName) && (
        <div className="mt-1 flex flex-wrap gap-x-3 text-xs text-gray-500">
          {info?.typeName && <span>{info.typeName}</span>}
          {info?.year && <span>{info.year}</span>}
          {info?.area && <span>{info.area}</span>}
          {info?.remarks && <span className="text-amber-400">{info.remarks}</span>}
        </div>
      )}

      <div className="mt-4 grid gap-5 lg:grid-cols-[1fr_280px]">
        <div>
          {loading && <div className="aspect-video w-full rounded-lg bg-surface" />}
          {error && (
            <div className="aspect-video w-full rounded-lg border border-red-500/30 bg-red-500/10 p-4 text-sm text-red-300">
              {error}
            </div>
          )}
          {!loading && !error && currentUrl && (
            <Player
              key={currentUrl}
              url={currentUrl}
              poster={pic || info?.cover}
              startTime={resumeAt}
              onProgress={handleProgress}
            />
          )}
          {!loading && !error && currentUrl && (
            <div className="mt-2 flex flex-wrap items-center gap-3">
              <button
                type="button"
                onClick={() => void startDownload()}
                disabled={dlStarting}
                className="rounded-lg border border-white/10 px-3 py-1.5 text-xs text-gray-200 hover:bg-surface-hover disabled:opacity-50"
              >
                {dlStarting ? '正在加入…' : '⤓ 下载本集'}
              </button>
              <span className="text-[11px] text-gray-500">
                {dlMsg || '保存到 ~/Downloads/tv，进度见右下角'}
              </span>
            </div>
          )}
          {!loading && !error && !currentUrl && (
            <div className="aspect-video w-full rounded-lg bg-surface p-4 text-sm text-gray-500">
              暂无可用播放地址
            </div>
          )}

          {(info?.actor || info?.director || info?.desc) && (
            <div className="mt-4 space-y-2 text-sm text-gray-300">
              {info?.director && (
                <p>
                  <span className="text-gray-500">导演：</span>
                  {info.director}
                </p>
              )}
              {info?.actor && (
                <p>
                  <span className="text-gray-500">主演：</span>
                  {info.actor}
                </p>
              )}
              {info?.desc && (
                <p className="whitespace-pre-wrap text-gray-400">{info.desc}</p>
              )}
            </div>
          )}
        </div>

        <aside className="rounded-lg bg-surface p-3">
          <div className="mb-2 text-sm font-medium text-gray-200">
            选集 {episodes.length > 0 && <span className="text-gray-500">({episodes.length})</span>}
          </div>
          {episodes.length === 0 && !loading && (
            <div className="text-xs text-gray-500">暂无分集</div>
          )}
          <div className="grid max-h-[60vh] grid-cols-3 gap-1.5 overflow-y-auto sm:grid-cols-4 lg:grid-cols-3">
            {episodes.map((_, i) => (
              <button
                key={i}
                onClick={() => selectEpisode(i)}
                className={`rounded px-1 py-1.5 text-xs transition ${
                  i === safeIndex
                    ? 'bg-primary text-white'
                    : 'bg-surface-hover text-gray-300 hover:bg-white/10'
                }`}
              >
                {i + 1}
              </button>
            ))}
          </div>
        </aside>
      </div>
    </div>
  );
}
