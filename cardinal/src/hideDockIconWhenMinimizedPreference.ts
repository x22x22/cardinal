const HIDE_DOCK_ICON_WHEN_MINIMIZED_STORAGE_KEY = 'cardinal.hideDockIconWhenMinimized';

export const DEFAULT_HIDE_DOCK_ICON_WHEN_MINIMIZED = false;

export const getStoredHideDockIconWhenMinimized = (): boolean => {
  if (typeof window === 'undefined') {
    return DEFAULT_HIDE_DOCK_ICON_WHEN_MINIMIZED;
  }

  try {
    const stored = window.localStorage.getItem(HIDE_DOCK_ICON_WHEN_MINIMIZED_STORAGE_KEY);
    if (stored === 'true') {
      return true;
    }
    if (stored === 'false') {
      return false;
    }
    return DEFAULT_HIDE_DOCK_ICON_WHEN_MINIMIZED;
  } catch {
    // Ignore storage failures and fall back to the default.
    return DEFAULT_HIDE_DOCK_ICON_WHEN_MINIMIZED;
  }
};

export const persistHideDockIconWhenMinimized = (enabled: boolean): void => {
  try {
    if (enabled === DEFAULT_HIDE_DOCK_ICON_WHEN_MINIMIZED) {
      window.localStorage.removeItem(HIDE_DOCK_ICON_WHEN_MINIMIZED_STORAGE_KEY);
    } else {
      window.localStorage.setItem(HIDE_DOCK_ICON_WHEN_MINIMIZED_STORAGE_KEY, String(enabled));
    }
  } catch {
    // Ignore storage failures.
  }
};
