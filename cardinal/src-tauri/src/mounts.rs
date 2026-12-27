//! 嵌套挂载卷支持。
//!
//! 监控根所在卷的 FSEvents 流能收到嵌套挂载卷的实时事件，但：
//! 1. 挂载时卷内已有文件不会产生逐文件事件（只会有一个 Mount 事件）；
//! 2. 父卷的 FSEvents 历史回放不包含嵌套卷自己的历史事件；
//! 3. 挂载点替换/卸载后，缓存里旧卷的子树必须整体换回下层目录。
//!
//! 因此这里负责发现监控根下的本地挂载卷，并为每个卷维护独立的监听流与
//! 已经同步进索引的卷状态（随索引一起落盘）。

use crate::multi_cache::{MultiCache, SlotSnapshot};
use cardinal_sdk::{EventWatcher, MountedVolume, mounted_volumes, volume_uuid};
use fswalk::IgnoreMatcher;
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    error::Error,
    fs,
    io::ErrorKind,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    time::Instant,
};
use tracing::{info, warn};

const MOUNT_STATE_VERSION: u32 = 1;

/// 已经同步进索引的嵌套挂载卷。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MountRecord {
    pub root: String,
    pub mount_point: String,
    pub volume_uuid: String,
    pub fs_type: String,
}

/// 监控根所在卷的稳定身份（根路径本身也可能是一个 APFS 卷挂载点）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RootVolumeRecord {
    pub root: String,
    pub volume_uuid: String,
}

#[derive(Debug, Serialize, Deserialize)]
struct MountStateFile {
    version: u32,
    mounts: Vec<MountRecord>,
    #[serde(default)]
    roots: Vec<RootVolumeRecord>,
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) struct MountStateSnapshot {
    pub mounts: Vec<MountRecord>,
    pub roots: Vec<RootVolumeRecord>,
}

/// 挂载状态文件与索引文件放在同一目录，避免破坏既有索引格式。
pub fn mount_state_path(db_path: &Path) -> PathBuf {
    db_path.with_extension("mounts.json")
}

pub(crate) fn read_mount_state(path: &Path) -> MountStateSnapshot {
    match fs::read(path) {
        Ok(bytes) => match serde_json::from_slice::<MountStateFile>(&bytes) {
            Ok(state) if state.version == MOUNT_STATE_VERSION => MountStateSnapshot {
                mounts: state.mounts,
                roots: state.roots,
            },
            Ok(state) => {
                warn!(
                    version = state.version,
                    "忽略不支持的挂载状态版本，启动时重扫挂载卷"
                );
                MountStateSnapshot::default()
            }
            Err(error) => {
                warn!(error = %error, path = %path.display(), "挂载状态文件损坏，忽略");
                MountStateSnapshot::default()
            }
        },
        Err(error) if error.kind() == ErrorKind::NotFound => MountStateSnapshot::default(),
        Err(error) => {
            warn!(error = %error, path = %path.display(), "读取挂载状态失败，忽略");
            MountStateSnapshot::default()
        }
    }
}

pub(crate) fn write_mount_state(
    path: &Path,
    mounts: &[MountRecord],
    roots: &[RootVolumeRecord],
) -> Result<(), Box<dyn Error>> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let data = serde_json::to_vec_pretty(&MountStateFile {
        version: MOUNT_STATE_VERSION,
        mounts: mounts.to_vec(),
        roots: roots.to_vec(),
    })?;
    let mut tmp_name = path.as_os_str().to_os_string();
    tmp_name.push(".tmp");
    let tmp_path = PathBuf::from(tmp_name);
    fs::write(&tmp_path, data)?;
    fs::rename(&tmp_path, path)?;
    Ok(())
}

fn volume_identity(path: &Path) -> String {
    volume_uuid(path).unwrap_or_else(|| {
        let device = fs::metadata(path)
            .map(|metadata| metadata.dev())
            .unwrap_or(0);
        format!("dev:{device}")
    })
}

/// 监控根自身的卷身份。
pub(crate) fn discover_root_records(cache: &mut MultiCache) -> Vec<RootVolumeRecord> {
    let mut records: Vec<RootVolumeRecord> = cache
        .slot_snapshots()
        .into_iter()
        .map(|slot| RootVolumeRecord {
            volume_uuid: volume_identity(&slot.root),
            root: slot.root.to_string_lossy().into_owned(),
        })
        .collect();
    records.sort_by(|a, b| a.root.cmp(&b.root));
    records
}

/// 全量构建/全量重扫完成后，记录当前挂载卷与根卷均已同步。
pub fn record_current_mount_state(cache: &mut MultiCache) {
    let roots = discover_root_records(cache);
    let mounts = discover_mounts(cache);
    cache.set_known_roots(roots);
    cache.set_known_mounts(mounts);
}

pub(crate) fn collect_mount_records(
    snapshots: &[SlotSnapshot],
    volumes: &[MountedVolume],
) -> Vec<MountRecord> {
    let mut records = Vec::new();
    let mut seen = BTreeSet::new();
    for slot in snapshots {
        let matcher = IgnoreMatcher::new(&slot.ignore_paths);
        for volume in volumes {
            if !volume.is_local {
                continue;
            }
            if volume.mount_point == slot.root {
                continue;
            }
            if !volume.mount_point.starts_with(&slot.root) {
                continue;
            }
            if matcher.is_ignored(&volume.mount_point) {
                continue;
            }
            let root = slot.root.to_string_lossy().into_owned();
            let mount_point = volume.mount_point.to_string_lossy().into_owned();
            let volume_uuid = volume
                .volume_uuid
                .clone()
                .unwrap_or_else(|| format!("dev:{}", volume.device));
            let record = MountRecord {
                root,
                mount_point,
                volume_uuid,
                fs_type: volume.fs_type.clone(),
            };
            if seen.insert((record.root.clone(), record.mount_point.clone())) {
                records.push(record);
            }
        }
    }
    records.sort_by(|a, b| {
        a.root
            .cmp(&b.root)
            .then_with(|| a.mount_point.cmp(&b.mount_point))
    });
    records
}

/// 当前监控根下应当被监听的本地挂载卷。
pub fn discover_mounts(cache: &mut MultiCache) -> Vec<MountRecord> {
    let snapshots = cache.slot_snapshots();
    collect_mount_records(&snapshots, &mounted_volumes())
}

/// 构建包含监控根与所有嵌套挂载卷的监听器。
///
/// 每个路径使用所属根的 FSEvents 水位续传；挂载卷历史事件只有在卷自己的
/// 监听流上回放才完整。
pub fn spawn_watch_watcher(cache: &mut MultiCache, latency: f64) -> EventWatcher {
    if cache.is_noop() {
        return EventWatcher::noop();
    }
    let snapshots = cache.slot_snapshots();
    let mounts = collect_mount_records(&snapshots, &mounted_volumes());
    let mut streams: Vec<(String, u64)> = Vec::with_capacity(snapshots.len() + mounts.len());
    for slot in &snapshots {
        streams.push((slot.root.to_string_lossy().into_owned(), slot.last_event_id));
    }
    for mount in &mounts {
        let mount_path = Path::new(&mount.mount_point);
        let since = snapshots
            .iter()
            .filter(|slot| mount_path.starts_with(&slot.root))
            .max_by_key(|slot| slot.root.as_os_str().len())
            .map(|slot| slot.last_event_id)
            .unwrap_or(0);
        streams.push((mount.mount_point.clone(), since));
    }
    EventWatcher::spawn_streams(&streams, latency, cache.ignore_paths())
}

/// 启动时与上次落盘的挂载状态对账。
///
/// - 新出现或卷身份变化的挂载卷：完整重扫（内存中没有它的有效数据）。
/// - 已卸载/消失的挂载卷：完整重扫原挂载点，恢复下层目录或删除旧子树。
/// - 未变化的挂载卷：依赖各自的 FSEvents 流回放关闭期间的事件。
pub fn reconcile_mounts_on_startup(cache: &mut MultiCache, db_path: &Path) {
    if cache.is_noop() {
        return;
    }
    let started = Instant::now();
    let previous = read_mount_state(&mount_state_path(db_path));
    let first_record = previous.roots.is_empty();
    let previous_roots: BTreeMap<&str, &str> = previous
        .roots
        .iter()
        .map(|record| (record.root.as_str(), record.volume_uuid.as_str()))
        .collect();
    let current_roots = discover_root_records(cache);
    let current_volumes = mounted_volumes();
    let snapshots = cache.slot_snapshots();
    let current = collect_mount_records(&snapshots, &current_volumes);
    let current_mount_points: BTreeSet<&str> = current
        .iter()
        .map(|mount| mount.mount_point.as_str())
        .collect();

    // 根路径本身也可能是 APFS 卷挂载点：卷身份变化（或首次记录）时整根重扫。
    let mut rescanned_roots: BTreeSet<String> = BTreeSet::new();
    let mut root_rescans: BTreeSet<PathBuf> = BTreeSet::new();
    for root in &current_roots {
        let previous_uuid = previous_roots.get(root.root.as_str()).copied();
        // 升级后首次记录（旧索引没有挂载状态文件）时，不因为根身份缺失就
        // 重扫整根（默认根 `/` 可能有上千万节点）；只重扫嵌套挂载卷。
        // 但根路径本身就是独立挂载卷（如 `/Volumes/Data`）时仍重扫，避免
        // 根卷在应用关闭期间被替换后索引一直停留在旧卷内容。
        let root_is_mount_point = current_volumes
            .iter()
            .any(|volume| volume.mount_point == Path::new(&root.root));
        let needs_root_rescan = if first_record {
            root_is_mount_point && root.root != "/"
        } else {
            previous_uuid != Some(root.volume_uuid.as_str())
        };
        if needs_root_rescan {
            info!(
                root = %root.root,
                previous = ?previous_uuid,
                current = %root.volume_uuid,
                "监控根所在卷首次记录或已变化，完整重扫该根"
            );
            let path = PathBuf::from(&root.root);
            rescanned_roots.insert(root.root.clone());
            root_rescans.insert(path);
        }
    }
    for path in root_rescans {
        let rescan_started = Instant::now();
        cache.rescan_path(&path);
        info!(
            path = %path.display(),
            elapsed_ms = rescan_started.elapsed().as_millis() as u64,
            "监控根完整重扫完成"
        );
    }

    let mut rescans: BTreeSet<PathBuf> = BTreeSet::new();
    for mount in &current {
        if !previous.mounts.contains(mount) && !rescanned_roots.contains(&mount.root) {
            info!(
                mount_point = %mount.mount_point,
                volume_uuid = %mount.volume_uuid,
                "挂载卷尚未同步进索引，执行完整重扫"
            );
            rescans.insert(PathBuf::from(&mount.mount_point));
        }
    }
    for old in &previous.mounts {
        if !current.contains(old)
            && !rescanned_roots.contains(&old.root)
            && !current_mount_points.contains(old.mount_point.as_str())
        {
            info!(
                mount_point = %old.mount_point,
                volume_uuid = %old.volume_uuid,
                "挂载卷在应用关闭期间卸载或消失，重扫挂载点"
            );
            rescans.insert(PathBuf::from(&old.mount_point));
        }
    }
    for path in rescans {
        let rescan_started = Instant::now();
        cache.rescan_path(&path);
        info!(
            path = %path.display(),
            elapsed_ms = rescan_started.elapsed().as_millis() as u64,
            "挂载点完整重扫完成"
        );
    }

    info!(
        previous = previous.mounts.len(),
        known = current.len(),
        elapsed_ms = started.elapsed().as_millis() as u64,
        "挂载卷启动对账完成"
    );
    cache.set_known_mounts(current);
    cache.set_known_roots(current_roots);
}

/// 运行期挂载状态对账：增删监听流，处理未伴随事件的新增/卸载卷。
///
/// `already_rescanned` 是本轮事件处理中已经由 Mount/Unmount 事件触发完整重扫
/// 的路径，避免重复重扫大卷。
pub fn reconcile_mounts_runtime(
    cache: &mut MultiCache,
    watcher: &EventWatcher,
    already_rescanned: &[PathBuf],
) {
    if cache.is_noop() {
        return;
    }
    let previous_roots = cache.known_roots().to_vec();
    let current_roots = discover_root_records(cache);
    let previous_root_map: BTreeMap<&str, &str> = previous_roots
        .iter()
        .map(|record| (record.root.as_str(), record.volume_uuid.as_str()))
        .collect();
    let mut rescanned_roots: BTreeSet<String> = BTreeSet::new();
    for root in &current_roots {
        let previous_uuid = previous_root_map.get(root.root.as_str()).copied();
        let root_path = Path::new(&root.root);
        let root_event_rescanned = already_rescanned.iter().any(|path| path == root_path);
        if previous_uuid != Some(root.volume_uuid.as_str()) {
            if !root_event_rescanned {
                info!(
                    root = %root.root,
                    "监控根所在卷已变化，完整重扫该根"
                );
                cache.rescan_path(root_path);
            }
            // 旧卷的监听流不会自动跟随新挂载卷，重启该根的监听流。
            watcher.remove_watch_path(&root.root);
            let since = cache.last_event_id_for_path(root_path);
            watcher.add_watch_path(root.root.clone(), since);
            rescanned_roots.insert(root.root.clone());
        }
    }

    let previous = cache.known_mounts().to_vec();
    let current = discover_mounts(cache);
    let was_rescanned = |mount_point: &str| {
        already_rescanned
            .iter()
            .any(|path| path == Path::new(mount_point))
    };
    let mut pending_rescans: BTreeSet<PathBuf> = BTreeSet::new();
    let mut known = Vec::with_capacity(current.len());

    for mount in &current {
        let mount_path = Path::new(&mount.mount_point);
        if !previous.contains(mount)
            && !was_rescanned(&mount.mount_point)
            && !rescanned_roots.contains(&mount.root)
        {
            info!(
                mount_point = %mount.mount_point,
                "发现未收到挂载事件的新卷，执行完整重扫"
            );
            pending_rescans.insert(mount_path.to_path_buf());
        }
        // 同一挂载点换了另一个卷时，旧卷的流还停在那里，必须重建。
        let changed_volume = previous
            .iter()
            .any(|old| old.mount_point == mount.mount_point && old != mount);
        if changed_volume {
            watcher.remove_watch_path(&mount.mount_point);
        }
        let since = cache.last_event_id_for_path(mount_path);
        watcher.add_watch_path(mount.mount_point.clone(), since);
        known.push(mount.clone());
    }

    for old in &previous {
        if !current.contains(old) {
            let replaced = current
                .iter()
                .any(|mount| mount.mount_point == old.mount_point);
            if replaced {
                continue;
            }
            watcher.remove_watch_path(&old.mount_point);
            if !was_rescanned(&old.mount_point) {
                info!(
                    mount_point = %old.mount_point,
                    "挂载卷已卸载（未收到卸载事件），重扫挂载点"
                );
                pending_rescans.insert(PathBuf::from(&old.mount_point));
            }
        }
    }

    for path in pending_rescans {
        cache.rescan_path(&path);
    }
    cache.set_known_mounts(known);
    cache.set_known_roots(current_roots);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fake_volume(
        mount_point: &str,
        fs_type: &str,
        volume_uuid: Option<&str>,
        device: u64,
        is_local: bool,
    ) -> MountedVolume {
        MountedVolume {
            mount_point: PathBuf::from(mount_point),
            fs_type: fs_type.to_string(),
            volume_uuid: volume_uuid.map(str::to_string),
            device,
            is_local,
        }
    }

    fn snapshot(root: &str, ignores: &[&str]) -> SlotSnapshot {
        SlotSnapshot {
            root: PathBuf::from(root),
            ignore_paths: ignores
                .iter()
                .map(PathBuf::from)
                .collect::<Vec<_>>()
                .into_boxed_slice(),
            last_event_id: 7,
        }
    }

    #[test]
    fn collects_only_nested_local_unignored_volumes() {
        let snapshots = vec![snapshot("/Users/a", &["/Users/a/Caches"])];
        let volumes = vec![
            fake_volume("/Users/a", "apfs", Some("root-uuid"), 1, true),
            fake_volume("/Users/a/project", "apfs", Some("project-uuid"), 2, true),
            fake_volume("/Users/a/Caches/pip", "apfs", Some("pip-uuid"), 3, true),
            fake_volume("/Users/a/network", "nfs", Some("nfs-uuid"), 4, false),
            fake_volume("/Volumes/other", "apfs", Some("other-uuid"), 5, true),
        ];
        let records = collect_mount_records(&snapshots, &volumes);
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].root, "/Users/a");
        assert_eq!(records[0].mount_point, "/Users/a/project");
        assert_eq!(records[0].volume_uuid, "project-uuid");
    }

    #[test]
    fn falls_back_to_device_when_uuid_unavailable() {
        let snapshots = vec![snapshot("/Users/a", &[])];
        let volumes = vec![fake_volume("/Users/a/disk", "apfs", None, 4242, true)];
        let records = collect_mount_records(&snapshots, &volumes);
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].volume_uuid, "dev:4242");
    }

    #[test]
    fn mount_state_round_trips_next_to_db() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("cardinal.db");
        let state_path = mount_state_path(&db_path);
        assert_eq!(state_path, dir.path().join("cardinal.mounts.json"));
        let records = vec![MountRecord {
            root: "/Users/a".into(),
            mount_point: "/Users/a/project".into(),
            volume_uuid: "project-uuid".into(),
            fs_type: "apfs".into(),
        }];
        let roots = vec![RootVolumeRecord {
            root: "/Users/a".into(),
            volume_uuid: "root-uuid".into(),
        }];
        write_mount_state(&state_path, &records, &roots).unwrap();
        let state = read_mount_state(&state_path);
        assert_eq!(state.mounts, records);
        assert_eq!(state.roots, roots);
    }

    #[test]
    fn missing_or_corrupt_mount_state_is_ignored() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("cardinal.mounts.json");
        assert_eq!(read_mount_state(&path), MountStateSnapshot::default());
        fs::write(&path, b"not json").unwrap();
        assert_eq!(read_mount_state(&path), MountStateSnapshot::default());
    }

    fn cache_for_root(root: &Path) -> MultiCache {
        MultiCache::new(vec![crate::multi_cache::CacheSlot {
            root: root.to_path_buf(),
            cache: search_cache::SearchCache::walk_fs(root),
        }])
    }

    #[test]
    fn first_record_skips_full_root_rescan_when_root_is_not_a_mount_point() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        fs::write(root.join("before.txt"), b"x").unwrap();
        let mut cache = cache_for_root(&root);
        fs::write(root.join("after.txt"), b"x").unwrap();
        let db_path = dir.path().join("cardinal.db");

        reconcile_mounts_on_startup(&mut cache, &db_path);

        assert!(cache.contains_path(&root.join("before.txt")));
        assert!(!cache.contains_path(&root.join("after.txt")));
        assert_eq!(cache.known_roots().len(), 1);
        assert_eq!(cache.known_roots()[0].root, root.to_string_lossy());
    }

    #[test]
    fn changed_root_volume_identity_triggers_full_root_rescan() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        fs::write(root.join("before.txt"), b"x").unwrap();
        let mut cache = cache_for_root(&root);
        fs::write(root.join("after.txt"), b"x").unwrap();
        let db_path = dir.path().join("cardinal.db");
        let state_path = mount_state_path(&db_path);
        write_mount_state(
            &state_path,
            &[],
            &[RootVolumeRecord {
                root: root.to_string_lossy().into_owned(),
                volume_uuid: "old-volume".to_string(),
            }],
        )
        .unwrap();

        reconcile_mounts_on_startup(&mut cache, &db_path);

        assert!(cache.contains_path(&root.join("after.txt")));
        assert_ne!(cache.known_roots()[0].volume_uuid, "old-volume");
    }
}
