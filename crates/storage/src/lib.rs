//! SQLite 单一事实源存储层（`rusqlite` bundled + WAL + CAS 乐观锁 + 完整工程 CRUD）

use opencut_core::{ProjectDoc, ProjectSummary};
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
    #[error("工程写入版本冲突（期望 revision={expected}，实际={actual}）")]
    RevisionConflict { expected: u64, actual: u64 },
}

pub type StorageResult<T> = Result<T, StorageError>;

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
            "#,
        )?;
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
        let current_rev: Option<u64> = conn
            .query_row(
                "SELECT revision FROM projects WHERE id = ?1",
                params![&doc.id],
                |row| row.get(0),
            )
            .optional()?;

        if let (Some(expected), Some(actual)) = (expected_revision, current_rev) {
            if expected != actual {
                return Err(StorageError::RevisionConflict { expected, actual });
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
                "SELECT doc_json FROM projects WHERE id = ?1",
                params![id],
                |row| row.get(0),
            )
            .optional()?;
        match raw {
            Some(s) => Ok(Some(serde_json::from_str(&s)?)),
            None => Ok(None),
        }
    }

    pub fn list_projects(&self) -> StorageResult<Vec<ProjectSummary>> {
        let conn = self.conn.lock().expect("storage mutex poisoned");
        let mut stmt = conn.prepare(
            "SELECT doc_json FROM projects ORDER BY updated_at DESC",
        )?;
        let rows = stmt.query_map([], |row| row.get::<_, String>(0))?;
        let mut out = Vec::new();
        for r in rows {
            let raw = r?;
            let doc: ProjectDoc = serde_json::from_str(&raw)?;
            out.push(ProjectSummary {
                id: doc.id,
                name: doc.name,
                revision: doc.revision,
                updated_at: doc.updated_at,
                timeline_count: doc.timelines.len(),
                asset_count: doc.assets.len(),
            });
        }
        Ok(out)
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

    pub fn delete_project(&self, id: &str) -> StorageResult<bool> {
        let conn = self.conn.lock().expect("storage mutex poisoned");
        let affected = conn.execute("DELETE FROM projects WHERE id = ?1", params![id])?;
        Ok(affected > 0)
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
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
