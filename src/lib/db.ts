import Dexie, { type Table } from 'dexie';

export interface SourceRow {
  id?: number;
  key: string;
  name: string;
  url: string;
  isAdult?: boolean;
  enabled: boolean;
  order: number;
  createdAt: number;
}

export interface HistoryRow {
  id?: number;
  key: string;
  name: string;
  cover?: string;
  sourceKey: string;
  sourceName: string;
  sourceUrl: string;
  vodId: string;
  updatedAt: number;
}

export interface LiveSourceRow {
  id?: number;
  key: string;
  name: string;
  /** M3U 订阅地址 */
  url: string;
  /** 可选：XMLTV 节目单地址 */
  epg?: string;
  enabled: boolean;
  order: number;
  createdAt: number;
}

class LibreTVDb extends Dexie {
  sources!: Table<SourceRow>;
  history!: Table<HistoryRow>;
  liveSources!: Table<LiveSourceRow>;

  constructor() {
    super('libretv');
    this.version(1).stores({
      sources: '++id, &key, order',
      history: '++id, &key, updatedAt',
    });
    this.version(2).stores({
      sources: '++id, &key, order',
      history: '++id, &key, updatedAt',
      liveSources: '++id, &key, order',
    });
  }
}

export const db = new LibreTVDb();
