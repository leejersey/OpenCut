import { Component, StrictMode, type ErrorInfo, type ReactNode } from "react";
import { createRoot } from "react-dom/client";
import { invoke } from "@tauri-apps/api/core";
import { App } from "./App";
import { loadEngine } from "./editor/engine";
import "./styles.css";
import "./theme-pro.css";

interface ErrorBoundaryState {
  error: string | null;
}

/** 发布版看不到控制台：未捕获异常转发到 Rust 日志 */
function reportError(message: string) {
  try {
    void invoke("report_frontend_error", { message: message.slice(0, 4000) }).catch(() => {});
  } catch {
    // 非 Tauri 环境
  }
}
window.addEventListener("error", (e) => reportError(`${e.message} @ ${e.filename}:${e.lineno}\n${e.error?.stack ?? ""}`));
window.addEventListener("unhandledrejection", (e) => reportError(`未处理的 Promise 拒绝: ${String(e.reason?.stack ?? e.reason)}`));

// Windows 的网页组件自带浏览器快捷键和右键菜单（刷新、打印、查找等），刷新会丢掉界面状态，统一关掉
if (navigator.userAgent.includes("Windows")) {
  window.addEventListener("keydown", (e) => {
    const ctrl = e.ctrlKey && !e.altKey;
    if (["F3", "F5", "F7"].includes(e.key) || (ctrl && ["f", "g", "h", "j", "p", "r", "u"].includes(e.key.toLowerCase()))) e.preventDefault();
  });
  window.addEventListener("contextmenu", (e) => {
    if (!(e.target as Element).closest("input, textarea, [contenteditable]")) e.preventDefault();
  });
}

class AppErrorBoundary extends Component<{ children: ReactNode }, ErrorBoundaryState> {
  state: ErrorBoundaryState = { error: null };

  static getDerivedStateFromError(err: unknown): ErrorBoundaryState {
    return { error: err instanceof Error ? `${err.name}: ${err.message}` : String(err) };
  }

  componentDidCatch(err: Error, info: ErrorInfo) {
    reportError(`${err.name}: ${err.message}\n${err.stack ?? ""}\n${info.componentStack ?? ""}`);
    console.error("[OpenCut ErrorBoundary]", err, info.componentStack);
  }

  render() {
    if (this.state.error) {
      return (
        <div
          style={{
            height: "100vh",
            background: "#0b0e14",
            color: "#eef2ff",
            display: "flex",
            flexDirection: "column",
            alignItems: "center",
            justifyContent: "center",
            gap: 12,
            padding: 24,
            fontFamily: "-apple-system, BlinkMacSystemFont, sans-serif",
          }}
        >
          <h2 style={{ margin: 0, fontSize: 16 }}>OpenCut 界面发生异常</h2>
          <pre
            style={{
              maxWidth: 720,
              whiteSpace: "pre-wrap",
              background: "#121722",
              border: "1px solid #334155",
              borderRadius: 8,
              padding: 12,
              fontSize: 12,
              color: "#fca5a5",
            }}
          >
            {this.state.error}
          </pre>
          <button
            onClick={() => window.location.reload()}
            style={{
              background: "#6366f1",
              color: "#fff",
              border: 0,
              borderRadius: 6,
              padding: "6px 14px",
              cursor: "pointer",
            }}
          >
            重新加载界面
          </button>
        </div>
      );
    }
    return this.props.children;
  }
}

// 剪辑引擎（WebAssembly）加载完再渲染：剪辑操作同步调用它
loadEngine()
  .catch((err) => reportError(`剪辑引擎加载失败: ${String(err?.stack ?? err)}`))
  .finally(() => {
    createRoot(document.getElementById("root")!).render(
      <StrictMode>
        <AppErrorBoundary>
          <App />
        </AppErrorBoundary>
      </StrictMode>
    );
  });
