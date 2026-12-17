import { useNavigate } from 'react-router-dom';
import type { SearchResultItem } from '@/lib/types';

export default function ResultCard({ item }: { item: SearchResultItem }) {
  const navigate = useNavigate();
  const open = () => {
    const params = new URLSearchParams({
      source: JSON.stringify({
        key: item.sourceKey,
        name: item.sourceName,
        url: item.sourceUrl,
        isAdult: item.isAdult,
      }),
      id: item.vodId,
      name: item.name,
      pic: item.pic || '',
    });
    navigate(`/watch?${params.toString()}`);
  };

  return (
    <button
      onClick={open}
      className="group flex flex-col overflow-hidden rounded-lg bg-surface text-left transition hover:bg-surface-hover"
    >
      <div className="relative aspect-[2/3] w-full overflow-hidden bg-black/40">
        {item.pic ? (
          <img
            src={item.pic}
            alt={item.name}
            loading="lazy"
            className="h-full w-full object-cover transition group-hover:scale-105"
            onError={(e) => {
              (e.currentTarget as HTMLImageElement).style.display = 'none';
            }}
          />
        ) : (
          <div className="flex h-full w-full items-center justify-center text-gray-600">无封面</div>
        )}
        {item.remarks && (
          <span className="absolute right-1 top-1 rounded bg-black/70 px-1.5 py-0.5 text-[10px] text-gray-200">
            {item.remarks}
          </span>
        )}
      </div>
      <div className="p-2">
        <div className="line-clamp-1 text-sm font-medium text-gray-100">{item.name}</div>
        <div className="mt-0.5 line-clamp-1 text-[11px] text-gray-500">
          {item.sourceName}
          {item.typeName ? ` · ${item.typeName}` : ''}
          {item.year ? ` · ${item.year}` : ''}
        </div>
      </div>
    </button>
  );
}
