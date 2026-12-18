//! 素材重新链接：文件移动 / 改名后按指纹、文件名与时长找回。
//!
//! 指纹 = 文件大小 + 首尾各 1MB 内容的 FNV-1a 哈希（导入时记录在 `source_content_hash`），
//! 只读 2MB，毫秒级；文件被改名也能认出来。旧工程没有指纹时退回「同名 + 时长一致」。

use crate::{infer_media_kind, probe_media_file};
use opencut_core::MediaKind;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

const SAMPLE_BYTES: u64 = 1024 * 1024;
/// 单次查找最多遍历的文件数（防止误选根目录时扫描整盘）
pub const MAX_SCAN_FILES: usize = 50_000;
/// 同名文件的时长允许误差（秒）
const DURATION_TOLERANCE_SEC: f64 = 0.25;

fn fnv1a(hash: &mut u64, bytes: &[u8]) {
    for b in bytes {
        *hash ^= *b as u64;
        *hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
}

/// 文件指纹：`v1:<大小>:<首尾各 1MB 的 FNV-1a>`
pub fn file_fingerprint(path: &Path) -> Option<String> {
    let mut f = std::fs::File::open(path).ok()?;
    let size = f.metadata().ok()?.len();
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    let mut buf = vec![0u8; SAMPLE_BYTES.min(size) as usize];
    f.read_exact(&mut buf).ok()?;
    fnv1a(&mut hash, &buf);
    if size > SAMPLE_BYTES {
        let tail = SAMPLE_BYTES.min(size - SAMPLE_BYTES);
        f.seek(SeekFrom::Start(size - tail)).ok()?;
        let mut buf = vec![0u8; tail as usize];
        f.read_exact(&mut buf).ok()?;
        fnv1a(&mut hash, &buf);
    }
    Some(format!("v1:{size}:{hash:016x}"))
}

fn fingerprint_size(fp: &str) -> Option<u64> {
    fp.strip_prefix("v1:")?.split(':').next()?.parse().ok()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RelinkTarget {
    pub asset_id: String,
    /// 原文件名（含扩展名）
    pub name: String,
    pub kind: MediaKind,
    #[serde(default)]
    pub duration_sec: Option<f64>,
    #[serde(default)]
    pub fingerprint: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RelinkMatch {
    pub asset_id: String,
    pub path: String,
    /// fingerprint：内容一致（可能已改名）；nameDuration：同名且时长一致；name：同名（无法校验时长）
    pub method: String,
}

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RelinkReport {
    pub matches: Vec<RelinkMatch>,
    pub scanned_files: usize,
    /// 扫描文件数达到上限，结果可能不完整
    pub truncated: bool,
}

/// 递归列出文件夹内的媒体文件（跳过隐藏目录）
fn walk_media(root: &Path, out: &mut Vec<PathBuf>) -> bool {
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else { continue };
        for entry in entries.flatten() {
            let path = entry.path();
            let hidden = path.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.starts_with('.'));
            if hidden {
                continue;
            }
            let Ok(ft) = entry.file_type() else { continue };
            if ft.is_dir() {
                stack.push(path);
            } else if ft.is_file() && infer_media_kind(&path).is_some() {
                out.push(path);
                if out.len() >= MAX_SCAN_FILES {
                    return true;
                }
            }
        }
    }
    false
}

/// 在文件夹中为离线素材查找替代文件
pub fn find_relink_candidates(folder: &Path, targets: &[RelinkTarget]) -> RelinkReport {
    let mut files = Vec::new();
    let truncated = walk_media(folder, &mut files);
    let mut by_name: HashMap<String, Vec<&PathBuf>> = HashMap::new();
    let mut by_size: HashMap<u64, Vec<&PathBuf>> = HashMap::new();
    for f in &files {
        if let Some(n) = f.file_name().and_then(|n| n.to_str()) {
            by_name.entry(n.to_lowercase()).or_default().push(f);
        }
        if let Ok(m) = std::fs::metadata(f) {
            by_size.entry(m.len()).or_default().push(f);
        }
    }
    let mut fp_cache: HashMap<PathBuf, Option<String>> = HashMap::new();
    let mut fp_of = |p: &PathBuf| -> Option<String> {
        fp_cache.entry(p.clone()).or_insert_with(|| file_fingerprint(p)).clone()
    };
    let mut matches = Vec::new();
    for t in targets {
        let found = (|| {
            // 1) 指纹一致：只对大小相同的文件计算指纹
            if let Some(fp) = t.fingerprint.as_deref() {
                if let Some(size) = fingerprint_size(fp) {
                    for p in by_size.get(&size).into_iter().flatten() {
                        if fp_of(p).as_deref() == Some(fp) {
                            return Some(((*p).clone(), "fingerprint"));
                        }
                    }
                }
            }
            // 2) 同名：有指纹时必须一致；否则校验时长（图片不校验）
            let same_name = by_name.get(&t.name.to_lowercase())?;
            for p in same_name {
                if let Some(fp) = t.fingerprint.as_deref() {
                    if fp_of(p).as_deref() == Some(fp) {
                        return Some(((*p).clone(), "fingerprint"));
                    }
                    continue;
                }
                match (t.kind, t.duration_sec) {
                    (MediaKind::Image | MediaKind::Subtitle, _) | (_, None) => return Some(((*p).clone(), "name")),
                    (_, Some(want)) => {
                        let got = probe_media_file(p).ok().and_then(|pr| pr.duration_sec);
                        if got.is_some_and(|g| (g - want).abs() <= DURATION_TOLERANCE_SEC) {
                            return Some(((*p).clone(), "nameDuration"));
                        }
                    }
                }
            }
            None
        })();
        if let Some((path, method)) = found {
            matches.push(RelinkMatch {
                asset_id: t.asset_id.clone(),
                path: path.to_string_lossy().into_owned(),
                method: method.into(),
            });
        }
    }
    RelinkReport { matches, scanned_files: files.len(), truncated }
}

/// 批量检查文件是否存在（素材离线检测）
pub fn check_paths_exist(paths: &[String]) -> Vec<bool> {
    paths.iter().map(|p| Path::new(p).is_file()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::resolve_ffmpeg_bin;
    use std::process::Command;

    fn clip(path: &Path, secs: u32, freq: u32) {
        let ok = Command::new(resolve_ffmpeg_bin())
            .args(["-v", "error", "-y", "-f", "lavfi", "-i"])
            .arg(format!("sine=frequency={freq}:duration={secs}"))
            .arg(path)
            .status()
            .unwrap()
            .success();
        assert!(ok);
    }

    #[test]
    fn fingerprint_is_stable_and_content_sensitive() {
        let dir = std::env::temp_dir().join(format!("opencut_fp_{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&dir).unwrap();
        let a = dir.join("a.bin");
        let b = dir.join("b.bin");
        let big: Vec<u8> = (0..3 * 1024 * 1024u32).map(|i| (i % 251) as u8).collect();
        std::fs::write(&a, &big).unwrap();
        let mut changed = big.clone();
        *changed.last_mut().unwrap() ^= 1; // 只改最后一个字节：尾部采样能发现
        std::fs::write(&b, &changed).unwrap();
        let fa = file_fingerprint(&a).unwrap();
        assert_eq!(file_fingerprint(&a).unwrap(), fa);
        assert_ne!(file_fingerprint(&b).unwrap(), fa);
        assert_eq!(fingerprint_size(&fa), Some(3 * 1024 * 1024));
        std::fs::copy(&a, dir.join("renamed.bin")).unwrap();
        assert_eq!(file_fingerprint(&dir.join("renamed.bin")).unwrap(), fa, "改名不影响指纹");
        assert_eq!(check_paths_exist(&[a.to_string_lossy().into(), "/nope/x.mp4".into()]), vec![true, false]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn finds_moved_renamed_and_same_name_files() {
        let dir = std::env::temp_dir().join(format!("opencut_relink_{}", uuid::Uuid::new_v4().simple()));
        let sub = dir.join("deep/nested");
        std::fs::create_dir_all(&sub).unwrap();
        // 被改名的文件（有指纹）
        let renamed = sub.join("final_v2.m4a");
        clip(&renamed, 2, 440);
        let fp = file_fingerprint(&renamed).unwrap();
        // 同名但时长不同（另一条素材）与同名时长一致（旧工程无指纹）
        clip(&dir.join("talk.m4a"), 3, 500);
        clip(&sub.join("bgm.m4a"), 2, 600);
        // 隐藏目录里的不算
        std::fs::create_dir_all(dir.join(".trash")).unwrap();
        clip(&dir.join(".trash/talk2.m4a"), 1, 700);

        let targets = vec![
            RelinkTarget { asset_id: "a1".into(), name: "interview.m4a".into(), kind: MediaKind::Audio, duration_sec: Some(2.0), fingerprint: Some(fp) },
            RelinkTarget { asset_id: "a2".into(), name: "talk.m4a".into(), kind: MediaKind::Audio, duration_sec: Some(10.0), fingerprint: None },
            RelinkTarget { asset_id: "a3".into(), name: "BGM.m4a".into(), kind: MediaKind::Audio, duration_sec: Some(2.0), fingerprint: None },
            RelinkTarget { asset_id: "a4".into(), name: "talk2.m4a".into(), kind: MediaKind::Audio, duration_sec: None, fingerprint: None },
        ];
        let report = find_relink_candidates(&dir, &targets);
        assert_eq!(report.scanned_files, 3);
        let get = |id: &str| report.matches.iter().find(|m| m.asset_id == id);
        assert_eq!(get("a1").map(|m| m.method.as_str()), Some("fingerprint"));
        assert!(get("a1").unwrap().path.ends_with("final_v2.m4a"), "改名的文件按指纹找回");
        assert!(get("a2").is_none(), "同名但时长不符不能链接");
        assert_eq!(get("a3").map(|m| m.method.as_str()), Some("nameDuration"), "文件名不区分大小写");
        assert!(get("a4").is_none(), "隐藏目录不扫描");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
