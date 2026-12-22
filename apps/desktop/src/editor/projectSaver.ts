import { docContentChanged } from "./docIdentity.ts";
import type { ProjectDoc } from "./types.ts";

/**
 * 工程保存器：所有写入与「磁盘版本变化」都排队串行处理。
 * - flush() 只有在最新修改确实落盘后才成功返回（写入期间又有新修改会继续写）；
 * - 磁盘上的工程被别处改过时，先把本地未保存的修改存成历史版本，再载入磁盘版本，本地修改不会凭空消失；
 * - 每个打开的工程一个会话：上一个工程迟到的保存结果不会记到新工程上。
 */

export interface SaverDeps {
  /** 编辑器里的最新文档 */
  getDoc(): ProjectDoc;
  save(doc: ProjectDoc, expectedRevision: number): Promise<{ revision: number; updatedAt: string }>;
  load(id: string): Promise<ProjectDoc | null>;
  /** 把未保存的本地修改存成历史版本 */
  keepCopy(doc: ProjectDoc): Promise<void>;
  onSaved(saved: { revision: number; updatedAt: string }): void;
  /** 用磁盘版本替换编辑器内容（本地内容压入撤销栈）；keptLocal = 有未保存的修改已存成历史版本 */
  onExternal(doc: ProjectDoc, keptLocal: boolean): void;
  onStatus(status: "saving" | "saved" | "error", message?: string): void;
}

/** 磁盘版本已变化：编辑器已载入最新版本，本地修改存进了历史版本 */
export class SaveConflictError extends Error {
  constructor() {
    super("工程刚被别处修改，已载入最新版本；你未保存的修改已存进「历史版本」，也可按 ⌘Z 找回");
    this.name = "SaveConflictError";
  }
}

interface Session {
  id: string;
  revision: number;
  /** 最近一次与磁盘一致的本地文档（文档不可变，按引用比较） */
  saved: ProjectDoc;
}

const isConflict = (err: unknown) => String(err).includes("版本冲突");

export class ProjectSaver {
  private session: Session | null = null;
  private queue: Promise<unknown> = Promise.resolve();
  private readonly deps: SaverDeps;

  constructor(deps: SaverDeps) {
    this.deps = deps;
  }

  /** 载入 / 新建了工程，或用某个磁盘版本替换了内容：以它为准（与更新编辑器内容同时调用） */
  open(doc: ProjectDoc): void {
    this.session = { id: doc.id, revision: doc.revision, saved: doc };
    this.deps.onStatus("saved");
  }

  isDirty(): boolean {
    const doc = this.deps.getDoc();
    return Boolean(this.session && doc.id === this.session.id && docContentChanged(doc, this.session.saved));
  }

  /** 把最新修改写入磁盘；失败或冲突时抛错 */
  flush(): Promise<void> {
    return this.exclusive(() => this.writeAll());
  }

  /** 磁盘上的工程被别处（AI / 其他客户端）改了 */
  externalChange(id: string): Promise<void> {
    return this.exclusive(async () => {
      const s = this.session;
      if (!s || s.id !== id) return;
      const latest = await this.deps.load(id);
      if (this.session === s && latest && latest.revision > s.revision) await this.adoptLatest(s, latest);
    });
  }

  /** 与保存互斥地执行会改写磁盘工程的操作（如恢复历史版本） */
  exclusive<T>(task: () => Promise<T>): Promise<T> {
    const run = this.queue.then(task);
    this.queue = run.catch(() => {});
    return run;
  }

  /** 先写入最新修改，再执行 task，期间不会有其他写入插进来 */
  afterFlush<T>(task: () => Promise<T>): Promise<T> {
    return this.exclusive(async () => {
      await this.writeAll();
      return task();
    });
  }

  private async writeAll(): Promise<void> {
    const s = this.session;
    if (!s) return;
    while (this.session === s && this.isDirty()) {
      const doc = this.deps.getDoc();
      this.deps.onStatus("saving");
      try {
        const saved = await this.deps.save(doc, s.revision);
        s.revision = saved.revision;
        s.saved = doc;
        if (this.session !== s) return;
        this.deps.onSaved(saved);
      } catch (err) {
        if (this.session !== s) throw err;
        const latest = isConflict(err) ? await this.deps.load(s.id).catch(() => null) : null;
        if (!latest || this.session !== s) {
          this.deps.onStatus("error", String(err));
          throw err;
        }
        await this.adoptLatest(s, latest);
        throw new SaveConflictError();
      }
    }
    if (this.session === s) this.deps.onStatus("saved");
  }

  private async adoptLatest(s: Session, latest: ProjectDoc): Promise<void> {
    let kept: ProjectDoc | null = null;
    // 存副本期间又改了就再存一次，保证替换前的内容都有副本
    while (this.isDirty() && (!kept || docContentChanged(this.deps.getDoc(), kept))) {
      const local = this.deps.getDoc();
      try {
        await this.deps.keepCopy(local);
      } catch (err) {
        // 副本没存成：不替换编辑器内容，本地修改仍在
        this.deps.onStatus("error", `工程已被别处修改，但保留本地修改失败：${String(err)}`);
        throw err;
      }
      kept = local;
    }
    if (this.session !== s) return;
    s.revision = latest.revision;
    s.saved = latest;
    this.deps.onExternal(latest, kept !== null);
    this.deps.onStatus("saved");
  }
}
