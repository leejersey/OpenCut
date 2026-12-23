import {
  createContext,
  useCallback,
  useContext,
  useEffect,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
  type ReactNode,
} from "react";

interface LazyRowsApi {
  /** `above`：这一行在正在看的内容上方，换成真实高度后要补上滚动差值 */
  observe: (el: Element, onNear: (above: boolean) => void) => () => void;
  /** 内容上方高度变了多少，滚动位置跟着补多少 */
  shiftBy: (delta: number) => void;
  /** 播放头所在行 */
  setCurrent: (el: Element | null) => void;
}

const LazyRowsContext = createContext<LazyRowsApi | null>(null);

/** 视口上下各预先渲染这么高的内容，滚动时看不到空白 */
const NEAR_PX = 800;

/** 可滚动的长列表：里面的 LazyRow 滚到附近才渲染 */
export function LazyRows({ className, onDragEnd, children }: { className?: string; onDragEnd?: () => void; children: ReactNode }) {
  const rootRef = useRef<HTMLDivElement | null>(null);
  const observerRef = useRef<IntersectionObserver | null>(null);
  const callbacks = useRef(new Map<Element, (above: boolean) => void>());
  const currentRef = useRef<Element | null>(null);
  const carryRef = useRef(0);
  useEffect(
    () => () => {
      observerRef.current?.disconnect();
      observerRef.current = null;
    },
    []
  );
  const observe = useCallback((el: Element, onNear: (above: boolean) => void) => {
    observerRef.current ??= new IntersectionObserver(
      (entries) => {
        const root = rootRef.current;
        if (!root) return;
        const view = root.getBoundingClientRect();
        // 播放头所在行在视野里就以它为准，否则以视野顶部为准（都在内容变化之前判断）
        const cur = currentRef.current?.isConnected ? currentRef.current.getBoundingClientRect() : null;
        const anchor = cur && cur.bottom > view.top && cur.top < view.bottom ? cur.top : view.top;
        for (const e of entries) {
          if (e.isIntersecting) callbacks.current.get(e.target)?.(e.target.getBoundingClientRect().top < anchor);
        }
      },
      { root: rootRef.current, rootMargin: `${NEAR_PX}px 0px` }
    );
    callbacks.current.set(el, onNear);
    observerRef.current.observe(el);
    return () => {
      callbacks.current.delete(el);
      observerRef.current?.unobserve(el);
    };
  }, []);
  const api = useMemo(
    () => ({
      observe,
      // 滚动位置只能是整数：余数留到下一行一起补，否则几十行累积下来会偏十几像素
      shiftBy: (delta: number) => {
        const whole = Math.round(carryRef.current + delta);
        carryRef.current += delta - whole;
        if (whole !== 0 && rootRef.current) rootRef.current.scrollTop += whole;
      },
      setCurrent: (el: Element | null) => void (currentRef.current = el),
    }),
    [observe]
  );
  return (
    <LazyRowsContext.Provider value={api}>
      <div ref={rootRef} className={className} style={{ overflowAnchor: "none" }} onDragEnd={onDragEnd}>
        {children}
      </div>
    </LazyRowsContext.Provider>
  );
}

/**
 * 一行：还没滚到附近时只占位（高度用 `estimatePx` 估算）；渲染过就一直保留，不会丢掉正在编辑的内容。
 * `force`：立即渲染（播放头所在行，需要滚动过去）
 */
export function LazyRow({ estimatePx, force, children }: { estimatePx: number; force: boolean; children: ReactNode }) {
  const api = useContext(LazyRowsContext);
  const elRef = useRef<HTMLDivElement | null>(null);
  const [near, setNear] = useState(force);
  if (force && !near) setNear(true);
  const placeholderPx = useRef<number | null>(null);

  useEffect(() => {
    const el = elRef.current;
    if (near || !el || !api) return;
    return api.observe(el, (above) => {
      placeholderPx.current = above ? el.getBoundingClientRect().height : null;
      setNear(true);
    });
  }, [api, near]);

  // 正在看的内容上方，占位换成真实内容后高度会变：补上差值，正在看的内容不跳动
  useLayoutEffect(() => {
    if (force) api?.setCurrent(elRef.current);
  }, [api, force]);

  useLayoutEffect(() => {
    const el = elRef.current;
    if (!near || placeholderPx.current === null || !el) return;
    api?.shiftBy(el.getBoundingClientRect().height - placeholderPx.current);
    placeholderPx.current = null;
  }, [api, near]);

  // flow-root：把内容的外边距算进这一行的高度，否则补偿的差值不准
  return (
    <div ref={elRef} style={near ? { display: "flow-root" } : { height: estimatePx }}>
      {near ? children : null}
    </div>
  );
}
