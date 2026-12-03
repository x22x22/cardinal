import { invoke } from '@tauri-apps/api/core';

export const openResultPath = (path: string | null | undefined): void => {
  if (!path) {
    return;
  }

  void invoke('open_path', { path });
};

/**
 * 激活结果（双击、回车）。
 *
 * 与右键菜单里的「打开」不同：目录交给后端用 `open -R` 在 Finder 中显示，
 * 文件仍然直接打开。是否目录由后端 stat 判断，前端无需依赖索引里的类型。
 */
export const activateResultPath = (path: string | null | undefined): void => {
  if (!path) {
    return;
  }

  void invoke('open_or_reveal_path', { path });
};
