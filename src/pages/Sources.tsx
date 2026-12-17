import { useEffect, useRef, useState, type ChangeEvent, type FormEvent } from 'react';
import { Link } from 'react-router-dom';
import { useLiveSources, useSources } from '@/lib/store';
import { useStatus } from '@/lib/status';
import { api } from '@/lib/client-api';
import type { SourceConfig } from '@/lib/types';
import { parseSourceListPayload } from '@/lib/source-list';

export default function Sources() {
  const { sources, load, add, update, remove, seedIfEmpty, importSources } = useSources();
  const { liveSources, load: loadLive, importLiveSources } = useLiveSources();
  const { status } = useStatus();

  const [name, setName] = useState('');
  const [url, setUrl] = useState('');
  const [isAdult, setIsAdult] = useState(false);
  const [editingKey, setEditingKey] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const [msg, setMsg] = useState('');

  // 批量导入 / 导出
  const [showImport, setShowImport] = useState(false);
  const [jsonText, setJsonText] = useState('');
  const [importMsg, setImportMsg] = useState('');
  const [importError, setImportError] = useState(false);
  const fileRef = useRef<HTMLInputElement>(null);

  // 远程订阅
  const [subUrl, setSubUrl] = useState('');
  const [subMsg, setSubMsg] = useState('');
  const [subError, setSubError] = useState(false);

  // 探活结果：key → 文案
  const [probeMap, setProbeMap] = useState<Record<string, string>>({});
  const [probingKey, setProbingKey] = useState('');

  // 发布
  const [publishing, setPublishing] = useState(false);
  const [publishUrl, setPublishUrl] = useState('');
  const [publishMsg, setPublishMsg] = useState('');

  useEffect(() => {
    void load();
    void loadLive();
  }, [load, loadLive]);

  useEffect(() => {
    const defaults = status?.defaultSources;
    if (defaults && defaults.length > 0) {
      void seedIfEmpty(defaults);
    }
  }, [status, seedIfEmpty]);

  /** 拉取远程订阅并导入点播源 + 直播源 */
  const importSubscription = async () => {
    const target = subUrl.trim();
    if (!/^https?:\/\//i.test(target)) {
      setSubError(true);
      setSubMsg('订阅地址必须以 http:// 或 https:// 开头');
      return;
    }
    setBusy(true);
    setSubError(false);
    setSubMsg('');
    try {
      const payload = await api.fetchSourceList(target);
      const vod = await importSources(payload.sources);
      const live = await importLiveSources(payload.liveSources);
      const stats = payload.stats;
      const skippedNote = stats && stats.skipped > 0 ? `，跳过 ${stats.skipped} 个不可用条目` : '';
      setSubMsg(
        `已导入 ${vod.imported} 个点播源、${live.imported} 个直播源（重复 ${vod.skipped + live.skipped} 个${skippedNote}）`
      );
      setSubUrl('');
    } catch (err) {
      setSubError(true);
      setSubMsg(err instanceof Error ? err.message : '订阅导入失败');
    } finally {
      setBusy(false);
    }
  };

  /** 点播源探活：以搜索 "test" 的耗时与结果量衡量可用性 */
  const probeSource = async (s: SourceConfig) => {
    setProbingKey(s.key);
    try {
      const r = await api.testSource(s.url);
      setProbeMap((prev) => ({
        ...prev,
        [s.key]: r.ok ? `✓ ${r.ms}ms · ${r.count ?? 0} 条` : `✕ ${r.error || '不可用'}`,
      }));
    } catch (err) {
      setProbeMap((prev) => ({ ...prev, [s.key]: `✕ ${err instanceof Error ? err.message : '失败'}` }));
    } finally {
      setProbingKey('');
    }
  };

  /** 把当前源列表发布到公开粘贴板，换回可订阅的链接 */
  const publish = async () => {
    if (sources.length === 0 && liveSources.length === 0) return;
    setPublishing(true);
    setPublishMsg('');
    setPublishUrl('');
    try {
      const r = await api.publishSourceList({
        name: 'LibreTV-SourceList',
        sources: sources.map(({ name, url }) => ({ name, url })),
        liveSources: liveSources.map(({ name, url, epg }) => ({ name, url, epg })),
      });
      setPublishUrl(r.url);
      setPublishMsg(`已发布到 ${r.provider}（${r.sources} 个点播源、${r.liveSources} 个直播源）`);
    } catch (err) {
      setPublishMsg(err instanceof Error ? err.message : '发布失败');
    } finally {
      setPublishing(false);
    }
  };

  const resetForm = () => {
    setName('');
    setUrl('');
    setIsAdult(false);
    setEditingKey(null);
  };

  const startEdit = (s: SourceConfig) => {
    setEditingKey(s.key);
    setName(s.name);
    setUrl(s.url);
    setIsAdult(!!s.isAdult);
    setMsg('');
  };

  const submit = async (e: FormEvent) => {
    e.preventDefault();
    const n = name.trim();
    const u = url.trim();
    if (!n || !u) {
      setMsg('名称和地址不能为空');
      return;
    }
    if (!/^https?:\/\//i.test(u)) {
      setMsg('地址必须以 http:// 或 https:// 开头');
      return;
    }
    setBusy(true);
    setMsg('');
    try {
      if (editingKey) {
        await update(editingKey, { name: n, url: u, isAdult });
        setMsg('已更新');
      } else {
        await add({ name: n, url: u, isAdult });
        setMsg('已添加');
      }
      resetForm();
    } catch {
      setMsg('保存失败');
    } finally {
      setBusy(false);
    }
  };

  const doRemove = async (s: SourceConfig) => {
    if (!confirm(`确定删除「${s.name}」？`)) return;
    setBusy(true);
    try {
      await remove(s.key);
      if (editingKey === s.key) resetForm();
    } finally {
      setBusy(false);
    }
  };

  /** 解析并导入一段 JSON 文本（来自粘贴或读取的本地文件） */
  const doImport = async (text: string) => {
    setBusy(true);
    setImportError(false);
    setImportMsg('');
    try {
      const parsed = parseSourceListPayload(JSON.parse(text));
      if (parsed.sources.length === 0) {
        setImportError(true);
        setImportMsg(
          parsed.liveSources.length > 0
            ? `未解析到可用的点播源（含 ${parsed.liveSources.length} 个直播源，直播功能上线后支持导入）`
            : '未解析到可用的点播源，请检查 JSON 格式',
        );
        return;
      }
      const { imported, skipped } = await importSources(parsed.sources);
      setImportError(false);
      const liveNote =
        parsed.liveSources.length > 0
          ? `；另有 ${parsed.liveSources.length} 个直播源待直播功能上线后导入`
          : '';
      setImportMsg(`已导入 ${imported} 个点播源，跳过 ${skipped} 个重复${liveNote}`);
      setJsonText('');
    } catch (err) {
      setImportError(true);
      setImportMsg(err instanceof Error ? err.message : 'JSON 解析失败');
    } finally {
      setBusy(false);
    }
  };

  const onPickFile = async (e: ChangeEvent<HTMLInputElement>) => {
    const file = e.target.files?.[0];
    e.target.value = '';
    if (!file) return;
    try {
      const text = await file.text();
      await doImport(text);
    } catch {
      setImportError(true);
      setImportMsg('读取文件失败');
    }
  };

  const exportJson = () => {
    const payload = {
      name: 'LibreTV-SourceList',
      version: 2,
      exportedAt: Date.now(),
      sources: sources.map(({ name, url, isAdult }) => ({
        name,
        url,
        isAdult: !!isAdult,
      })),
      liveSources: liveSources.map(({ name, url, epg }) => ({ name, url, epg })),
    };
    const blob = new Blob([JSON.stringify(payload, null, 2)], { type: 'application/json' });
    const url = URL.createObjectURL(blob);
    const a = document.createElement('a');
    a.href = url;
    a.download = `LibreTV-SourceList_${Date.now()}.json`;
    a.click();
    URL.revokeObjectURL(url);
  };

  return (
    <div>
      <div className="mb-4 flex items-center justify-between">
        <h1 className="text-xl font-semibold">点播源管理</h1>
        <Link to="/" className="text-sm text-gray-400 hover:text-gray-200">
          ← 返回首页
        </Link>
      </div>

      <form
        onSubmit={submit}
        className="mb-4 rounded-lg border border-white/5 bg-surface p-4"
      >
        <div className="grid gap-3 sm:grid-cols-[1fr_2fr_auto]">
          <input
            value={name}
            onChange={(e) => setName(e.target.value)}
            placeholder="源名称（如：卧龙资源）"
            className="rounded-lg border border-gray-700 bg-black/30 px-3 py-2 text-sm outline-none focus:border-primary"
          />
          <input
            value={url}
            onChange={(e) => setUrl(e.target.value)}
            placeholder="API 地址（如 https://example.com/api.php/provide/vod）"
            className="rounded-lg border border-gray-700 bg-black/30 px-3 py-2 text-sm outline-none focus:border-primary"
          />
          <button
            type="submit"
            disabled={busy}
            className="rounded-lg bg-primary px-4 py-2 text-sm font-medium text-white disabled:opacity-50"
          >
            {editingKey ? '保存' : '添加'}
          </button>
        </div>
        <label className="mt-3 flex items-center gap-2 text-xs text-gray-400">
          <input
            type="checkbox"
            checked={isAdult}
            onChange={(e) => setIsAdult(e.target.checked)}
            className="accent-primary"
          />
          标记为成人内容源（搜索时可过滤）
        </label>
        {msg && <p className="mt-2 text-xs text-gray-400">{msg}</p>}
      </form>

      {/* 远程订阅导入 */}
      <div className="mb-4 rounded-lg border border-white/5 bg-surface p-4">
        <div className="mb-2 text-sm font-medium text-gray-200">从订阅链接导入</div>
        <div className="flex flex-wrap items-center gap-2">
          <input
            value={subUrl}
            onChange={(e) => setSubUrl(e.target.value)}
            placeholder="订阅地址（LibreTV-SourceList / TVBOX 配置 / 接口目录 JSON）"
            className="min-w-0 flex-1 rounded-lg border border-gray-700 bg-black/30 px-3 py-2 text-sm outline-none focus:border-primary"
          />
          <button
            type="button"
            onClick={() => void importSubscription()}
            disabled={busy || !subUrl.trim()}
            className="rounded-lg bg-primary px-4 py-2 text-sm font-medium text-white disabled:opacity-50"
          >
            导入
          </button>
        </div>
        {subMsg && <p className={`mt-2 text-xs ${subError ? 'text-red-400' : 'text-gray-400'}`}>{subMsg}</p>}
        <p className="mt-2 text-[11px] text-gray-600">
          支持 LibreTV-SourceList JSON、TVBOX 配置（sites / lives，仅导入直连类条目）与接口目录（baseUrl）。
        </p>
      </div>

      {/* 批量导入 / 导出 JSON */}
      <div className="mb-6 rounded-lg border border-white/5 bg-surface p-4">
        <div className="flex items-center justify-between">
          <button
            type="button"
            onClick={() => setShowImport((v) => !v)}
            className="text-sm font-medium text-gray-200 hover:text-white"
          >
            {showImport ? '▾' : '▸'} 批量导入 / 导出 JSON
          </button>
          <button
            type="button"
            onClick={exportJson}
            disabled={sources.length === 0}
            className="rounded border border-white/10 px-3 py-1 text-xs text-gray-300 hover:bg-surface-hover disabled:opacity-40"
          >
            导出当前源
          </button>
        </div>

        {showImport && (
          <div className="mt-3 space-y-3">
            <div className="flex flex-wrap items-center gap-2">
              <input
                ref={fileRef}
                type="file"
                accept=".json,application/json"
                className="hidden"
                onChange={onPickFile}
              />
              <button
                type="button"
                onClick={() => fileRef.current?.click()}
                disabled={busy}
                className="rounded-lg bg-primary px-3 py-1.5 text-xs font-medium text-white disabled:opacity-50"
              >
                选择 JSON 文件
              </button>
              <span className="text-xs text-gray-500">或在下方粘贴 JSON 后点击导入</span>
            </div>
            <textarea
              value={jsonText}
              onChange={(e) => setJsonText(e.target.value)}
              rows={5}
              spellCheck={false}
              placeholder={`支持两种格式：
[ { "name": "360资源", "url": "https://360zyzz.com/api.php/provide/vod", "isAdult": false } ]
或
{ "name": "我的源", "sources": [ { "name": "...", "url": "..." } ] }`}
              className="w-full resize-y rounded-lg border border-gray-700 bg-black/30 p-2 font-mono text-xs text-gray-200 outline-none focus:border-primary"
            />
            <div className="flex items-center gap-3">
              <button
                type="button"
                onClick={() => void doImport(jsonText)}
                disabled={busy || !jsonText.trim()}
                className="rounded-lg bg-primary px-4 py-1.5 text-xs font-medium text-white disabled:opacity-50"
              >
                导入
              </button>
              {importMsg && (
                <p className={`text-xs ${importError ? 'text-red-400' : 'text-gray-400'}`}>
                  {importMsg}
                </p>
              )}
            </div>
          </div>
        )}
      </div>

      {/* 发布源列表 */}
      <div className="mb-6 rounded-lg border border-white/5 bg-surface p-4">
        <div className="flex flex-wrap items-center gap-3">
          <div className="text-sm font-medium text-gray-200">发布源列表</div>
          <button
            type="button"
            onClick={() => void publish()}
            disabled={publishing || (sources.length === 0 && liveSources.length === 0)}
            className="rounded border border-white/10 px-3 py-1 text-xs text-gray-300 hover:bg-surface-hover disabled:opacity-40"
          >
            {publishing ? '发布中…' : '发布到公开粘贴板'}
          </button>
          <span className="text-[11px] text-gray-600">
            会把当前 {sources.length} 个点播源、{liveSources.length} 个直播源发布到公开可读的粘贴板
          </span>
        </div>
        {publishMsg && <p className="mt-2 text-xs text-gray-400">{publishMsg}</p>}
        {publishUrl && (
          <a href={publishUrl} target="_blank" rel="noreferrer" className="mt-1 block truncate text-xs text-primary hover:underline">
            {publishUrl}
          </a>
        )}
      </div>

      {sources.length === 0 ? (
        <div className="rounded-lg border border-dashed border-white/10 p-8 text-center text-sm text-gray-500">
          还没有点播源。可在上方逐个添加、从 JSON 文件批量导入，或设置 DEFAULT_SOURCES 环境变量预置默认源。
        </div>
      ) : (
        <ul className="divide-y divide-white/5 overflow-hidden rounded-lg border border-white/5 bg-surface">
          {sources.map((s) => (
            <li key={s.key} className="flex items-center gap-3 px-4 py-3">
              <div className="min-w-0 flex-1">
                <div className="flex items-center gap-2">
                  <span className="truncate text-sm font-medium text-gray-100">{s.name}</span>
                  {s.isAdult && (
                    <span className="rounded bg-red-500/15 px-1.5 py-0.5 text-[10px] text-red-400">
                      成人
                    </span>
                  )}
                </div>
                <div className="truncate text-xs text-gray-500">{s.url}</div>
                {probeMap[s.key] && (
                  <div
                    className={`mt-0.5 text-[11px] ${
                      probeMap[s.key].startsWith('✓') ? 'text-green-400' : 'text-red-400'
                    }`}
                  >
                    {probeMap[s.key]}
                  </div>
                )}
              </div>
              <button
                onClick={() => void probeSource(s)}
                disabled={probingKey === s.key}
                className="rounded px-2 py-1 text-xs text-gray-300 hover:bg-surface-hover disabled:opacity-40"
              >
                {probingKey === s.key ? '测活中…' : '测活'}
              </button>
              <button
                onClick={() => startEdit(s)}
                className="rounded px-2 py-1 text-xs text-gray-300 hover:bg-surface-hover"
              >
                编辑
              </button>
              <button
                onClick={() => void doRemove(s)}
                className="rounded px-2 py-1 text-xs text-red-400 hover:bg-red-500/10"
              >
                删除
              </button>
            </li>
          ))}
        </ul>
      )}

      {/* 直播源 */}
      <div className="mb-2 mt-8 flex items-center justify-between">
        <h2 className="text-lg font-semibold">直播源</h2>
        <Link to="/live" className="text-sm text-primary hover:underline">
          进入直播 →
        </Link>
      </div>
      {liveSources.length === 0 ? (
        <div className="rounded-lg border border-dashed border-white/10 p-6 text-center text-sm text-gray-500">
          还没有直播源。可通过上方订阅链接导入，或到「直播」页添加 M3U 地址。
        </div>
      ) : (
        <ul className="divide-y divide-white/5 overflow-hidden rounded-lg border border-white/5 bg-surface">
          {liveSources.map((s) => (
            <li key={s.key} className="flex items-center gap-3 px-4 py-3">
              <div className="min-w-0 flex-1">
                <div className="truncate text-sm font-medium text-gray-100">{s.name}</div>
                <div className="truncate text-xs text-gray-500">{s.url}</div>
                {s.epg && <div className="truncate text-[11px] text-gray-600">EPG: {s.epg}</div>}
              </div>
            </li>
          ))}
        </ul>
      )}
    </div>
  );
}
