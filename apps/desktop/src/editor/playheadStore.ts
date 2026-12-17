import { useSyncExternalStore, type ReactNode } from "react";

/**
 * 播放头外部 store：播放时每秒数十次更新，只让订阅它的组件（预览、时间轴、属性面板）重渲染，
 * 不再触发整个 App 及其兄弟组件的重渲染。
 */
export interface PlayheadStore {
  get: () => number;
  set: (next: number | ((prev: number) => number)) => void;
  subscribe: (listener: () => void) => () => void;
}

export function createPlayheadStore(initial = 0): PlayheadStore {
  let value = initial;
  const listeners = new Set<() => void>();
  return {
    get: () => value,
    set: (next) => {
      const resolved = typeof next === "function" ? next(value) : next;
      if (resolved === value) return;
      value = resolved;
      listeners.forEach((l) => l());
    },
    subscribe: (listener) => {
      listeners.add(listener);
      return () => listeners.delete(listener);
    },
  };
}

export function usePlayheadFrame(store: PlayheadStore): number {
  return useSyncExternalStore(store.subscribe, store.get, store.get);
}

/** 只在播放头变化时重渲染 children 子树 */
export function WithPlayhead({
  store,
  children,
}: {
  store: PlayheadStore;
  children: (frame: number) => ReactNode;
}) {
  const frame = usePlayheadFrame(store);
  return children(frame);
}
