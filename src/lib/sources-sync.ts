import { db } from './db';
import { api } from './client-api';
import { persistSourcesFile, useLiveSources, useSources } from './store';
import type { AuthStatusResponse } from './types';

export interface BootstrapResult {
  /** 本次启动是否以配置文件为准（true 时不再播种默认源，避免复活用户删掉的条目） */
  fromFile: boolean;
  /** 配置文件绝对路径（后端返回，失败时为空串） */
  path: string;
}

const SUB_SYNC_KEY = 'tv:subscription-sync';

function uniqueKey(base: string, used: Set<string>): string {
  let key = base;
  let i = 1;
  while (used.has(key)) key = `${base}_${i++}`;
  used.add(key);
  return key;
}

/**
 * 启动时的源列表引导：
 * 1. 配置文件存在 → 以文件为准覆盖本地库（多端/重装后配置不丢）；
 * 2. 文件不存在 → 保留本地库，由调用方决定是否播种默认源，随后写盘。
 */
export async function bootstrapSources(): Promise<BootstrapResult> {
  let file: Awaited<ReturnType<typeof api.loadSourcesFile>> | null = null;
  try {
    file = await api.loadSourcesFile();
  } catch {
    file = null;
  }

  if (file?.exists) {
    await db.transaction('rw', db.sources, db.liveSources, async () => {
      await db.sources.clear();
      await db.liveSources.clear();
      const now = Date.now();
      const used = new Set<string>();
      let order = 0;
      for (const s of file!.sources) {
        await db.sources.add({
          key: uniqueKey(s.key || `src_file_${order}`, used),
          name: s.name,
          url: s.url,
          isAdult: s.isAdult,
          enabled: true,
          order: order++,
          createdAt: now,
        });
      }
      let liveOrder = 0;
      for (const l of file!.liveSources) {
        await db.liveSources.add({
          key: uniqueKey(l.key || `live_file_${liveOrder}`, used),
          name: l.name,
          url: l.url,
          epg: l.epg,
          enabled: true,
          order: liveOrder++,
          createdAt: now,
        });
      }
    });
  }

  await Promise.all([useSources.getState().load(), useLiveSources.getState().load()]);
  return { fromFile: !!file?.exists, path: file?.path ?? '' };
}

/** 预置订阅（DEFAULT_SUBSCRIPTIONS）：按 refreshDays 拉取并导入点播源 + 直播源 */
export async function syncDefaultSubscriptions(
  subs: AuthStatusResponse['defaultSubscriptions'] | undefined
): Promise<void> {
  if (!subs || subs.length === 0) return;
  let synced: Record<string, number> = {};
  try {
    synced = JSON.parse(localStorage.getItem(SUB_SYNC_KEY) || '{}') as Record<string, number>;
  } catch {
    synced = {};
  }
  const now = Date.now();
  for (const sub of subs) {
    const last = synced[sub.url] ?? 0;
    const refreshMs = Math.max(1, sub.refreshDays ?? 1) * 24 * 60 * 60 * 1000;
    if (now - last < refreshMs) continue;
    try {
      const payload = await api.fetchSourceList(sub.url);
      await useSources.getState().importSources(payload.sources);
      await useLiveSources.getState().importLiveSources(payload.liveSources);
      synced[sub.url] = Date.now();
      localStorage.setItem(SUB_SYNC_KEY, JSON.stringify(synced));
    } catch {
      // 单个订阅失败不影响其余订阅与本地源
    }
  }
}

/** 把内存中的源列表补写为配置文件（首次升级/文件被删时） */
export async function ensureSourcesFile(): Promise<void> {
  await persistSourcesFile();
}
