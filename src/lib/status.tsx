import { createContext, useContext, type ReactNode } from 'react';
import { useQuery } from '@tanstack/react-query';
import { api, STATUS_QUERY_KEY } from './client-api';
import type { AuthStatusResponse } from './types';

/**
 * 应用状态（版本 / 预置源 / 预置订阅 / 推荐默认值）的只读上下文。
 * 本版本无访问密码，启动后直接可用。
 */
interface StatusContextValue {
  status?: AuthStatusResponse;
  refresh: () => void;
}

const StatusContext = createContext<StatusContextValue | null>(null);

export function StatusProvider({ children }: { children: ReactNode }) {
  const { data: status, refetch } = useQuery({
    queryKey: STATUS_QUERY_KEY,
    queryFn: () => api.status(),
    staleTime: 30_000,
    retry: 1,
  });

  const value: StatusContextValue = { status, refresh: () => void refetch() };

  return <StatusContext.Provider value={value}>{children}</StatusContext.Provider>;
}

export function useStatus() {
  const ctx = useContext(StatusContext);
  if (!ctx) throw new Error('useStatus 必须在 StatusProvider 内使用');
  return ctx;
}
