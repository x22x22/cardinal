use crate::commands::SearchState;
use std::sync::atomic::{AtomicBool, Ordering};
use tauri::{ActivationPolicy, AppHandle, Emitter, Manager, Runtime, WebviewWindow};
use tracing::{error, info, warn};

/// 「最小化时隐藏 Dock 图标」开关，由前端偏好同步过来。
///
/// 置为 true 时，窗口隐藏期间把激活策略切成 `Accessory`（Dock 里没有图标、
/// 也不出现在 Cmd+Tab）；窗口重新显示时切回 `Regular`。
/// 默认 false，保持与既有行为一致。
pub static HIDE_DOCK_ICON_WHEN_MINIMIZED: AtomicBool = AtomicBool::new(false);

/// 窗口是否由本进程主动隐藏过。
///
/// 刻意不用 `is_visible()` 判断：应用刚启动时窗口往往还没显示出来，
/// 用可见性会把「常规启动」误判成「已最小化」，于是 Dock 图标直接消失。
/// 这里只记录 hide_window / activate_window 造成的真实状态变更。
static WINDOW_HIDDEN: AtomicBool = AtomicBool::new(false);

/// 供其它模块查询窗口是否处于「已隐藏」状态。
pub fn is_window_hidden() -> bool {
    WINDOW_HIDDEN.load(Ordering::Relaxed)
}

pub fn should_hide_dock_icon(window_hidden: bool) -> bool {
    HIDE_DOCK_ICON_WHEN_MINIMIZED.load(Ordering::Relaxed) && window_hidden
}

/// 按「开关 + 窗口是否已隐藏」计算并应用激活策略。
///
/// 统一走这里，避免各处硬编码 `Regular` 把隐藏 Dock 的设置覆盖掉。
pub fn apply_activation_policy<R: Runtime>(app: &AppHandle<R>, window_hidden: bool) {
    let policy = if should_hide_dock_icon(window_hidden) {
        ActivationPolicy::Accessory
    } else {
        ActivationPolicy::Regular
    };
    let handle = app.clone();
    if let Err(err) = app.run_on_main_thread(move || {
        if let Err(e) = handle.set_activation_policy(policy) {
            error!(?e, "Failed to set activation policy");
        }
    }) {
        error!(?err, "Failed to dispatch activation policy update");
    }
}

/// 前端偏好变化时调用：更新开关并按「已隐藏」标记重算一次策略。
pub fn set_hide_dock_icon_when_minimized<R: Runtime>(app: &AppHandle<R>, enabled: bool) {
    HIDE_DOCK_ICON_WHEN_MINIMIZED.store(enabled, Ordering::Relaxed);
    apply_activation_policy(app, WINDOW_HIDDEN.load(Ordering::Relaxed));
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowToggle {
    Hidden,
    Shown,
    Failed,
}

/// 强制把本进程变成前台 app。
///
/// winit 的 `focus_window` 只做 `makeKeyAndOrderFront`，不会调用
/// `NSApp.activate`，所以从托盘/全局快捷键唤起窗口后，系统菜单命令
/// （最典型的就是 `Cmd+W` 的 `performClose:`）仍然发给上一个前台 app，
/// 表现就是「关掉的是身后的窗口」。这里在主线程上显式激活。
#[cfg(target_os = "macos")]
fn activate_app_on_main_thread() {
    use objc2::MainThreadMarker;
    use objc2_app_kit::NSApplication;

    let Some(mtm) = MainThreadMarker::new() else {
        warn!("激活 app 失败：不在主线程");
        return;
    };
    let app = NSApplication::sharedApplication(mtm);
    #[allow(deprecated)]
    app.activateIgnoringOtherApps(true);
}

pub fn activate_window<R: Runtime>(window: &WebviewWindow<R>) {
    if let Ok(true) = window.is_minimized()
        && let Err(err) = window.unminimize()
    {
        error!(?err, "Failed to unminimize window");
    }

    if let Ok(false) = window.is_visible()
        && let Err(err) = window.show()
    {
        error!(?err, "Failed to show window");
    }

    if let Err(err) = window.set_focus() {
        error!(?err, "Failed to focus window");
    }

    // 先恢复 Dock 图标策略，再做 app 激活：Accessory 状态下 `NSApp.activate`
    // 不会让本进程成为前台 app，顺序反了会激活失败。
    WINDOW_HIDDEN.store(false, Ordering::Relaxed);
    apply_activation_policy(&window.app_handle().clone(), false);

    #[cfg(target_os = "macos")]
    if let Err(err) = window
        .app_handle()
        .run_on_main_thread(activate_app_on_main_thread)
    {
        error!(?err, "Failed to schedule app activation");
    }
}

pub fn hide_window<R: Runtime>(window: &WebviewWindow<R>) -> bool {
    if let Err(err) = window.hide() {
        error!(?err, "Failed to hide window");
        return false;
    }
    WINDOW_HIDDEN.store(true, Ordering::Relaxed);
    apply_activation_policy(&window.app_handle().clone(), true);
    true
}

pub fn trigger_quick_launch<R: Runtime>(window: &WebviewWindow<R>) {
    activate_window(window);

    if let Err(err) = window.emit("quick_launch", ()) {
        error!(?err, "Failed to emit quick launch event");
    }
}

pub fn toggle_window<R: Runtime>(window: &WebviewWindow<R>) -> WindowToggle {
    let is_visible = window.is_visible().unwrap_or(true);
    let is_minimized = window.is_minimized().unwrap_or(false);
    let is_focused = window.is_focused().unwrap_or(false);

    if is_visible && !is_minimized && is_focused {
        if hide_window(window) {
            WindowToggle::Hidden
        } else {
            WindowToggle::Failed
        }
    } else {
        trigger_quick_launch(window);
        WindowToggle::Shown
    }
}

pub fn is_main_window_foreground(app_handle: &AppHandle) -> bool {
    let Some(window) = app_handle.get_webview_window("main") else {
        return false;
    };

    let visible = window.is_visible().unwrap_or(false);
    let focused = window.is_focused().unwrap_or(false);
    let minimized = window.is_minimized().unwrap_or(false);

    visible && focused && !minimized
}

pub fn activate_main_window_impl(app: &AppHandle) {
    if let Some(window) = app.get_webview_window("main") {
        activate_window(&window);
        info!("Main window activated via command");
        if let Some(state) = app.try_state::<SearchState>() {
            let _ = state.update_window_state_tx.try_send(());
        }
    } else {
        warn!("Activate requested but main window is unavailable");
    }
}

pub fn hide_main_window_impl(app: &AppHandle) {
    if let Some(window) = app.get_webview_window("main") {
        hide_window(&window);
        info!("Main window hidden via command");
        if let Some(state) = app.try_state::<SearchState>() {
            let _ = state.update_window_state_tx.try_send(());
        }
    }
}

pub fn toggle_main_window_impl(app: &AppHandle) {
    if let Some(window) = app.get_webview_window("main") {
        if matches!(toggle_window(&window), WindowToggle::Hidden) {
            info!("Main window hidden via command");
        } else {
            info!("Main window shown via command");
        }
        if let Some(state) = app.try_state::<SearchState>() {
            let _ = state.update_window_state_tx.try_send(());
        }
    } else {
        warn!("Toggle requested but main window is unavailable");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 该开关是进程级全局状态，这里用单个用例覆盖全部组合并复原默认值，
    /// 避免与其它用例交叉污染。
    #[test]
    fn should_hide_dock_icon_only_when_enabled_and_window_hidden() {
        HIDE_DOCK_ICON_WHEN_MINIMIZED.store(false, Ordering::Relaxed);
        // 开关关闭：无论窗口是否隐藏都保留 Dock 图标。
        assert!(!should_hide_dock_icon(false));
        assert!(!should_hide_dock_icon(true));

        HIDE_DOCK_ICON_WHEN_MINIMIZED.store(true, Ordering::Relaxed);
        // 开关开启但窗口未隐藏 -> 仍保留 Dock 图标。
        assert!(!should_hide_dock_icon(false));
        // 开关开启且窗口已隐藏 -> 隐藏 Dock 图标。
        assert!(should_hide_dock_icon(true));

        HIDE_DOCK_ICON_WHEN_MINIMIZED.store(false, Ordering::Relaxed);
        assert!(!should_hide_dock_icon(true));
    }

    /// 回归：应用启动时窗口尚未显示，不能被当成「已最小化」。
    #[test]
    fn fresh_start_keeps_dock_icon_even_when_preference_enabled() {
        WINDOW_HIDDEN.store(false, Ordering::Relaxed);
        HIDE_DOCK_ICON_WHEN_MINIMIZED.store(true, Ordering::Relaxed);

        assert!(!is_window_hidden());
        assert!(!should_hide_dock_icon(is_window_hidden()));

        HIDE_DOCK_ICON_WHEN_MINIMIZED.store(false, Ordering::Relaxed);
    }
}
