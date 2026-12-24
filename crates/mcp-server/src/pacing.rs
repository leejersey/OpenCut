//! 停顿松紧偏好：用户选一次，AI 剪辑与「收紧停顿」按钮都按它来。

use opencut_storage::ProjectStore;

const KEY: &str = "pacing";

pub struct Pacing {
    pub id: &'static str,
    pub label: &'static str,
    /// `clean_script` 的停顿压缩规则
    pub rule: &'static str,
}

/// 第二档是默认
pub const PACINGS: [Pacing; 3] = [
    Pacing { id: "tight", label: "紧凑", rule: "compress:120" },
    Pacing { id: "standard", label: "标准", rule: "compress:160" },
    Pacing { id: "relaxed", label: "舒缓", rule: "compress:300" },
];

pub fn load(store: &ProjectStore) -> &'static Pacing {
    let saved = store.get_kv(KEY).ok().flatten();
    PACINGS.iter().find(|p| saved.as_deref() == Some(p.id)).unwrap_or(&PACINGS[1])
}

pub fn save(store: &ProjectStore, id: &str) -> Result<&'static Pacing, String> {
    let pacing = PACINGS.iter().find(|p| p.id == id).ok_or_else(|| format!("未知的停顿松紧: {id}"))?;
    store.set_kv(KEY, pacing.id).map_err(|e| e.to_string())?;
    Ok(pacing)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preference_is_remembered_and_unknown_values_are_rejected() {
        let store = ProjectStore::open_in_memory().unwrap();
        assert_eq!(load(&store).id, "standard");
        save(&store, "tight").unwrap();
        assert_eq!(load(&store).rule, "compress:120");
        assert!(save(&store, "x").is_err());
        assert_eq!(load(&store).id, "tight");
    }
}
