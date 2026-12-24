//! SQLite 单一事实源存储层（`rusqlite` bundled + WAL + CAS 乐观锁 + 完整工程 CRUD）

use opencut_core::{ProjectDoc, ProjectSummary, TrashedProject};
use rusqlite::{params, Connection, OptionalExtension};
use std::path::Path;
use std::sync::Mutex;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum StorageError {
    #[error("SQLite 错误: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("JSON 序列化错误: {0}")]
    Serde(#[from] serde_json::Error),
    #[error("工程不存在: {0}")]
    NotFound(String),
    #[error("工程已在回收站中，恢复后才能修改: {0}")]
    InTrash(String),
    #[error("工程写入版本冲突（期望 revision={expected}，实际={actual}）")]
    RevisionConflict { expected: u64, actual: u64 },
}

pub type StorageResult<T> = Result<T, StorageError>;

/// 自动版本间隔：距离上一个版本超过这么久，保存前先把旧状态存成版本
pub const AUTO_SNAPSHOT_INTERVAL_SECS: i64 = 5 * 60;
/// 回收站保留天数：超过后打开数据库时彻底清除
pub const TRASH_RETENTION_DAYS: i64 = 30;
/// 每个工程保留的自动 / AI 版本数（手动版本不自动删除）
pub const MAX_AUTO_SNAPSHOTS: usize = 60;

/// 工程历史版本（列表用，不含完整文档）
#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SnapshotInfo {
    pub id: i64,
    pub project_id: String,
    pub created_at: String,
    pub revision: u64,
    /// auto | manual | ai | before-restore
    pub reason: String,
    pub label: Option<String>,
    pub duration_sec: f64,
    pub item_count: usize,
}

pub struct ProjectStore {
    conn: Mutex<Connection>,
}

impl ProjectStore {
    pub fn open(path: &Path) -> StorageResult<Self> {
        let conn = Connection::open(path)?;
        Self::init(conn)
    }

    pub fn open_in_memory() -> StorageResult<Self> {
        let conn = Connection::open_in_memory()?;
        Self::init(conn)
    }

    fn init(conn: Connection) -> StorageResult<Self> {
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "synchronous", "FULL")?;
        conn.execute_batch(
            r#"
            CREATE TABLE IF NOT EXISTS projects (
                id TEXT PRIMARY KEY,
                name TEXT NOT NULL,
                revision INTEGER NOT NULL,
                updated_at TEXT NOT NULL,
                doc_json TEXT NOT NULL
            );
            CREATE TABLE IF NOT EXISTS kv (
                k TEXT PRIMARY KEY,
                v TEXT NOT NULL
            );
            CREATE TABLE IF NOT EXISTS snapshots (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                project_id TEXT NOT NULL,
                created_at TEXT NOT NULL,
                revision INTEGER NOT NULL,
                reason TEXT NOT NULL,
                label TEXT,
                duration_sec REAL NOT NULL DEFAULT 0,
                item_count INTEGER NOT NULL DEFAULT 0,
                doc_json TEXT NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_snapshots_project ON snapshots(project_id, id);
            "#,
        )?;
        // 回收站：删除只做标记（deleted_at），旧库自动补列
        let has_deleted_at = conn
            .prepare("SELECT 1 FROM pragma_table_info('projects') WHERE name = 'deleted_at'")?
            .exists([])?;
        if !has_deleted_at {
            conn.execute("ALTER TABLE projects ADD COLUMN deleted_at TEXT", [])?;
        }
        // 清除超过保留期的回收站工程（连同版本）
        let cutoff = (chrono::Utc::now() - chrono::Duration::days(TRASH_RETENTION_DAYS)).to_rfc3339();
        conn.execute(
            "DELETE FROM snapshots WHERE project_id IN (SELECT id FROM projects WHERE deleted_at IS NOT NULL AND deleted_at < ?1)",
            params![&cutoff],
        )?;
        conn.execute("DELETE FROM projects WHERE deleted_at IS NOT NULL AND deleted_at < ?1", params![&cutoff])?;
        Ok(Self {
            conn: Mutex::new(conn),
        })
    }

    /// 创建并立即持久化一个新工程
    pub fn create_project(&self, name: impl Into<String>) -> StorageResult<ProjectDoc> {
        let doc = ProjectDoc::new(name);
        self.save_project(doc, None)
    }

    /// 写入工程文档（带 revision CAS 乐观锁检查）
    pub fn save_project(
        &self,
        mut doc: ProjectDoc,
        expected_revision: Option<u64>,
    ) -> StorageResult<ProjectDoc> {
        let conn = self.conn.lock().expect("storage mutex poisoned");
        let current: Option<(u64, Option<String>)> = conn
            .query_row(
                "SELECT revision, deleted_at FROM projects WHERE id = ?1",
                params![&doc.id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        // 回收站里的工程不接受写入（避免删除后迟到的自动保存 / Agent 修改改动它）
        if current.as_ref().is_some_and(|(_, d)| d.is_some()) {
            return Err(StorageError::InTrash(doc.id.clone()));
        }
        let current_rev = current.map(|(r, _)| r);

        if let (Some(expected), Some(actual)) = (expected_revision, current_rev) {
            if expected != actual {
                return Err(StorageError::RevisionConflict { expected, actual });
            }
        }

        // 自动版本：距离上一个版本超过间隔时，先把即将被覆盖的旧状态存成版本
        if current_rev.is_some() {
            let last: Option<String> = conn
                .query_row(
                    "SELECT created_at FROM snapshots WHERE project_id = ?1 ORDER BY id DESC LIMIT 1",
                    params![&doc.id],
                    |row| row.get(0),
                )
                .optional()?;
            let due = last
                .and_then(|t| chrono::DateTime::parse_from_rfc3339(&t).ok())
                .is_none_or(|t| (chrono::Utc::now() - t.with_timezone(&chrono::Utc)).num_seconds() >= AUTO_SNAPSHOT_INTERVAL_SECS);
            if due {
                Self::snapshot_stored(&conn, &doc.id, "auto", None)?;
            }
        }

        doc.revision = current_rev.unwrap_or(0) + 1;
        doc.updated_at = chrono::Utc::now().to_rfc3339();
        let doc_json = serde_json::to_string(&doc)?;
        conn.execute(
            r#"
            INSERT INTO projects (id, name, revision, updated_at, doc_json)
            VALUES (?1, ?2, ?3, ?4, ?5)
            ON CONFLICT(id) DO UPDATE SET
                name = excluded.name,
                revision = excluded.revision,
                updated_at = excluded.updated_at,
                doc_json = excluded.doc_json
            "#,
            params![&doc.id, &doc.name, doc.revision, &doc.updated_at, &doc_json],
        )?;
        Ok(doc)
    }

    pub fn load_project(&self, id: &str) -> StorageResult<Option<ProjectDoc>> {
        let conn = self.conn.lock().expect("storage mutex poisoned");
        let raw: Option<String> = conn
            .query_row(
                "SELECT doc_json FROM projects WHERE id = ?1 AND deleted_at IS NULL",
                params![id],
                |row| row.get(0),
            )
            .optional()?;
        match raw {
            Some(s) => Ok(Some(parse_doc(&s)?)),
            None => Ok(None),
        }
    }

    pub fn list_projects(&self) -> StorageResult<Vec<ProjectSummary>> {
        let conn = self.conn.lock().expect("storage mutex poisoned");
        // 用 SQLite 的 JSON 函数直接取数量：不在 Rust 里反序列化每个工程的完整文档（每次保存后都会调用）
        let mut stmt = conn.prepare(
            "SELECT id, name, revision, updated_at,
                    COALESCE(json_array_length(doc_json, '$.timelines'), 0),
                    COALESCE(json_array_length(doc_json, '$.assets'), 0)
             FROM projects WHERE deleted_at IS NULL ORDER BY updated_at DESC",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok(ProjectSummary {
                id: row.get(0)?,
                name: row.get(1)?,
                revision: row.get(2)?,
                updated_at: row.get(3)?,
                timeline_count: row.get::<_, i64>(4)? as usize,
                asset_count: row.get::<_, i64>(5)? as usize,
            })
        })?;
        Ok(rows.collect::<Result<Vec<_>, _>>()?)
    }

    pub fn rename_project(&self, id: &str, new_name: impl Into<String>) -> StorageResult<ProjectDoc> {
        let mut doc = self
            .load_project(id)?
            .ok_or_else(|| StorageError::NotFound(id.to_string()))?;
        let expected = doc.revision;
        doc.name = new_name.into();
        self.save_project(doc, Some(expected))
    }

    pub fn duplicate_project(&self, id: &str) -> StorageResult<ProjectDoc> {
        let mut doc = self
            .load_project(id)?
            .ok_or_else(|| StorageError::NotFound(id.to_string()))?;
        let now = chrono::Utc::now().to_rfc3339();
        doc.id = format!("proj_{}", uuid::Uuid::new_v4().simple());
        doc.name = format!("{} (副本)", doc.name);
        doc.revision = 0;
        doc.created_at = now.clone();
        doc.updated_at = now;
        self.save_project(doc, None)
    }

    /// 删除工程：移入回收站（保留工程与全部版本，TRASH_RETENTION_DAYS 天内可恢复）
    pub fn delete_project(&self, id: &str) -> StorageResult<bool> {
        let conn = self.conn.lock().expect("storage mutex poisoned");
        let now = chrono::Utc::now().to_rfc3339();
        let affected =
            conn.execute("UPDATE projects SET deleted_at = ?2 WHERE id = ?1 AND deleted_at IS NULL", params![id, &now])?;
        Ok(affected > 0)
    }

    /// 回收站列表（最近删除的在前）
    pub fn list_trash(&self) -> StorageResult<Vec<TrashedProject>> {
        let conn = self.conn.lock().expect("storage mutex poisoned");
        let mut stmt = conn.prepare(
            "SELECT id, name, updated_at, deleted_at,
                    COALESCE(json_array_length(doc_json, '$.assets'), 0),
                    (SELECT COALESCE(SUM(json_array_length(t.value, '$.items')), 0) FROM json_each(doc_json, '$.timelines') t)
             FROM projects WHERE deleted_at IS NOT NULL ORDER BY deleted_at DESC",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok(TrashedProject {
                id: row.get(0)?,
                name: row.get(1)?,
                updated_at: row.get(2)?,
                deleted_at: row.get(3)?,
                asset_count: row.get::<_, i64>(4)? as usize,
                item_count: row.get::<_, i64>(5)? as usize,
            })
        })?;
        Ok(rows.collect::<Result<Vec<_>, _>>()?)
    }

    /// 从回收站恢复
    pub fn restore_project(&self, id: &str) -> StorageResult<bool> {
        let conn = self.conn.lock().expect("storage mutex poisoned");
        Ok(conn.execute("UPDATE projects SET deleted_at = NULL WHERE id = ?1 AND deleted_at IS NOT NULL", params![id])? > 0)
    }

    /// 彻底删除（只允许回收站里的工程），连同全部版本
    pub fn purge_project(&self, id: &str) -> StorageResult<bool> {
        let conn = self.conn.lock().expect("storage mutex poisoned");
        let in_trash = conn
            .prepare("SELECT 1 FROM projects WHERE id = ?1 AND deleted_at IS NOT NULL")?
            .exists(params![id])?;
        if !in_trash {
            return Ok(false);
        }
        conn.execute("DELETE FROM snapshots WHERE project_id = ?1", params![id])?;
        Ok(conn.execute("DELETE FROM projects WHERE id = ?1", params![id])? > 0)
    }

    /// 把一份工程文档直接放进回收站（用于找回的数据：由用户在回收站里决定是否恢复）
    pub fn insert_into_trash(&self, doc: &ProjectDoc) -> StorageResult<()> {
        let conn = self.conn.lock().expect("storage mutex poisoned");
        let now = chrono::Utc::now().to_rfc3339();
        conn.execute(
            "INSERT INTO projects (id, name, revision, updated_at, doc_json, deleted_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT(id) DO NOTHING",
            params![&doc.id, &doc.name, doc.revision, &doc.updated_at, serde_json::to_string(doc)?, &now],
        )?;
        Ok(())
    }

    /// 把一份没能写入工程的内容（保存冲突时编辑器里的本地修改）存成版本，不影响工程当前状态；不会被自动清理
    pub fn keep_copy(&self, doc: &ProjectDoc, label: &str) -> StorageResult<i64> {
        let conn = self.conn.lock().expect("storage mutex poisoned");
        Self::insert_snapshot(&conn, doc, &serde_json::to_string(doc)?, doc.revision, "manual", Some(label))
    }

    /// 把库里当前保存的工程状态存成一个版本（调用方已持锁）；返回版本 ID（工程不存在时 None）
    fn snapshot_stored(conn: &Connection, project_id: &str, reason: &str, label: Option<&str>) -> StorageResult<Option<i64>> {
        let raw: Option<(String, u64)> = conn
            .query_row(
                "SELECT doc_json, revision FROM projects WHERE id = ?1",
                params![project_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        let Some((doc_json, revision)) = raw else { return Ok(None) };
        let doc: ProjectDoc = serde_json::from_str(&doc_json)?;
        Self::insert_snapshot(conn, &doc, &doc_json, revision, reason, label).map(Some)
    }

    fn insert_snapshot(
        conn: &Connection,
        doc: &ProjectDoc,
        doc_json: &str,
        revision: u64,
        reason: &str,
        label: Option<&str>,
    ) -> StorageResult<i64> {
        let (duration_sec, item_count) = doc
            .timelines
            .iter()
            .find(|t| t.id == doc.active_timeline_id)
            .map(|t| {
                let end = t.items.iter().map(|i| i.start_frame + i.duration_in_frames).max().unwrap_or(0);
                (end as f64 / t.fps.max(1) as f64, t.items.len())
            })
            .unwrap_or((0.0, 0));
        conn.execute(
            "INSERT INTO snapshots (project_id, created_at, revision, reason, label, duration_sec, item_count, doc_json)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![&doc.id, chrono::Utc::now().to_rfc3339(), revision, reason, label, duration_sec, item_count as i64, doc_json],
        )?;
        let id = conn.last_insert_rowid();
        // 只保留最近 MAX_AUTO_SNAPSHOTS 个非手动版本
        conn.execute(
            "DELETE FROM snapshots WHERE project_id = ?1 AND reason != 'manual' AND id NOT IN (
                SELECT id FROM snapshots WHERE project_id = ?1 AND reason != 'manual' ORDER BY id DESC LIMIT ?2)",
            params![&doc.id, MAX_AUTO_SNAPSHOTS as i64],
        )?;
        Ok(id)
    }

    /// 存一个版本（当前保存的状态）。`min_gap_secs` > 0 时，距离上一个同原因版本太近则跳过（返回 None）
    pub fn create_snapshot(
        &self,
        project_id: &str,
        reason: &str,
        label: Option<&str>,
        min_gap_secs: i64,
    ) -> StorageResult<Option<i64>> {
        let conn = self.conn.lock().expect("storage mutex poisoned");
        if min_gap_secs > 0 {
            let last: Option<String> = conn
                .query_row(
                    "SELECT created_at FROM snapshots WHERE project_id = ?1 AND reason = ?2 ORDER BY id DESC LIMIT 1",
                    params![project_id, reason],
                    |row| row.get(0),
                )
                .optional()?;
            let recent = last
                .and_then(|t| chrono::DateTime::parse_from_rfc3339(&t).ok())
                .is_some_and(|t| (chrono::Utc::now() - t.with_timezone(&chrono::Utc)).num_seconds() < min_gap_secs);
            if recent {
                return Ok(None);
            }
        }
        Self::snapshot_stored(&conn, project_id, reason, label)
    }

    pub fn list_snapshots(&self, project_id: &str) -> StorageResult<Vec<SnapshotInfo>> {
        let conn = self.conn.lock().expect("storage mutex poisoned");
        let mut stmt = conn.prepare(
            "SELECT id, project_id, created_at, revision, reason, label, duration_sec, item_count
             FROM snapshots WHERE project_id = ?1 ORDER BY id DESC",
        )?;
        let rows = stmt.query_map(params![project_id], |row| {
            Ok(SnapshotInfo {
                id: row.get(0)?,
                project_id: row.get(1)?,
                created_at: row.get(2)?,
                revision: row.get(3)?,
                reason: row.get(4)?,
                label: row.get(5)?,
                duration_sec: row.get(6)?,
                item_count: row.get::<_, i64>(7)? as usize,
            })
        })?;
        Ok(rows.collect::<Result<Vec<_>, _>>()?)
    }

    /// 读出某个版本的完整工程
    pub fn load_snapshot(&self, snapshot_id: i64) -> StorageResult<Option<ProjectDoc>> {
        let conn = self.conn.lock().expect("storage mutex poisoned");
        let raw: Option<String> = conn
            .query_row("SELECT doc_json FROM snapshots WHERE id = ?1", params![snapshot_id], |row| row.get(0))
            .optional()?;
        Ok(match raw {
            Some(s) => Some(parse_doc(&s)?),
            None => None,
        })
    }

    /// 恢复到某个版本：先把当前状态存成「恢复前」版本，再把版本内容写成当前工程（revision 继续递增）
    pub fn restore_snapshot(&self, snapshot_id: i64) -> StorageResult<ProjectDoc> {
        let snap = self.load_snapshot(snapshot_id)?.ok_or_else(|| StorageError::NotFound(format!("版本 {snapshot_id}")))?;
        {
            let conn = self.conn.lock().expect("storage mutex poisoned");
            Self::snapshot_stored(&conn, &snap.id, "before-restore", None)?;
        }
        self.save_project(snap, None)
    }

    pub fn rename_snapshot(&self, snapshot_id: i64, label: &str) -> StorageResult<()> {
        let conn = self.conn.lock().expect("storage mutex poisoned");
        conn.execute(
            "UPDATE snapshots SET label = ?2, reason = CASE WHEN reason = 'manual' THEN reason ELSE 'manual' END WHERE id = ?1",
            params![snapshot_id, label],
        )?;
        Ok(())
    }

    pub fn delete_snapshot(&self, snapshot_id: i64) -> StorageResult<bool> {
        let conn = self.conn.lock().expect("storage mutex poisoned");
        Ok(conn.execute("DELETE FROM snapshots WHERE id = ?1", params![snapshot_id])? > 0)
    }

    pub fn get_kv(&self, key: &str) -> StorageResult<Option<String>> {
        let conn = self.conn.lock().expect("storage mutex poisoned");
        Ok(conn
            .query_row("SELECT v FROM kv WHERE k = ?1", params![key], |row| row.get(0))
            .optional()?)
    }

    pub fn set_kv(&self, key: &str, value: &str) -> StorageResult<()> {
        let conn = self.conn.lock().expect("storage mutex poisoned");
        conn.execute(
            "INSERT INTO kv (k, v) VALUES (?1, ?2) ON CONFLICT(k) DO UPDATE SET v = excluded.v",
            params![key, value],
        )?;
        Ok(())
    }

    pub fn delete_kv(&self, key: &str) -> StorageResult<()> {
        let conn = self.conn.lock().expect("storage mutex poisoned");
        conn.execute("DELETE FROM kv WHERE k = ?1", params![key])?;
        Ok(())
    }

    /// 删除以 `prefix` 开头的全部记录
    pub fn delete_kv_prefix(&self, prefix: &str) -> StorageResult<()> {
        let conn = self.conn.lock().expect("storage mutex poisoned");
        conn.execute("DELETE FROM kv WHERE substr(k, 1, length(?1)) = ?1", params![prefix])?;
        Ok(())
    }
}

/// 读出工程文档，顺便修好结构问题（编号重复、轨道缺失等，早期版本的缺陷可能留下）；下次保存时写回
fn parse_doc(raw: &str) -> StorageResult<ProjectDoc> {
    let mut doc: ProjectDoc = serde_json::from_str(raw)?;
    opencut_core::integrity::repair(&mut doc);
    Ok(doc)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 早期版本解包嵌套复合片段会留下重复编号：载入时修好，界面与 AI 读到的编号一致，保存后写回
    #[test]
    fn loading_repairs_duplicate_clip_ids() {
        let store = ProjectStore::open_in_memory().unwrap();
        let mut doc = ProjectDoc::new("旧工程");
        let item = |start: i64| serde_json::from_value(serde_json::json!({ "id": "x", "kind": "text", "trackId": "C1", "startFrame": start, "durationInFrames": 30 })).unwrap();
        doc.timelines[0].items = vec![item(0), item(30)];
        let id = store.save_project(doc, None).unwrap().id;
        let loaded = store.load_project(&id).unwrap().unwrap();
        assert_eq!(loaded.timelines[0].items.iter().map(|i| i.id.as_str()).collect::<Vec<_>>(), ["x", "x_2"]);
        assert_eq!(store.load_project(&id).unwrap().unwrap(), loaded);
    }

    #[test]
    fn sqlite_full_crud_and_cas() {
        let store = ProjectStore::open_in_memory().expect("open in-memory db");
        let created = store.create_project("首支口播").expect("create");
        assert_eq!(created.revision, 1);

        let conflict = store.save_project(created.clone(), Some(99));
        assert!(matches!(conflict, Err(StorageError::RevisionConflict { .. })));

        let renamed = store.rename_project(&created.id, "口播精剪 v2").expect("rename");
        assert_eq!(renamed.name, "口播精剪 v2");
        assert_eq!(renamed.revision, 2);

        let dup = store.duplicate_project(&renamed.id).expect("duplicate");
        assert_ne!(dup.id, renamed.id);
        assert!(dup.name.contains("副本"));

        let list = store.list_projects().expect("list");
        assert_eq!(list.len(), 2);

        assert!(store.delete_project(&dup.id).expect("delete"));
        assert_eq!(store.list_projects().expect("list after delete").len(), 1);

        store.set_kv("lastProjectId", &renamed.id).expect("set kv");
        assert_eq!(
            store.get_kv("lastProjectId").expect("get kv").as_deref(),
            Some(renamed.id.as_str())
        );
        store.delete_kv("lastProjectId").expect("del kv");
        assert_eq!(store.get_kv("lastProjectId").expect("get kv after del"), None);
    }

    #[test]
    fn snapshots_auto_manual_restore_and_retention() {
        let store = ProjectStore::open_in_memory().unwrap();
        let mut doc = store.create_project("版本").unwrap();
        // 第一次覆盖保存：此前没有任何版本 → 自动存下覆盖前的状态
        doc.name = "改名一次".into();
        let doc = store.save_project(doc, None).unwrap();
        let list = store.list_snapshots(&doc.id).unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].reason, "auto");
        // 5 分钟内再保存不再自动存
        let mut d2 = doc.clone();
        d2.name = "改名两次".into();
        let d2 = store.save_project(d2, None).unwrap();
        assert_eq!(store.list_snapshots(&doc.id).unwrap().len(), 1);

        // 手动版本 + 同原因最小间隔
        let manual = store.create_snapshot(&doc.id, "manual", Some("粗剪完成"), 0).unwrap().unwrap();
        assert!(store.create_snapshot(&doc.id, "ai", None, 20).unwrap().is_some());
        assert!(store.create_snapshot(&doc.id, "ai", None, 20).unwrap().is_none(), "20 秒内不重复存 AI 版本");

        // 恢复到第一个自动版本（名字还是原名），恢复前的状态也存下
        let first = store.list_snapshots(&doc.id).unwrap().last().unwrap().id;
        let restored = store.restore_snapshot(first).unwrap();
        assert_eq!(restored.name, "版本");
        assert!(restored.revision > d2.revision, "revision 继续递增");
        let list = store.list_snapshots(&doc.id).unwrap();
        assert_eq!(list[0].reason, "before-restore");
        assert_eq!(store.load_snapshot(list[0].id).unwrap().unwrap().name, "改名两次");
        assert!(list.iter().any(|s| s.id == manual && s.label.as_deref() == Some("粗剪完成")));

        // 保留上限：大量 AI 版本只留最近 MAX_AUTO_SNAPSHOTS 个，手动版本保留
        for _ in 0..(MAX_AUTO_SNAPSHOTS + 10) {
            store.create_snapshot(&doc.id, "ai", None, 0).unwrap();
        }
        let list = store.list_snapshots(&doc.id).unwrap();
        assert_eq!(list.iter().filter(|s| s.reason != "manual").count(), MAX_AUTO_SNAPSHOTS);
        assert!(list.iter().any(|s| s.id == manual));

        // 列表摘要不依赖反序列化完整文档
        let projects = store.list_projects().unwrap();
        assert_eq!(projects[0].timeline_count, 1);

        // 删除只移入回收站：版本保留；彻底删除才连带删除版本
        assert!(store.delete_project(&doc.id).unwrap());
        assert!(!store.list_snapshots(&doc.id).unwrap().is_empty());
        assert!(store.purge_project(&doc.id).unwrap());
        assert!(store.list_snapshots(&doc.id).unwrap().is_empty());
    }

    #[test]
    fn deleted_projects_go_to_trash_and_can_be_restored() {
        let store = ProjectStore::open_in_memory().unwrap();
        let mut doc = store.create_project("口播").unwrap();
        doc.timelines[0].items.push(serde_json::from_value(serde_json::json!({
            "id": "c1", "kind": "video", "trackId": "V1", "startFrame": 0, "durationInFrames": 30
        })).unwrap());
        let doc = store.save_project(doc.clone(), Some(doc.revision)).unwrap();
        let keep = store.create_project("另一个").unwrap();

        assert!(store.delete_project(&doc.id).unwrap());
        assert!(!store.delete_project(&doc.id).unwrap(), "已在回收站");
        assert!(store.load_project(&doc.id).unwrap().is_none(), "回收站里的工程不能打开");
        assert_eq!(store.list_projects().unwrap().iter().map(|p| p.id.clone()).collect::<Vec<_>>(), vec![keep.id.clone()]);
        let trash = store.list_trash().unwrap();
        assert_eq!(trash.len(), 1);
        assert_eq!((trash[0].name.as_str(), trash[0].item_count), ("口播", 1));
        // 删除后迟到的保存被拒绝
        assert!(matches!(store.save_project(doc.clone(), Some(doc.revision)), Err(StorageError::InTrash(_))));
        assert!(!store.purge_project(&keep.id).unwrap(), "不在回收站的工程不能彻底删除");

        assert!(store.restore_project(&doc.id).unwrap());
        assert_eq!(store.load_project(&doc.id).unwrap().unwrap().timelines[0].items.len(), 1);
        assert!(store.list_trash().unwrap().is_empty());

        // 找回的数据直接放进回收站，由用户决定是否恢复
        let mut found = doc.clone();
        found.id = "proj_found".into();
        store.insert_into_trash(&found).unwrap();
        assert_eq!(store.list_trash().unwrap()[0].id, "proj_found");
    }

    #[test]
    fn unsaved_edits_can_be_kept_as_a_version_without_touching_the_project() {
        let store = ProjectStore::open_in_memory().unwrap();
        let doc = store.create_project("磁盘").unwrap();
        let mut local = doc.clone();
        local.name = "本地".into();
        let id = store.keep_copy(&local, "冲突时未保存的修改").unwrap();
        assert_eq!(store.load_project(&doc.id).unwrap().unwrap().name, "磁盘");
        assert_eq!(store.load_snapshot(id).unwrap().unwrap().name, "本地");
        for _ in 0..(MAX_AUTO_SNAPSHOTS + 5) {
            store.create_snapshot(&doc.id, "tool", None, 0).unwrap();
        }
        assert!(store.list_snapshots(&doc.id).unwrap().iter().any(|s| s.id == id), "不会被自动清理");
        assert_eq!(store.restore_snapshot(id).unwrap().name, "本地");
    }
}
