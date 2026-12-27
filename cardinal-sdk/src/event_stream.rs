use crate::{EventFlag, FsEvent};
use crossbeam_channel::{Receiver, Sender, bounded, unbounded};
use dispatch2::{DispatchQueue, DispatchQueueAttr, DispatchRetained};
use fswalk::IgnoreMatcher;
use libc::dev_t;
use objc2_core_foundation::{CFArray, CFString, CFTimeInterval};
use objc2_core_services::{
    ConstFSEventStreamRef, FSEventStreamContext, FSEventStreamCreate, FSEventStreamEventFlags,
    FSEventStreamEventId, FSEventStreamGetDeviceBeingWatched, FSEventStreamInvalidate,
    FSEventStreamRef, FSEventStreamRelease, FSEventStreamSetDispatchQueue, FSEventStreamStart,
    FSEventStreamStop, kFSEventStreamCreateFlagFileEvents, kFSEventStreamCreateFlagNoDefer,
    kFSEventStreamCreateFlagWatchRoot,
};
use std::{
    collections::HashMap,
    ffi::c_void,
    ops::{Deref, DerefMut},
    path::{Path, PathBuf},
    ptr::NonNull,
    slice,
    sync::{Arc, LazyLock, Mutex},
};

type EventsCallback = Box<dyn FnMut(Vec<FsEvent>) + Send>;

pub struct EventStream {
    stream: FSEventStreamRef,
}

unsafe impl Send for EventStream {}

impl Drop for EventStream {
    fn drop(&mut self) {
        unsafe {
            FSEventStreamRelease(self.stream);
        }
    }
}

impl EventStream {
    pub fn new(
        paths: &[&str],
        since_event_id: FSEventStreamEventId,
        latency: CFTimeInterval,
        callback: EventsCallback,
    ) -> Self {
        unsafe extern "C-unwind" fn drop_callback(info: *const c_void) {
            let _cb: Box<EventsCallback> = unsafe { Box::from_raw(info as _) };
        }

        unsafe extern "C-unwind" fn raw_callback(
            _stream: ConstFSEventStreamRef, // ConstFSEventStreamRef streamRef
            callback_info: *mut c_void,     // void *clientCallBackInfo
            num_events: usize,              // size_t numEvents
            event_paths: NonNull<c_void>,   // void *eventPaths
            event_flags: NonNull<FSEventStreamEventFlags>, // const FSEventStreamEventFlags eventFlags[]
            event_ids: NonNull<FSEventStreamEventId>,      // const FSEventStreamEventId eventIds[]
        ) {
            let event_paths = unsafe {
                slice::from_raw_parts(event_paths.as_ptr() as *const *const i8, num_events)
            };
            let event_flags = unsafe { slice::from_raw_parts(event_flags.as_ptr(), num_events) };
            let event_ids = unsafe { slice::from_raw_parts(event_ids.as_ptr(), num_events) };
            let events: Vec<_> = event_paths
                .iter()
                .zip(event_flags)
                .zip(event_ids)
                .map(|((&path, &flag), &id)| unsafe { FsEvent::from_raw(path, flag, id) })
                .collect();

            let callback = unsafe { (callback_info as *mut EventsCallback).as_mut() }.unwrap();
            callback(events);
        }

        let paths: Vec<_> = paths.iter().map(|&x| CFString::from_str(x)).collect();
        let paths = CFArray::from_retained_objects(&paths);
        let mut context = FSEventStreamContext {
            version: 0,
            info: Box::leak(Box::new(callback)) as *mut _ as *mut _,
            retain: None,
            release: Some(drop_callback),
            copyDescription: None,
        };

        let stream: FSEventStreamRef = unsafe {
            FSEventStreamCreate(
                None,
                Some(raw_callback),
                &mut context,
                paths.as_opaque(),
                since_event_id,
                latency,
                kFSEventStreamCreateFlagNoDefer
                    | kFSEventStreamCreateFlagFileEvents
                    | kFSEventStreamCreateFlagWatchRoot,
            )
        };
        Self { stream }
    }

    // Start the FSEventStream with a dispatch queue.
    pub fn spawn(self) -> Option<EventStreamWithQueue> {
        let queue = DispatchQueue::new("cardinal-sdk-queue", DispatchQueueAttr::SERIAL);
        unsafe { FSEventStreamSetDispatchQueue(self.stream, Some(&queue)) };
        let result = unsafe { FSEventStreamStart(self.stream) };
        if !result {
            unsafe { FSEventStreamStop(self.stream) };
            unsafe { FSEventStreamInvalidate(self.stream) };
            return None;
        }
        let stream = self.stream;
        Some(EventStreamWithQueue { stream, queue })
    }

    // Get device id being watched by this event stream.
    pub fn dev(&self) -> dev_t {
        unsafe { FSEventStreamGetDeviceBeingWatched(self.stream.cast_const()) }
    }
}

/// FSEventStream with dispatch queue.
///
/// Dropping this struct will stop the FSEventStream and release the dispatch queue.
pub struct EventStreamWithQueue {
    stream: FSEventStreamRef,
    #[allow(dead_code)]
    queue: DispatchRetained<DispatchQueue>,
}

impl Drop for EventStreamWithQueue {
    fn drop(&mut self) {
        unsafe {
            FSEventStreamStop(self.stream);
            FSEventStreamInvalidate(self.stream);
        }
    }
}

struct WatcherControl {
    sender: Sender<Vec<FsEvent>>,
    ignore_matcher: IgnoreMatcher,
    latency: CFTimeInterval,
    streams: Mutex<HashMap<PathBuf, Sender<()>>>,
    active: bool,
}

impl WatcherControl {
    /// 只把事件交给最深匹配的监听流，避免父目录流与子挂载卷流重复投递。
    /// HistoryDone 例外：每个流都会发送自己的 HistoryDone。
    fn should_forward(&self, own_path: &Path, event: &FsEvent) -> bool {
        if event.flag.contains(EventFlag::HistoryDone) {
            return true;
        }
        if self.ignore_matcher.is_ignored(&event.path) {
            return false;
        }
        let streams = match self.streams.lock() {
            Ok(streams) => streams,
            Err(poisoned) => poisoned.into_inner(),
        };
        streams
            .keys()
            .filter(|path| event.path.starts_with(path))
            .max_by_key(|path| path.as_os_str().len())
            .is_some_and(|owner| owner.as_path() == own_path)
    }

    fn start_stream(self: &Arc<Self>, path: PathBuf, since_event_id: u64) -> dev_t {
        if !self.active {
            return 0;
        }
        let (cancel_tx, cancel_rx) = bounded::<()>(1);
        {
            let mut streams = match self.streams.lock() {
                Ok(streams) => streams,
                Err(poisoned) => poisoned.into_inner(),
            };
            if streams.contains_key(&path) {
                return 0;
            }
            // 先登记路径再启动流：回调首次触发时就能完成最深路径判定。
            streams.insert(path.clone(), cancel_tx);
        }
        let path_string = path.to_string_lossy().into_owned();
        let callback_control = Arc::clone(self);
        let callback_path = path.clone();
        let stream = EventStream::new(
            &[&path_string],
            since_event_id,
            self.latency,
            Box::new(move |events| {
                let events: Vec<FsEvent> = events
                    .into_iter()
                    .filter(|event| callback_control.should_forward(&callback_path, event))
                    .collect();
                if !events.is_empty() {
                    let _ = callback_control.sender.send(events);
                }
            }),
        );
        let dev = stream.dev();
        let spawn_result = std::thread::Builder::new()
            .name("cardinal-sdk-event-watcher".to_string())
            .spawn(move || {
                let _stream_and_queue = stream.spawn().expect("failed to spawn event stream");
                let _ = cancel_rx.recv();
            });
        if let Err(error) = spawn_result {
            let mut streams = match self.streams.lock() {
                Ok(streams) => streams,
                Err(poisoned) => poisoned.into_inner(),
            };
            streams.remove(&path);
            panic!("failed to spawn event watcher thread: {error}");
        }
        dev
    }

    fn remove_stream(&self, path: &Path) -> bool {
        let mut streams = match self.streams.lock() {
            Ok(streams) => streams,
            Err(poisoned) => poisoned.into_inner(),
        };
        streams.remove(path).is_some()
    }
}

pub struct EventWatcher {
    receiver: Receiver<Vec<FsEvent>>,
    control: Arc<WatcherControl>,
}

impl Drop for EventWatcher {
    fn drop(&mut self) {
        let mut streams = match self.control.streams.lock() {
            Ok(streams) => streams,
            Err(poisoned) => poisoned.into_inner(),
        };
        // 丢弃各流的取消信号，事件线程会退出并释放 stream。
        streams.clear();
    }
}

impl Deref for EventWatcher {
    type Target = Receiver<Vec<FsEvent>>;

    fn deref(&self) -> &Self::Target {
        &self.receiver
    }
}

impl DerefMut for EventWatcher {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.receiver
    }
}

impl EventWatcher {
    pub fn noop() -> Self {
        #[allow(clippy::type_complexity)]
        static BLACK_HOLE1: LazyLock<(Sender<Vec<FsEvent>>, Receiver<Vec<FsEvent>>)> =
            LazyLock::new(unbounded);
        Self {
            receiver: BLACK_HOLE1.1.clone(),
            control: Arc::new(WatcherControl {
                sender: BLACK_HOLE1.0.clone(),
                ignore_matcher: IgnoreMatcher::new(&[]),
                latency: 0.0,
                streams: Mutex::new(HashMap::new()),
                active: false,
            }),
        }
    }

    pub fn spawn(
        path: String,
        since_event_id: FSEventStreamEventId,
        latency: f64,
        ignore_paths: Box<[PathBuf]>,
    ) -> (dev_t, EventWatcher) {
        let (sender, receiver) = unbounded();
        let control = Arc::new(WatcherControl {
            sender,
            ignore_matcher: IgnoreMatcher::new(&ignore_paths),
            latency,
            streams: Mutex::new(HashMap::new()),
            active: true,
        });
        let dev = control.start_stream(PathBuf::from(&path), since_event_id);
        (dev, EventWatcher { receiver, control })
    }

    /// 同时监听多个路径（通常是一个监控根和它下面的挂载卷）。
    /// 每个路径独立创建 EventStream，事件按最深匹配路径去重后合并到同一个接收端。
    pub fn spawn_streams(
        paths: &[(String, u64)],
        latency: f64,
        ignore_paths: Box<[PathBuf]>,
    ) -> EventWatcher {
        let (sender, receiver) = unbounded();
        let control = Arc::new(WatcherControl {
            sender,
            ignore_matcher: IgnoreMatcher::new(&ignore_paths),
            latency,
            streams: Mutex::new(HashMap::new()),
            active: true,
        });
        for (path, since_event_id) in paths {
            control.start_stream(PathBuf::from(path), *since_event_id);
        }
        EventWatcher { receiver, control }
    }

    /// 动态增加一个监听路径（例如运行中挂载了新卷）。
    /// 返回是否真的新增了流；已监听的路径不会重复创建。
    pub fn add_watch_path(&self, path: String, since_event_id: u64) -> bool {
        if !self.control.active {
            return false;
        }
        let path_buf = PathBuf::from(&path);
        {
            let streams = match self.control.streams.lock() {
                Ok(streams) => streams,
                Err(poisoned) => poisoned.into_inner(),
            };
            if streams.contains_key(&path_buf) {
                return false;
            }
        }
        self.control.start_stream(path_buf, since_event_id);
        true
    }

    /// 停止监听某个路径（例如运行中卸载了卷）。
    pub fn remove_watch_path(&self, path: &str) -> bool {
        self.control.remove_stream(Path::new(path))
    }
}

#[cfg(test)]
fn filter_ignored_events(events: Vec<FsEvent>, ignore_matcher: &IgnoreMatcher) -> Vec<FsEvent> {
    events
        .into_iter()
        .filter(|event| {
            event.flag.contains(EventFlag::HistoryDone) || !ignore_matcher.is_ignored(&event.path)
        })
        .collect()
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;
    use crate::{EventFlag, utils::current_event_id};
    use crossbeam_channel::RecvTimeoutError;
    use std::{
        path::PathBuf,
        time::{Duration, Instant},
    };
    use tempfile::tempdir;

    #[test]
    fn noop_event_watcher_recv_timeout_never_disconnects() {
        let watcher = EventWatcher::noop();
        let result = watcher.recv_timeout(Duration::from_millis(50));
        assert!(
            matches!(result, Err(RecvTimeoutError::Timeout)),
            "noop watcher should block waiting for events instead of disconnecting"
        );
    }

    /// Before the LazyLock fix each `noop()` call created a fresh channel pair
    /// and immediately dropped its sender, causing `Disconnected` on the very
    /// first `recv_timeout`. This test locks in the correct shared-channel behaviour:
    /// multiple concurrent noop watchers must all time out, never disconnect.
    #[test]
    fn multiple_noop_watchers_all_timeout_not_disconnected() {
        let watchers: Vec<_> = (0..4).map(|_| EventWatcher::noop()).collect();
        for (i, w) in watchers.iter().enumerate() {
            let result = w.recv_timeout(Duration::from_millis(30));
            assert!(
                matches!(result, Err(RecvTimeoutError::Timeout)),
                "noop watcher #{i} disconnected — shared BLACK_HOLE channel not working"
            );
        }
        // Dropping them should not affect the shared channel used by others.
        drop(watchers);
        let late = EventWatcher::noop();
        let result = late.recv_timeout(Duration::from_millis(30));
        assert!(
            matches!(result, Err(RecvTimeoutError::Timeout)),
            "noop watcher created after previous ones dropped must still timeout"
        );
    }

    #[test]
    fn event_watcher_on_non_existent_path() {
        let (_dev, watcher) = EventWatcher::spawn(
            "/e mm".to_string(),
            current_event_id(),
            0.05,
            Vec::new().into_boxed_slice(),
        );
        let initial_events = watcher.recv().unwrap();
        assert!(initial_events.len() == 1);
        assert!(initial_events[0].flag.contains(EventFlag::HistoryDone));

        let deadline = Instant::now() + Duration::from_secs(2);
        let mut received_any = false;
        while Instant::now() < deadline {
            match watcher.recv_timeout(Duration::from_millis(200)) {
                Ok(_batch) => {
                    received_any = true;
                    break;
                }
                Err(RecvTimeoutError::Timeout) => continue,
                Err(RecvTimeoutError::Disconnected) => break,
            }
        }

        drop(watcher);
        assert!(
            !received_any,
            "event watcher on non-existent path should not deliver events"
        );
    }

    #[test]
    fn drop_then_respawn_event_watcher_delivers_events() {
        let temp_dir = tempdir().expect("failed to create tempdir");
        let watched_root = temp_dir.path().to_path_buf();
        // canonicalize /var -> /private/var
        let watched_root = watched_root.canonicalize().expect("failed to canonicalize");
        let watch_path = watched_root
            .to_str()
            .expect("tempdir path should be utf8")
            .to_string();

        let (_, initial_watcher) = EventWatcher::spawn(
            watch_path.clone(),
            current_event_id(),
            0.05,
            Vec::new().into_boxed_slice(),
        );
        drop(initial_watcher);

        // Give the background thread a moment to observe the drop.
        std::thread::sleep(Duration::from_millis(500));

        let (_, respawned_watcher) = EventWatcher::spawn(
            watch_path,
            current_event_id(),
            0.05,
            Vec::new().into_boxed_slice(),
        );

        // Allow the stream to start before triggering filesystem activity.
        std::thread::sleep(Duration::from_millis(500));

        let created_file = watched_root.join("respawn_event.txt");
        std::fs::write(&created_file, "cardinal").expect("failed to write test file");

        let deadline = Instant::now() + Duration::from_secs(5);
        let mut observed_change = false;
        while Instant::now() < deadline {
            match respawned_watcher.recv_timeout(Duration::from_millis(200)) {
                Ok(batch) => {
                    if batch
                        .iter()
                        .any(|event| event.path.starts_with(&created_file))
                    {
                        observed_change = true;
                        break;
                    }
                }
                Err(RecvTimeoutError::Timeout) => continue,
                Err(RecvTimeoutError::Disconnected) => break,
            }
        }

        drop(respawned_watcher);
        assert!(
            observed_change,
            "respawned watcher failed to deliver file change event"
        );
    }

    #[test]
    fn dynamically_added_watch_path_delivers_events() {
        let temp_dir = tempdir().expect("failed to create tempdir");
        let root = temp_dir.path().canonicalize().expect("canonicalize");
        let dir_a = root.join("a");
        let dir_b = root.join("b");
        std::fs::create_dir_all(&dir_a).unwrap();
        std::fs::create_dir_all(&dir_b).unwrap();

        let (_dev, watcher) = EventWatcher::spawn(
            dir_a.to_str().unwrap().to_string(),
            current_event_id(),
            0.05,
            Vec::new().into_boxed_slice(),
        );
        let dir_b_string = dir_b.to_str().unwrap().to_string();
        assert!(watcher.add_watch_path(dir_b_string.clone(), current_event_id()));
        assert!(
            !watcher.add_watch_path(dir_b_string.clone(), current_event_id()),
            "same path must not create duplicate stream"
        );
        std::thread::sleep(Duration::from_millis(500));

        let file_a = dir_a.join("a.txt");
        let file_b = dir_b.join("b.txt");
        std::fs::write(&file_a, "a").unwrap();
        std::fs::write(&file_b, "b").unwrap();

        let deadline = Instant::now() + Duration::from_secs(5);
        let (mut saw_a, mut saw_b) = (false, false);
        while Instant::now() < deadline && !(saw_a && saw_b) {
            match watcher.recv_timeout(Duration::from_millis(200)) {
                Ok(batch) => {
                    for event in batch {
                        if event.path == file_a {
                            saw_a = true;
                        }
                        if event.path == file_b {
                            saw_b = true;
                        }
                    }
                }
                Err(RecvTimeoutError::Timeout) => continue,
                Err(RecvTimeoutError::Disconnected) => break,
            }
        }
        assert!(saw_a, "first watched path should deliver events");
        assert!(saw_b, "dynamically added path should deliver events");
    }

    #[test]
    fn filter_ignored_events_drops_ignored_paths_but_keeps_history_done() {
        let ignored = IgnoreMatcher::new(&[PathBuf::from("/root/ignored")]);
        let events = vec![
            FsEvent {
                path: PathBuf::from("/root/ignored/file.txt"),
                flag: EventFlag::ItemCreated,
                id: 1,
            },
            FsEvent {
                path: PathBuf::from("/root/visible/file.txt"),
                flag: EventFlag::ItemCreated,
                id: 2,
            },
            FsEvent {
                path: PathBuf::from("/root"),
                flag: EventFlag::HistoryDone,
                id: 3,
            },
        ];

        let filtered = filter_ignored_events(events, &ignored);

        assert_eq!(
            filtered.len(),
            2,
            "ignored subtree events should be dropped"
        );
        assert!(
            filtered
                .iter()
                .all(|event| &event.path != "/root/ignored/file.txt"),
            "ignored event must not be forwarded to the main loop"
        );
        assert!(
            filtered
                .iter()
                .any(|event| event.flag.contains(EventFlag::HistoryDone)),
            "HistoryDone must still be delivered"
        );
    }

    #[test]
    fn filter_ignored_events_supports_glob_patterns() {
        let ignored = IgnoreMatcher::new(&[PathBuf::from("**/node_modules")]);
        let events = vec![
            FsEvent {
                path: PathBuf::from("/root/project/node_modules/pkg/index.js"),
                flag: EventFlag::ItemCreated,
                id: 1,
            },
            FsEvent {
                path: PathBuf::from("/root/project/src/index.js"),
                flag: EventFlag::ItemCreated,
                id: 2,
            },
        ];

        let filtered = filter_ignored_events(events, &ignored);
        assert_eq!(filtered.len(), 1);
        assert_eq!(
            filtered[0].path,
            PathBuf::from("/root/project/src/index.js")
        );
    }
}
