import assert from "node:assert/strict";
import test from "node:test";
import { ProjectSaver, SaveConflictError } from "./projectSaver.ts";
import { createLocalProjectDoc, type ProjectDoc } from "./types.ts";

/** 模拟数据库（带版本检查）与编辑器；gate 可让写入停在半路 */
function setup(name = "A") {
  const disk = new Map<string, ProjectDoc>();
  const base = { ...createLocalProjectDoc(name), revision: 1 };
  disk.set(base.id, base);
  const env = {
    disk,
    id: base.id,
    doc: base as ProjectDoc,
    copies: [] as string[],
    external: [] as Array<[string, boolean]>,
    status: "",
    writes: 0,
    concurrent: 0,
    maxConcurrent: 0,
    gate: null as Promise<void> | null,
    failCopy: false,
    failSave: false,
    edit(n: string) {
      env.doc = { ...env.doc, name: n };
    },
    /** 别的客户端直接改磁盘 */
    remote(n: string) {
      const d = disk.get(env.id)!;
      disk.set(env.id, { ...d, name: n, revision: d.revision + 1 });
    },
  };
  const saver = new ProjectSaver({
    getDoc: () => env.doc,
    async save(doc, rev) {
      env.maxConcurrent = Math.max(env.maxConcurrent, ++env.concurrent);
      try {
        const gate = env.gate;
        if (gate) await gate;
        if (env.failSave) throw new Error("磁盘已满");
        const cur = disk.get(doc.id)!;
        if (cur.revision !== rev) throw new Error(`工程写入版本冲突（期望 revision=${rev}，实际=${cur.revision}）`);
        env.writes += 1;
        const next = { ...doc, revision: rev + 1, updatedAt: "t" };
        disk.set(doc.id, next);
        return next;
      } finally {
        env.concurrent -= 1;
      }
    },
    load: async (id) => disk.get(id) ?? null,
    async keepCopy(doc) {
      if (env.failCopy) throw new Error("写不进去");
      env.copies.push(doc.name);
    },
    onSaved: (s) => {
      env.doc = { ...env.doc, revision: s.revision };
    },
    onExternal: (doc, kept) => {
      env.doc = doc;
      env.external.push([doc.name, kept]);
    },
    onStatus: (s) => {
      env.status = s;
    },
  });
  saver.open(base);
  return { env, saver };
}
const gate = () => {
  let open!: () => void;
  return { wait: new Promise<void>((r) => (open = r)), open: () => open() };
};
const tick = () => new Promise((r) => setTimeout(r, 5));

test("edits made while a save is in flight are saved too, without conflicting with ourselves", async () => {
  const { env, saver } = setup();
  const g = gate();
  env.gate = g.wait;
  env.edit("一");
  const first = saver.flush();
  await tick();
  env.edit("二");
  const second = saver.flush();
  env.gate = null;
  g.open();
  await Promise.all([first, second]);
  assert.equal(env.disk.get(env.id)!.name, "二");
  assert.deepEqual([env.copies, env.external, env.maxConcurrent, env.status, saver.isDirty()], [[], [], 1, "saved", false]);
  await saver.flush();
  assert.equal(env.writes, 2, "没有新修改时不重复写");
});

test("a real conflict keeps the local edits as a version and is not reported as success", async () => {
  const { env, saver } = setup();
  env.edit("我的修改");
  env.remote("AI 的修改");
  await assert.rejects(saver.flush(), SaveConflictError);
  assert.deepEqual(env.copies, ["我的修改"]);
  assert.deepEqual(env.external, [["AI 的修改", true]]);
  // 撤销找回本地修改后可以正常保存
  env.edit("我的修改");
  await saver.flush();
  assert.equal(env.disk.get(env.id)!.name, "我的修改");
});

test("external changes keep unsaved local edits; without edits they just apply", async () => {
  const { env, saver } = setup();
  env.remote("AI 1");
  await saver.externalChange(env.id);
  env.edit("没来得及保存");
  env.remote("AI 2");
  await saver.externalChange(env.id);
  assert.deepEqual(env.external, [["AI 1", false], ["AI 2", true]]);
  assert.deepEqual(env.copies, ["没来得及保存"]);
  // 过期 / 其他工程的通知忽略
  await saver.externalChange(env.id);
  await saver.externalChange("other");
  assert.equal(env.external.length, 2);
});

test("if the local copy cannot be kept, the editor content is left alone", async () => {
  const { env, saver } = setup();
  env.failCopy = true;
  env.edit("我的修改");
  env.remote("AI 的修改");
  await assert.rejects(saver.flush(), /写不进去/);
  assert.deepEqual([env.doc.name, env.external.length, env.status, saver.isDirty()], ["我的修改", 0, "error", true]);
});

test("a failed save stays dirty and the queue keeps working", async () => {
  const { env, saver } = setup();
  env.edit("x");
  env.failSave = true;
  await assert.rejects(saver.flush(), /磁盘已满/);
  assert.deepEqual([env.status, saver.isDirty()], ["error", true]);
  env.failSave = false;
  await saver.flush();
  assert.equal(env.disk.get(env.id)!.name, "x");
});

test("a late save of the previous project does not touch the newly opened one", async () => {
  const { env, saver } = setup();
  const g = gate();
  env.gate = g.wait;
  env.edit("A 改");
  const late = saver.flush();
  await tick();
  const b = { ...createLocalProjectDoc("B"), revision: 7 };
  env.disk.set(b.id, b);
  env.doc = b;
  saver.open(b);
  env.gate = null;
  g.open();
  await late;
  assert.equal(env.doc.revision, 7);
  env.edit("B 改");
  await saver.flush();
  assert.deepEqual([env.disk.get(b.id)!.name, env.disk.get(b.id)!.revision, env.disk.get(env.id)!.name], ["B 改", 8, "A 改"]);
});

test("afterFlush runs on the saved state with nothing interleaved", async () => {
  const { env, saver } = setup();
  env.edit("最新");
  const seen: string[] = [];
  await Promise.all([
    saver.afterFlush(async () => {
      seen.push(env.disk.get(env.id)!.name);
      env.edit("期间的修改");
      await tick();
      seen.push(env.disk.get(env.id)!.name);
    }),
    saver.flush(),
  ]);
  assert.deepEqual(seen, ["最新", "最新"]);
  assert.equal(env.disk.get(env.id)!.name, "期间的修改");
});
