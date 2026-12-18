import { useEffect, useRef } from 'react';
import Artplayer from 'artplayer';
import Hls from 'hls.js';
import mpegts from 'mpegts.js';
import { liveStreamUrl, proxyUrl } from '@/lib/proxy';

interface PlayerProps {
  /** 上游原始地址（会自动包进本站代理） */
  url: string;
  poster?: string;
  /** 直播流：走 /api/live/stream 代理（长连接，不重写 m3u8 分片为点播代理） */
  live?: boolean;
  /** 起播位置（秒）：从观看历史续播时传入 */
  startTime?: number;
  /** 播放进度回调（秒）：用于记录观看历史，调用方自行节流 */
  onProgress?: (position: number, duration: number) => void;
  /** 播放失败（分片/清单加载不出来）时回调，便于上层给出返回入口 */
  onError?: () => void;
}

export default function Player({ url, poster, live, startTime, onProgress, onError }: PlayerProps) {
  const containerRef = useRef<HTMLDivElement>(null);
  const artRef = useRef<Artplayer | null>(null);
  // 用 ref 持有回调，避免调用方每次渲染传入新函数导致播放器重建
  const onErrorRef = useRef(onError);
  onErrorRef.current = onError;
  const onProgressRef = useRef(onProgress);
  onProgressRef.current = onProgress;
  // 续播位置只在新播放器就绪时消费一次，后续章节切换/进度更新不需要重建播放器
  const startTimeRef = useRef(startTime);
  startTimeRef.current = startTime;

  useEffect(() => {
    if (!containerRef.current || !url) return;

    const proxied = live ? liveStreamUrl(url) : proxyUrl(url);
    const isM3u8 = /\.m3u8(\?|#|$)/i.test(url);
    const isFlv = /\.flv(\?|#|$)/i.test(url);
    let hls: Hls | null = null;
    let flvPlayer: mpegts.Player | null = null;

    // Artplayer 的 poster 必须是 string：传 undefined 会直接抛错，把整个应用打成黑屏
    let art: Artplayer;
    try {
      art = new Artplayer({
        container: containerRef.current,
        url: proxied,
        poster: poster || '',
        type: isM3u8 || isFlv ? 'custom' : 'auto',
        autoplay: true,
        setting: true,
        pip: true,
        fullscreen: true,
        playbackRate: true,
        aspectRatio: true,
        autoSize: false,
        autoMini: true,
        volume: 1,
        theme: '#3b82f6',
        customType: {
          custom: (video: HTMLVideoElement) => {
            // 原生 video 报错（直播源不可达时最常见）也走统一失败回调
            video.addEventListener('error', () => onErrorRef.current?.());
            if (isM3u8) {
              if (Hls.isSupported()) {
                hls = new Hls({ enableWorker: true, lowLatencyMode: false });
                hls.on(Hls.Events.ERROR, (_event, data) => {
                  if (data.fatal) onErrorRef.current?.();
                });
                hls.loadSource(proxied);
                hls.attachMedia(video);
              } else {
                // Safari / WebView 原生 HLS
                video.src = proxied;
              }
            } else if (isFlv && mpegts.getFeatureList().mseLivePlayback) {
              flvPlayer = mpegts.createPlayer({ type: 'flv', url: proxied, isLive: true });
              flvPlayer.on(mpegts.Events.ERROR, () => onErrorRef.current?.());
              flvPlayer.attachMediaElement(video);
              flvPlayer.load();
            } else {
              video.src = proxied;
            }
          },
        },
      });
    } catch (err) {
      // 播放器初始化失败不应该把整个页面打成黑屏：交给上层展示返回入口
      console.error('播放器初始化失败', err);
      onErrorRef.current?.();
      return;
    }
    artRef.current = art;

    // 续播：等媒体可播放后再跳转，否则设置 currentTime 会被元数据加载覆盖
    art.on('ready', () => {
      const start = startTimeRef.current;
      if (!start || !Number.isFinite(start) || start <= 1) return;
      try {
        art.currentTime = start;
      } catch {
        // 部分直链不允许 seek，忽略即可
      }
    });
    // 进度回调：调用方按需节流后写观看历史
    art.on('video:timeupdate', () => {
      onProgressRef.current?.(art.currentTime || 0, art.duration || 0);
    });

    return () => {
      // 必须先停掉媒体：art.destroy() 之外还要中断 Hls/mpegts 与 <video>，
      // 否则切换频道时旧的直播流会在后台继续出声（同时只有一路音频）
      try {
        const video = art.video;
        if (video) {
          video.pause();
          video.muted = true;
          video.removeAttribute('src');
          video.load();
        }
        hls?.stopLoad();
        hls?.detachMedia();
        hls?.destroy();
        flvPlayer?.pause();
        flvPlayer?.unload();
        flvPlayer?.detachMediaElement();
        flvPlayer?.destroy();
        art.destroy(true);
      } catch (err) {
        console.error('播放器销毁失败', err);
      } finally {
        hls = null;
        flvPlayer = null;
        artRef.current = null;
        // 兜底：清掉容器里残留的 video，防止任何实例继续播放
        if (containerRef.current) containerRef.current.innerHTML = '';
      }
    };
  }, [url, poster, live]);

  return (
    <div
      ref={containerRef}
      className="aspect-video w-full overflow-hidden rounded-lg bg-black"
    />
  );
}
