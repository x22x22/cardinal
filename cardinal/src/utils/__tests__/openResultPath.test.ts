import { beforeEach, describe, expect, it, vi } from 'vitest';
import { invoke } from '@tauri-apps/api/core';
import { activateResultPath, openResultPath } from '../openResultPath';

vi.mock('@tauri-apps/api/core', () => ({
  invoke: vi.fn(),
}));

const mockedInvoke = vi.mocked(invoke);

describe('openResultPath', () => {
  beforeEach(() => {
    mockedInvoke.mockClear();
    mockedInvoke.mockResolvedValue(undefined);
  });

  it('opens the path through the open_path command', () => {
    openResultPath('/tmp/a');
    expect(mockedInvoke).toHaveBeenCalledWith('open_path', { path: '/tmp/a' });
  });

  it('ignores empty input', () => {
    openResultPath('');
    openResultPath(null);
    openResultPath(undefined);
    expect(mockedInvoke).not.toHaveBeenCalled();
  });
});

describe('activateResultPath', () => {
  beforeEach(() => {
    mockedInvoke.mockClear();
    mockedInvoke.mockResolvedValue(undefined);
  });

  it('activates through open_or_reveal_path so directories reveal in Finder', () => {
    activateResultPath('/tmp/some-dir');
    expect(mockedInvoke).toHaveBeenCalledWith('open_or_reveal_path', { path: '/tmp/some-dir' });
    // 关键：双击/回车不应再走「打开」，否则目录会被进入而不是显示。
    expect(mockedInvoke).not.toHaveBeenCalledWith('open_path', { path: '/tmp/some-dir' });
  });

  it('ignores empty input', () => {
    activateResultPath('');
    activateResultPath(null);
    activateResultPath(undefined);
    expect(mockedInvoke).not.toHaveBeenCalled();
  });
});
