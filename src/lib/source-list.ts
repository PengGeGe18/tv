import type { SourceListPayload } from './types';

/**
 * 源列表 JSON 的纯解析层：字段裁剪、URL 归一化、去重与上限。
 * 不涉及网络与 SSRF（用于本地文件 / 粘贴导入，内容由用户主动提供）。
 *
 * 支持两种形态（与原始项目保持一致）：
 * 1. 完整格式：{ name?, sources: [...点播源], liveSources: [...直播源] }
 * 2. 老格式 / 裸数组：[{ name, url, detail?, isAdult? }, ...]
 */

export const MAX_VOD_SOURCES = 100;

function hostnameOf(url: string): string {
  try {
    return new URL(url).hostname;
  } catch {
    return url;
  }
}

function optionalString(raw: unknown): string | undefined {
  return typeof raw === 'string' && raw.trim() ? raw.trim() : undefined;
}

/**
 * 规范化为 http(s) 地址：trim、剥掉结尾空的 ?/#、校验合法性；点播源再去掉尾部斜杠。
 * 同一地址带不带尾斜杠、尾随空 ? 应视为同一个源，否则会被重复导入。
 */
export function normalizeSourceUrl(raw: unknown): string | undefined {
  if (typeof raw !== 'string') return undefined;
  const trimmed = raw.trim();
  if (!trimmed || !/^https?:\/\//i.test(trimmed)) return undefined;
  const withoutEmptyTail = trimmed.replace(/[?#]+$/, '');
  try {
    new URL(withoutEmptyTail);
  } catch {
    return undefined;
  }
  return withoutEmptyTail.replace(/\/+$/, '');
}

interface RawItem {
  name?: unknown;
  url?: unknown;
  detail?: unknown;
  isAdult?: unknown;
  epg?: unknown;
}

/**
 * 解析源列表 JSON。
 * @throws 内容既无点播源也无直播源时抛错（提示格式问题）
 */
export function parseSourceListPayload(json: unknown): SourceListPayload {
  const asArray = Array.isArray(json) ? json : null;
  const asObject = asArray
    ? null
    : (json as { name?: unknown; sources?: unknown; liveSources?: unknown } | null);

  const rawVod: RawItem[] = asArray
    ? asArray
    : Array.isArray(asObject?.sources)
      ? (asObject?.sources as RawItem[])
      : [];
  const rawLive: RawItem[] = Array.isArray(asObject?.liveSources)
    ? (asObject?.liveSources as RawItem[])
    : [];

  if (rawVod.length === 0 && rawLive.length === 0) {
    throw new Error('JSON 内容格式不正确：缺少 sources 数组，或不是源对象数组');
  }

  // 先去重再截断：上限按去重后的有效条目计，前段重复不挤占名额
  const seenVod = new Set<string>();
  const sources: SourceListPayload['sources'] = [];
  for (const s of rawVod) {
    if (sources.length >= MAX_VOD_SOURCES) break;
    const url = normalizeSourceUrl(s?.url);
    if (!url || seenVod.has(url)) continue;
    seenVod.add(url);
    sources.push({
      name: optionalString(s?.name) || hostnameOf(url),
      url,
      detail: optionalString(s?.detail),
      isAdult: s?.isAdult === true,
    });
  }

  const seenLive = new Set<string>();
  const liveSources: SourceListPayload['liveSources'] = [];
  for (const s of rawLive) {
    const url = normalizeSourceUrl(s?.url);
    if (!url || seenLive.has(url)) continue;
    seenLive.add(url);
    liveSources.push({
      name: optionalString(s?.name) || hostnameOf(url),
      url,
      epg: optionalString(s?.epg),
    });
  }

  const name = asObject ? optionalString(asObject.name) : undefined;

  return { name, sources, liveSources };
}
