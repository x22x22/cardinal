use std::{
    ffi::CStr,
    os::unix::{ffi::OsStrExt, fs::MetadataExt},
    path::{Path, PathBuf},
};

/// 本地真实文件系统类型；跳过 autofs/devfs 等伪文件系统。
const VIRTUAL_FS_TYPES: &[&str] = &["autofs", "devfs", "fdesc", "nullfs", "volfs"];

/// 通过 `getfsstat` 看到的挂载卷。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MountedVolume {
    pub mount_point: PathBuf,
    pub fs_type: String,
    /// 卷的稳定身份（APFS/HFS 等的卷 UUID）。个别文件系统取不到时为 `None`。
    pub volume_uuid: Option<String>,
    /// 当前挂载实例的 `st_dev`，仅在 UUID 不可用时作为兜底身份。
    pub device: u64,
    pub is_local: bool,
}

/// 读取当前进程可见的所有本地挂载卷（不含伪文件系统）。
pub fn mounted_volumes() -> Vec<MountedVolume> {
    unsafe {
        let count = libc::getfsstat(std::ptr::null_mut(), 0, libc::MNT_NOWAIT);
        if count <= 0 {
            return Vec::new();
        }
        let mut buf: Vec<libc::statfs> = vec![std::mem::zeroed(); count as usize];
        let got = libc::getfsstat(
            buf.as_mut_ptr(),
            (buf.len() * std::mem::size_of::<libc::statfs>()) as i32,
            libc::MNT_NOWAIT,
        );
        if got < 0 {
            return Vec::new();
        }
        buf.truncate(got as usize);

        buf.iter()
            .filter_map(|fs| {
                let is_local = fs.f_flags & (libc::MNT_LOCAL as u32) != 0;
                let fs_type = CStr::from_ptr(fs.f_fstypename.as_ptr())
                    .to_string_lossy()
                    .into_owned();
                if !is_local || VIRTUAL_FS_TYPES.contains(&fs_type.as_str()) {
                    return None;
                }
                let mount_point = PathBuf::from(
                    std::ffi::OsStr::from_bytes(CStr::from_ptr(fs.f_mntonname.as_ptr()).to_bytes())
                        .to_os_string(),
                );
                let device = std::fs::metadata(&mount_point)
                    .map(|metadata| metadata.dev())
                    .unwrap_or(0);
                let volume_uuid = volume_uuid(&mount_point);
                Some(MountedVolume {
                    mount_point,
                    fs_type,
                    volume_uuid,
                    device,
                    is_local,
                })
            })
            .collect()
    }
}

/// 取路径所在卷的 UUID（APFS/HFS 等）。取不到时返回 `None`。
pub fn volume_uuid(path: &Path) -> Option<String> {
    let bytes = volume_uuid_bytes(path)?;
    Some(format_volume_uuid(&bytes))
}

fn volume_uuid_bytes(path: &Path) -> Option<[u8; 16]> {
    let c_path = std::ffi::CString::new(path.as_os_str().as_bytes()).ok()?;
    let mut attr_list: libc::attrlist = unsafe { std::mem::zeroed() };
    attr_list.bitmapcount = libc::ATTR_BIT_MAP_COUNT;
    attr_list.volattr = libc::ATTR_VOL_INFO | libc::ATTR_VOL_UUID;
    let mut buf = [0u8; 64];
    let result = unsafe {
        libc::getattrlist(
            c_path.as_ptr(),
            &mut attr_list as *mut libc::attrlist as *mut libc::c_void,
            buf.as_mut_ptr() as *mut libc::c_void,
            buf.len(),
            0,
        )
    };
    if result != 0 {
        return None;
    }
    let length = u32::from_ne_bytes(buf.get(0..4)?.try_into().ok()?) as usize;
    if length < 4 + 16 {
        return None;
    }
    buf[4..20].try_into().ok()
}

fn format_volume_uuid(bytes: &[u8; 16]) -> String {
    let hex: String = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
    format!(
        "{}-{}-{}-{}-{}",
        &hex[0..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..32]
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_volume_uuid_like_diskutil() {
        let bytes = [
            0xdc, 0x43, 0xb3, 0xe2, 0xa9, 0xaa, 0x4d, 0x2d, 0xad, 0xfd, 0x1c, 0x4f, 0x2a, 0x1b,
            0x2c, 0x9d,
        ];
        assert_eq!(
            format_volume_uuid(&bytes),
            "dc43b3e2-a9aa-4d2d-adfd-1c4f2a1b2c9d"
        );
    }

    #[test]
    fn mounted_volumes_are_local_and_have_mount_points() {
        for volume in mounted_volumes() {
            assert!(volume.is_local);
            assert!(volume.mount_point.is_absolute());
            assert!(!VIRTUAL_FS_TYPES.contains(&volume.fs_type.as_str()));
        }
    }
}
