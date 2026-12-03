import { act, renderHook, waitFor } from '@testing-library/react';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { invoke } from '@tauri-apps/api/core';
import { subscribeQuickLookKeydown } from '../../runtime/tauriEventRuntime';
import { activateResultPath } from '../../utils/openResultPath';
import { useAppHotkeys } from '../useAppHotkeys';

vi.mock('@tauri-apps/api/core', () => ({
  invoke: vi.fn(),
}));

vi.mock('../../runtime/tauriEventRuntime', () => ({
  subscribeQuickLookKeydown: vi.fn(),
}));

vi.mock('../../utils/openResultPath', () => ({
  activateResultPath: vi.fn(),
}));

const mockedSubscribeQuickLookKeydown = vi.mocked(subscribeQuickLookKeydown);
const mockedInvoke = vi.mocked(invoke);
const mockedActivateResultPath = vi.mocked(activateResultPath);

type HookProps = {
  activeTab: 'files' | 'events';
  selectedPaths: string[];
  selectedIndicesRef: { current: number[] };
  focusSearchInput: () => void;
  navigateSelection: (delta: 1 | -1, options?: { extend?: boolean }) => void;
  triggerQuickLook: () => void;
  resultOpenShortcut: string;
};

describe('useAppHotkeys', () => {
  const quickLookUnlisten = vi.fn();
  const focusSearchInput = vi.fn();
  const navigateSelection = vi.fn();
  const triggerQuickLook = vi.fn();

  let quickLookListener: ((payload: any) => void) | null;

  const renderHotkeys = (overrides: Partial<HookProps> = {}) =>
    renderHook((props: HookProps) => useAppHotkeys(props), {
      initialProps: {
        activeTab: 'files',
        selectedPaths: ['/tmp/a', '/tmp/b'],
        selectedIndicesRef: { current: [0] },
        focusSearchInput,
        navigateSelection,
        triggerQuickLook,
        resultOpenShortcut: 'Command+O',
        ...overrides,
      },
    });

  beforeEach(() => {
    vi.clearAllMocks();
    quickLookListener = null;
    mockedInvoke.mockResolvedValue(undefined);

    mockedSubscribeQuickLookKeydown.mockImplementation((listener) => {
      quickLookListener = listener;
      return quickLookUnlisten;
    });
  });

  it('handles Meta+F, Meta+R, Meta+O, and Meta+C shortcuts on files tab', async () => {
    renderHotkeys();

    const findEvent = new KeyboardEvent('keydown', {
      key: 'f',
      metaKey: true,
      cancelable: true,
    });
    act(() => {
      window.dispatchEvent(findEvent);
    });
    expect(focusSearchInput).toHaveBeenCalledTimes(1);
    expect(findEvent.defaultPrevented).toBe(true);

    const openEvent = new KeyboardEvent('keydown', {
      key: 'o',
      code: 'KeyO',
      metaKey: true,
      cancelable: true,
    });
    act(() => {
      window.dispatchEvent(openEvent);
    });
    expect(mockedActivateResultPath).toHaveBeenCalledWith('/tmp/a');
    expect(mockedActivateResultPath).toHaveBeenCalledWith('/tmp/b');

    const revealEvent = new KeyboardEvent('keydown', {
      key: 'r',
      metaKey: true,
      cancelable: true,
    });
    act(() => {
      window.dispatchEvent(revealEvent);
    });
    expect(mockedInvoke).toHaveBeenCalledWith('open_in_finder', { path: '/tmp/a' });
    expect(mockedInvoke).toHaveBeenCalledWith('open_in_finder', { path: '/tmp/b' });

    const copyEvent = new KeyboardEvent('keydown', {
      key: 'c',
      metaKey: true,
      cancelable: true,
    });
    act(() => {
      window.dispatchEvent(copyEvent);
    });
    expect(mockedInvoke).toHaveBeenCalledWith('copy_files_to_clipboard', {
      paths: ['/tmp/a', '/tmp/b'],
    });
  });

  it('copies only the path text on Command+Shift+C', () => {
    renderHotkeys();

    const pathCopyEvent = new KeyboardEvent('keydown', {
      key: 'c',
      metaKey: true,
      shiftKey: true,
      cancelable: true,
    });

    act(() => {
      window.dispatchEvent(pathCopyEvent);
    });

    expect(mockedInvoke).toHaveBeenCalledWith('copy_paths_to_clipboard', {
      paths: ['/tmp/a', '/tmp/b'],
    });
    // 关键：Shift 组合不应再触发「复制文件」。
    expect(mockedInvoke).not.toHaveBeenCalledWith('copy_files_to_clipboard', {
      paths: ['/tmp/a', '/tmp/b'],
    });
    expect(pathCopyEvent.defaultPrevented).toBe(true);
  });

  it('does not override native copy shortcuts inside editable fields', () => {
    renderHotkeys();

    const input = document.createElement('input');
    document.body.appendChild(input);

    const copyEvent = new KeyboardEvent('keydown', {
      key: 'c',
      metaKey: true,
      cancelable: true,
      bubbles: true,
    });

    act(() => {
      input.dispatchEvent(copyEvent);
    });

    expect(mockedInvoke).not.toHaveBeenCalledWith('copy_files_to_clipboard', {
      paths: ['/tmp/a', '/tmp/b'],
    });
    expect(copyEvent.defaultPrevented).toBe(false);

    input.remove();
  });

  it('still routes Meta+F to the app search input from editable fields', () => {
    renderHotkeys();

    const input = document.createElement('input');
    document.body.appendChild(input);

    const findEvent = new KeyboardEvent('keydown', {
      key: 'f',
      metaKey: true,
      cancelable: true,
      bubbles: true,
    });

    act(() => {
      input.dispatchEvent(findEvent);
    });

    expect(focusSearchInput).toHaveBeenCalledTimes(1);
    expect(findEvent.defaultPrevented).toBe(true);

    input.remove();
  });

  it('handles space and arrow navigation on files tab', () => {
    renderHotkeys();

    const spaceEvent = new KeyboardEvent('keydown', {
      key: ' ',
      code: 'Space',
      cancelable: true,
    });
    act(() => {
      window.dispatchEvent(spaceEvent);
    });
    expect(triggerQuickLook).toHaveBeenCalledTimes(1);
    expect(spaceEvent.defaultPrevented).toBe(true);

    const downEvent = new KeyboardEvent('keydown', {
      key: 'ArrowDown',
      shiftKey: true,
      cancelable: true,
    });
    act(() => {
      window.dispatchEvent(downEvent);
    });
    expect(navigateSelection).toHaveBeenCalledWith(1, { extend: true });

    const upEvent = new KeyboardEvent('keydown', {
      key: 'ArrowUp',
      cancelable: true,
    });
    act(() => {
      window.dispatchEvent(upEvent);
    });
    expect(navigateSelection).toHaveBeenCalledWith(-1, { extend: false });
  });

  it('handles Quick Look runtime keydown events and cleanup', async () => {
    const { rerender, unmount } = renderHotkeys();

    await waitFor(() => {
      expect(quickLookListener).not.toBeNull();
    });

    act(() => {
      quickLookListener?.({
        keyCode: 125,
        modifiers: {
          shift: true,
          control: false,
          option: false,
          command: false,
        },
      });
    });
    expect(navigateSelection).toHaveBeenCalledWith(1, { extend: true });

    rerender({
      activeTab: 'events',
      selectedPaths: ['/tmp/a', '/tmp/b'],
      selectedIndicesRef: { current: [0] },
      focusSearchInput,
      navigateSelection,
      triggerQuickLook,
      resultOpenShortcut: 'Command+O',
    });

    navigateSelection.mockClear();
    act(() => {
      quickLookListener?.({
        keyCode: 126,
        modifiers: {
          shift: false,
          control: false,
          option: false,
          command: false,
        },
      });
    });
    expect(navigateSelection).not.toHaveBeenCalled();

    unmount();
    expect(quickLookUnlisten).toHaveBeenCalled();
  });

  it('opens selected results with a configured Enter shortcut', () => {
    renderHotkeys({ resultOpenShortcut: 'Enter' });

    const enterEvent = new KeyboardEvent('keydown', {
      key: 'Enter',
      code: 'Enter',
      cancelable: true,
    });

    act(() => {
      window.dispatchEvent(enterEvent);
    });

    expect(enterEvent.defaultPrevented).toBe(true);
    expect(mockedActivateResultPath).toHaveBeenCalledWith('/tmp/a');
    expect(mockedActivateResultPath).toHaveBeenCalledWith('/tmp/b');
  });
});
