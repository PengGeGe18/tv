import { useState } from 'react';
import { proxyUrl } from '@/lib/proxy';

export type ImageMode = 'direct' | 'proxy' | null | undefined;

/**
 * 图片地址候选顺序：默认走同源代理（可补 Referer、绕开直连超时），
 * 代理失败再退回直连（部分图床对代理侧指纹反爬，但浏览器直连可过）。
 */
export function imageCandidates(src: string, mode?: ImageMode): string[] {
  return mode === 'direct' ? [src, proxyUrl(src)] : [proxyUrl(src), src];
}

export default function PosterImage({
  src,
  alt,
  className,
  mode,
  placeholder = '无封面',
}: {
  src?: string;
  alt: string;
  className?: string;
  mode?: ImageMode;
  placeholder?: string;
}) {
  const candidates = src ? imageCandidates(src, mode) : [];
  const [index, setIndex] = useState(0);
  const [lastSrc, setLastSrc] = useState(src);
  // src 变化（如切换推荐 tab）时重置尝试进度
  if (src !== lastSrc) {
    setLastSrc(src);
    setIndex(0);
  }

  const current = candidates[index];
  if (!current) {
    return (
      <div className="flex h-full w-full items-center justify-center bg-white/5 text-[10px] text-gray-500">
        {placeholder}
      </div>
    );
  }

  return (
    <img
      src={current}
      alt={alt}
      loading="lazy"
      className={className}
      onError={() => setIndex((i) => i + 1)}
    />
  );
}
