//! API Key 等机密的保存：macOS 钥匙串 / Windows 凭据管理器。

use crate::PalResult;

/// 读取；没有保存过时为 `None`
pub fn read(service: &str) -> Option<String> {
    imp::read(service).map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
}

/// 保存，空字符串表示删除
pub fn write(service: &str, secret: &str) -> PalResult<()> {
    if secret.is_empty() {
        imp::delete(service);
        return Ok(());
    }
    imp::write(service, secret)
}

#[cfg(target_os = "macos")]
mod imp {
    use crate::{process::command, PalError, PalResult};

    pub fn read(service: &str) -> Option<String> {
        let out = command("security").args(["find-generic-password", "-a", "opencut", "-s", service, "-w"]).output().ok()?;
        out.status.success().then(|| String::from_utf8_lossy(&out.stdout).into_owned())
    }

    pub fn delete(service: &str) {
        let _ = command("security").args(["delete-generic-password", "-a", "opencut", "-s", service]).output();
    }

    pub fn write(service: &str, secret: &str) -> PalResult<()> {
        // -U 覆盖已有条目；-w 放在最后从参数读取（security 不支持从 stdin 读密码，进程存活时间极短）
        let out = command("security")
            .args(["add-generic-password", "-U", "-a", "opencut", "-s", service, "-l", "OpenCut AI API Key", "-w", secret])
            .output()?;
        if out.status.success() {
            Ok(())
        } else {
            Err(PalError::Platform(format!("写入钥匙串失败: {}", String::from_utf8_lossy(&out.stderr).trim())))
        }
    }
}

#[cfg(windows)]
mod imp {
    use crate::{PalError, PalResult};
    use windows_sys::Win32::Security::Credentials::{
        CredDeleteW, CredFree, CredReadW, CredWriteW, CREDENTIALW, CRED_PERSIST_LOCAL_MACHINE, CRED_TYPE_GENERIC,
    };

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    pub fn read(service: &str) -> Option<String> {
        let target = wide(service);
        let mut cred: *mut CREDENTIALW = std::ptr::null_mut();
        // SAFETY: `target` 以 0 结尾；成功时 `cred` 指向系统分配的结构，读完用 CredFree 释放
        unsafe {
            if CredReadW(target.as_ptr(), CRED_TYPE_GENERIC, 0, &mut cred) == 0 {
                return None;
            }
            let c = &*cred;
            let secret = if c.CredentialBlobSize == 0 {
                None
            } else {
                String::from_utf8(std::slice::from_raw_parts(c.CredentialBlob, c.CredentialBlobSize as usize).to_vec()).ok()
            };
            CredFree(cred.cast());
            secret
        }
    }

    pub fn delete(service: &str) {
        let target = wide(service);
        // SAFETY: `target` 以 0 结尾；条目不存在时只返回失败
        unsafe { CredDeleteW(target.as_ptr(), CRED_TYPE_GENERIC, 0) };
    }

    pub fn write(service: &str, secret: &str) -> PalResult<()> {
        let mut target = wide(service);
        let mut user = wide("opencut");
        let mut blob = secret.as_bytes().to_vec();
        // SAFETY: CREDENTIALW 全零是合法初值；各指针在调用期间有效，系统会复制内容
        let ok = unsafe {
            let mut cred: CREDENTIALW = std::mem::zeroed();
            cred.Type = CRED_TYPE_GENERIC;
            cred.TargetName = target.as_mut_ptr();
            cred.UserName = user.as_mut_ptr();
            cred.CredentialBlob = blob.as_mut_ptr();
            cred.CredentialBlobSize = blob.len() as u32;
            cred.Persist = CRED_PERSIST_LOCAL_MACHINE;
            CredWriteW(&cred, 0)
        };
        if ok == 0 {
            return Err(PalError::Platform(format!("写入 Windows 凭据管理器失败: {}", std::io::Error::last_os_error())));
        }
        Ok(())
    }
}

#[cfg(not(any(target_os = "macos", windows)))]
mod imp {
    use crate::{PalError, PalResult};

    pub fn read(_: &str) -> Option<String> {
        None
    }

    pub fn delete(_: &str) {}

    pub fn write(_: &str, _: &str) -> PalResult<()> {
        Err(PalError::Unsupported("安全保存 API Key，请改用环境变量 ANTHROPIC_API_KEY / OPENAI_API_KEY"))
    }
}

#[cfg(all(test, windows))]
mod tests {
    #[test]
    fn secrets_round_trip() {
        let name = format!("opencut-test-{}", std::process::id());
        assert_eq!(super::read(&name), None);
        super::write(&name, "sk-测试-1").unwrap();
        super::write(&name, "sk-测试-2").unwrap();
        assert_eq!(super::read(&name).as_deref(), Some("sk-测试-2"));
        super::write(&name, "").unwrap();
        assert_eq!(super::read(&name), None);
    }
}
