import { afterEach, beforeEach, describe, expect, it } from 'vitest';
import {
  DEFAULT_HIDE_DOCK_ICON_WHEN_MINIMIZED,
  getStoredHideDockIconWhenMinimized,
  persistHideDockIconWhenMinimized,
} from '../hideDockIconWhenMinimizedPreference';

const STORAGE_KEY = 'cardinal.hideDockIconWhenMinimized';

describe('hideDockIconWhenMinimizedPreference', () => {
  beforeEach(() => {
    window.localStorage.clear();
  });

  afterEach(() => {
    window.localStorage.clear();
  });

  it('defaults to off so existing behaviour is unchanged', () => {
    expect(DEFAULT_HIDE_DOCK_ICON_WHEN_MINIMIZED).toBe(false);
    expect(getStoredHideDockIconWhenMinimized()).toBe(false);
  });

  it('round-trips the enabled state', () => {
    persistHideDockIconWhenMinimized(true);
    expect(window.localStorage.getItem(STORAGE_KEY)).toBe('true');
    expect(getStoredHideDockIconWhenMinimized()).toBe(true);
  });

  it('removes the key when storing the default value', () => {
    persistHideDockIconWhenMinimized(true);
    expect(window.localStorage.getItem(STORAGE_KEY)).toBe('true');

    persistHideDockIconWhenMinimized(false);
    expect(window.localStorage.getItem(STORAGE_KEY)).toBeNull();
    expect(getStoredHideDockIconWhenMinimized()).toBe(false);
  });

  it('falls back to the default for unrecognised stored values', () => {
    window.localStorage.setItem(STORAGE_KEY, 'maybe');
    expect(getStoredHideDockIconWhenMinimized()).toBe(false);
  });
});
