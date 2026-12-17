import { create } from 'zustand';
import type { LiveSourceConfig, SourceConfig } from './types';
import { db, type SourceRow } from './db';

const toConfig = (r: SourceRow): SourceConfig => ({
  key: r.key,
  name: r.name,
  url: r.url,
  isAdult: r.isAdult,
});

/** 归一化对比键：去尾斜杠、小写，避免同一源被重复导入 */
const urlKey = (url: string) => url.replace(/\/+$/, '').toLowerCase();

export interface ImportResult {
  imported: number;
  skipped: number;
}

interface SourceState {
  sources: SourceConfig[];
  loading: boolean;
  load: () => Promise<void>;
  add: (s: { name: string; url: string; isAdult?: boolean; key?: string }) => Promise<void>;
  update: (key: string, patch: Partial<Pick<SourceConfig, 'name' | 'url' | 'isAdult'>>) => Promise<void>;
  remove: (key: string) => Promise<void>;
  seedIfEmpty: (defaults: SourceConfig[]) => Promise<void>;
  /** 批量导入（按 URL 去重，已存在的跳过） */
  importSources: (items: Omit<SourceConfig, 'key'>[]) => Promise<ImportResult>;
}

export const useSources = create<SourceState>((set, get) => ({
  sources: [],
  loading: false,

  load: async () => {
    set({ loading: true });
    try {
      const rows = await db.sources.orderBy('order').toArray();
      set({ sources: rows.map(toConfig), loading: false });
    } catch {
      set({ loading: false });
    }
  },

  add: async (s) => {
    const key = s.key || `src_${Date.now()}`;
    const count = await db.sources.count();
    await db.sources.add({
      key,
      name: s.name,
      url: s.url,
      isAdult: s.isAdult,
      enabled: true,
      order: count,
      createdAt: Date.now(),
    });
    await get().load();
  },

  update: async (key, patch) => {
    const row = await db.sources.get({ key });
    if (row) {
      await db.sources.update(row.id!, {
        name: patch.name ?? row.name,
        url: patch.url ?? row.url,
        isAdult: patch.isAdult ?? row.isAdult,
      });
      await get().load();
    }
  },

  remove: async (key) => {
    await db.sources.where('key').equals(key).delete();
    await get().load();
  },

  seedIfEmpty: async (defaults) => {
    const count = await db.sources.count();
    if (count > 0 || !defaults.length) return;
    let order = 0;
    for (const d of defaults) {
      await db.sources.add({
        key: d.key || `src_${Date.now()}_${order}`,
        name: d.name,
        url: d.url,
        isAdult: d.isAdult,
        enabled: true,
        order: order++,
        createdAt: Date.now(),
      });
    }
    await get().load();
  },

  importSources: async (items) => {
    const existing = await db.sources.toArray();
    const existingUrls = new Set(existing.map((r) => urlKey(r.url)));
    let order = existing.length;
    let imported = 0;
    let skipped = 0;
    const now = Date.now();
    for (const it of items) {
      const key = urlKey(it.url);
      if (existingUrls.has(key)) {
        skipped++;
        continue;
      }
      existingUrls.add(key);
      await db.sources.add({
        key: `src_${now}_${order}`,
        name: it.name,
        url: it.url,
        isAdult: it.isAdult,
        enabled: true,
        order: order++,
        createdAt: now,
      });
      imported++;
    }
    await get().load();
    return { imported, skipped };
  },
}));

// —— 直播源 ——

const toLiveConfig = (r: { key: string; name: string; url: string; epg?: string }): LiveSourceConfig => ({
  key: r.key,
  name: r.name,
  url: r.url,
  epg: r.epg,
});

interface LiveSourceState {
  liveSources: LiveSourceConfig[];
  loading: boolean;
  load: () => Promise<void>;
  add: (s: { name: string; url: string; epg?: string }) => Promise<void>;
  remove: (key: string) => Promise<void>;
  seedIfEmpty: (defaults: LiveSourceConfig[]) => Promise<void>;
  /** 批量导入（按 URL 去重，已存在的跳过） */
  importLiveSources: (items: Omit<LiveSourceConfig, 'key'>[]) => Promise<ImportResult>;
}

export const useLiveSources = create<LiveSourceState>((set, get) => ({
  liveSources: [],
  loading: false,

  load: async () => {
    set({ loading: true });
    try {
      const rows = await db.liveSources.orderBy('order').toArray();
      set({ liveSources: rows.map(toLiveConfig), loading: false });
    } catch {
      set({ loading: false });
    }
  },

  add: async (s) => {
    const count = await db.liveSources.count();
    await db.liveSources.add({
      key: `live_${Date.now()}`,
      name: s.name,
      url: s.url,
      epg: s.epg,
      enabled: true,
      order: count,
      createdAt: Date.now(),
    });
    await get().load();
  },

  remove: async (key) => {
    await db.liveSources.where('key').equals(key).delete();
    await get().load();
  },

  seedIfEmpty: async (defaults) => {
    const count = await db.liveSources.count();
    if (count > 0 || !defaults.length) return;
    let order = 0;
    for (const d of defaults) {
      await db.liveSources.add({
        key: d.key || `live_${Date.now()}_${order}`,
        name: d.name,
        url: d.url,
        epg: d.epg,
        enabled: true,
        order: order++,
        createdAt: Date.now(),
      });
    }
    await get().load();
  },

  importLiveSources: async (items) => {
    const existing = await db.liveSources.toArray();
    const existingUrls = new Set(existing.map((r) => urlKey(r.url)));
    let order = existing.length;
    let imported = 0;
    let skipped = 0;
    const now = Date.now();
    for (const it of items) {
      const key = urlKey(it.url);
      if (existingUrls.has(key)) {
        skipped++;
        continue;
      }
      existingUrls.add(key);
      await db.liveSources.add({
        key: `live_${now}_${order}`,
        name: it.name,
        url: it.url,
        epg: it.epg,
        enabled: true,
        order: order++,
        createdAt: now,
      });
      imported++;
    }
    await get().load();
    return { imported, skipped };
  },
}));
