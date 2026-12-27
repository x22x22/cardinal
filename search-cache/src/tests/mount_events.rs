use super::prelude::*;
use cardinal_sdk::{EventFlag, FsEvent};

fn event(path: PathBuf, flag: EventFlag) -> FsEvent {
    FsEvent { path, flag, id: 1 }
}

#[test]
fn mount_event_rescans_whole_volume_without_incremental_budget() {
    let tmp = TempDir::new("mount_full_rescan").unwrap();
    let root = tmp.path();
    let mount = root.join("mnt");
    fs::create_dir(&mount).unwrap();
    fs::write(mount.join("before.txt"), b"x").unwrap();
    let mut cache = SearchCache::walk_fs(root);
    assert!(
        cache
            .node_index_for_path(&mount.join("before.txt"))
            .is_some()
    );

    // 模拟卷挂载：卷里已有超过增量预算（4096）的条目，但不会产生逐文件事件。
    for i in 0..4200 {
        fs::write(mount.join(format!("file_{i:05}.txt")), b"x").unwrap();
    }
    let last = mount.join("file_04199.txt");
    assert!(cache.node_index_for_path(&last).is_none());

    cache
        .handle_fs_events(vec![event(mount.clone(), EventFlag::Mount)])
        .unwrap();

    assert!(cache.node_index_for_path(&last).is_some());
    let last_index = cache.node_index_for_path(&last).unwrap();
    let expanded = cache.expand_file_nodes(&[last_index]);
    assert!(
        expanded[0].metadata.is_some(),
        "完整重扫后的文件元数据应能在展开结果时按需补抓"
    );
    let mount_idx = cache.node_index_for_path(&mount).expect("mount node");
    let descendants = cache
        .all_subnodes(mount_idx, CancellationToken::noop())
        .expect("all subnodes");
    assert!(
        descendants.len() > 4200,
        "挂载事件应完整索引超过 4096 个条目，实际 {}",
        descendants.len()
    );
}

#[test]
fn unmount_event_replaces_mounted_subtree_with_underlying_directory() {
    let tmp = TempDir::new("mount_unmount").unwrap();
    let root = tmp.path();
    let mount = root.join("mnt");
    fs::create_dir(&mount).unwrap();
    fs::write(mount.join("underlying.txt"), b"x").unwrap();
    let mut cache = SearchCache::walk_fs(root);

    // 模拟挂载：挂载点目录内容变为卷里的内容。
    fs::remove_file(mount.join("underlying.txt")).unwrap();
    fs::write(mount.join("mounted.txt"), b"x").unwrap();
    cache
        .handle_fs_events(vec![event(mount.clone(), EventFlag::Mount)])
        .unwrap();
    assert!(
        cache
            .node_index_for_path(&mount.join("mounted.txt"))
            .is_some()
    );
    assert!(
        cache
            .node_index_for_path(&mount.join("underlying.txt"))
            .is_none()
    );

    // 模拟卸载：卷里的文件消失，挂载点恢复为下层目录内容。
    fs::remove_file(mount.join("mounted.txt")).unwrap();
    fs::write(mount.join("underlying.txt"), b"x").unwrap();
    cache
        .handle_fs_events(vec![event(mount.clone(), EventFlag::Unmount)])
        .unwrap();
    assert!(
        cache
            .node_index_for_path(&mount.join("underlying.txt"))
            .is_some()
    );
    assert!(
        cache
            .node_index_for_path(&mount.join("mounted.txt"))
            .is_none()
    );
}

#[test]
fn mount_event_on_watch_root_triggers_full_rescan_instead_of_rescan_error() {
    let tmp = TempDir::new("mount_root").unwrap();
    let root = tmp.path().to_path_buf();
    let mut cache = SearchCache::walk_fs(&root);
    fs::write(root.join("added_before_mount_event.txt"), b"x").unwrap();
    assert!(
        cache
            .node_index_for_path(&root.join("added_before_mount_event.txt"))
            .is_none()
    );

    let result = cache.handle_fs_events(vec![event(root.clone(), EventFlag::Mount)]);
    assert!(result.is_ok(), "根路径的 Mount 事件不应被当成 ReScan 错误");
    assert!(
        cache
            .node_index_for_path(&root.join("added_before_mount_event.txt"))
            .is_some()
    );
}

#[test]
fn unmount_event_removes_node_when_mount_point_disappears() {
    let tmp = TempDir::new("mount_removed").unwrap();
    let root = tmp.path();
    let mount = root.join("mnt");
    fs::create_dir(&mount).unwrap();
    fs::write(mount.join("a.txt"), b"x").unwrap();
    let mut cache = SearchCache::walk_fs(root);
    assert!(cache.node_index_for_path(&mount).is_some());

    fs::remove_dir_all(&mount).unwrap();
    cache
        .handle_fs_events(vec![event(mount.clone(), EventFlag::Unmount)])
        .unwrap();
    assert!(cache.node_index_for_path(&mount).is_none());
}

#[test]
fn path_search_matches_directory_brought_in_by_mount_event() {
    let tmp = TempDir::new("mount_path_search").unwrap();
    let root = tmp.path();
    let mount = root.join("mnt");
    fs::create_dir(&mount).unwrap();
    let mut cache = SearchCache::walk_fs(root);

    // 挂载卷里原来就有 official 目录，但挂载前索引里没有它。
    let official = mount.join("official");
    fs::create_dir(&official).unwrap();
    fs::write(official.join("readme.txt"), b"x").unwrap();
    assert!(cache.node_index_for_path(&official).is_none());

    cache
        .handle_fs_events(vec![event(mount.clone(), EventFlag::Mount)])
        .unwrap();

    let query = format!("{}/", official.display());
    let hits = cache.search(&query).unwrap();
    let paths: Vec<_> = hits
        .iter()
        .filter_map(|index| cache.node_path(*index))
        .collect();
    assert!(
        paths.iter().any(|path| path == &official),
        "挂载后按绝对路径应能命中 official 目录，实际 {paths:?}"
    );
}
