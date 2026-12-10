// @vitest-environment happy-dom
import { createApp, nextTick } from 'vue';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import App from './App.vue';
import { api } from './api';
import { defaultConfig, newProject } from './types';

const host = vi.hoisted(() => ({ desktop: false }));
vi.mock('@tauri-apps/api/event', () => ({ listen: vi.fn(async () => () => {}) }));
vi.mock('./api', () => ({
  get desktop() {
    return host.desktop;
  },
  api: {
    recover: vi.fn(),
    detect: vi.fn(),
    persist: vi.fn(),
    load: vi.fn(),
    buildHistory: vi.fn(),
    importBackup: vi.fn(),
    applyBackup: vi.fn(),
  },
}));
const disposers: (() => void)[] = [];
async function flush() {
  await Promise.resolve();
  await nextTick();
  await Promise.resolve();
  await nextTick();
}
async function mount() {
  const root = document.createElement('div');
  document.body.append(root);
  const app = createApp(App);
  app.mount(root);
  disposers.push(() => {
    app.unmount();
    root.remove();
  });
  await flush();
  return {
    root,
    async click(text: string) {
      const button = [...root.querySelectorAll('button')].find(
        (item) => item.textContent?.trim() === text,
      );
      if (!button) throw new Error(`缺少按钮：${text}`);
      button.click();
      await flush();
    },
  };
}

describe('构建历史独立页面', () => {
  beforeEach(() => {
    vi.resetAllMocks();
    localStorage.clear();
    const project = {
      ...newProject(),
      id: 'first',
      name: '示例项目',
      path: '/example/first',
      type: 'uniapp' as const,
      platforms: ['app'],
    };
    const second = { ...project, id: 'second', name: '另一个项目', path: '/example/second' };
    vi.mocked(api.load).mockResolvedValue({ ...defaultConfig(), projects: [project, second] });
  });
  afterEach(() => disposers.splice(0).forEach((dispose) => dispose()));

  it('从设置左侧的顶栏按钮打开添加项目弹窗', async () => {
    const panel = await mount();
    const create = panel.root.querySelector<HTMLButtonElement>(
      '.topbar button[aria-label="添加项目"]',
    )!;
    expect(create.nextElementSibling?.getAttribute('aria-label')).toBe('设置');
    expect(panel.root.querySelector('aside.sidebar button[aria-label="添加项目"]')).toBeNull();
    await panel.click('添加项目');
    expect(panel.root.querySelector('[role="dialog"]')?.textContent).toContain('添加项目');
  });

  it('主题切换只在设置的外观主题中提供', async () => {
    const panel = await mount();
    const settings = panel.root.querySelector<HTMLButtonElement>(
      '.topbar button[aria-label="设置"]',
    )!;
    expect(panel.root.querySelector('.topbar [aria-label="切换主题"]')).toBeNull();
    expect(panel.root.querySelector('aside.sidebar button[title="设置"]')).toBeNull();
    settings.click();
    await flush();
    expect(settings.getAttribute('aria-current')).toBe('page');
    await panel.click('外观主题');
    expect(panel.root.querySelectorAll('.appearance-section .theme-option')).toHaveLength(6);
  });

  it('从构建配置标题进入历史页，返回时保留构建目标', async () => {
    const panel = await mount();
    expect(panel.root.querySelector('.build-panel .panel-heading button')?.textContent).toContain(
      '构建历史',
    );
    expect(panel.root.querySelector('.build-history')).toBeNull();
    panel.root.querySelectorAll<HTMLButtonElement>('.build-target')[2].click();
    await panel.click('构建历史');
    expect(panel.root.querySelector('.history-page')?.textContent).toContain('示例项目');
    expect(panel.root.querySelector('.build-panel')).toBeNull();
    expect(panel.root.querySelector('.breadcrumbs')?.textContent).toContain('构建历史');
    expect(api.buildHistory).not.toHaveBeenCalled();
    await panel.click('返回构建配置');
    expect(panel.root.querySelector('.history-page')).toBeNull();
    expect(panel.root.querySelector('.build-target.selected')?.textContent).toContain('iOS');
  });

  it('历史页切换侧栏项目时返回该项目详情', async () => {
    const panel = await mount();
    await panel.click('构建历史');
    const projectButton = [
      ...panel.root.querySelectorAll<HTMLButtonElement>('aside.sidebar button'),
    ].find((item) => item.textContent?.includes('另一个项目'));
    expect(projectButton).toBeDefined();
    projectButton!.click();
    await flush();
    expect(panel.root.querySelector('.history-page')).toBeNull();
    expect(panel.root.querySelector('.project-heading-line h1')?.textContent).toContain(
      '另一个项目',
    );
    expect(panel.root.querySelector('.build-panel')).not.toBeNull();
  });
});

describe('快捷键注册反馈', () => {
  afterEach(() => {
    host.desktop = false;
    disposers.splice(0).forEach((dispose) => dispose());
  });

  it('启动日志中的注册失败显示在工作台', async () => {
    host.desktop = true;
    const message = '全局快捷键注册失败：组合键已被占用';
    vi.mocked(api.recover).mockResolvedValue([message]);
    vi.mocked(api.load).mockResolvedValue(defaultConfig());
    vi.mocked(api.detect).mockResolvedValue({ hbuilderxPath: '', terminals: [], jdks: [] });
    const panel = await mount();
    await flush();
    expect(panel.root.querySelector('.notice.error')?.textContent).toContain(message);
  });

  it('注册失败保留原配置和录入草稿，再次保存可成功', async () => {
    const original = defaultConfig();
    vi.mocked(api.load).mockResolvedValue(original);
    vi.mocked(api.persist)
      .mockRejectedValueOnce(new Error('组合键已被占用'))
      .mockResolvedValueOnce(undefined);
    const panel = await mount();
    panel.root.querySelector<HTMLButtonElement>('button[aria-label="设置"]')!.click();
    await flush();
    await panel.click('开发工具');
    const field = panel.root.querySelector<HTMLInputElement>('#global-shortcut')!;
    field.focus();
    field.dispatchEvent(new KeyboardEvent('keydown', { key: 'q', ctrlKey: true }));
    await panel.click('保存设置');
    expect(panel.root.querySelector('.notice.error')?.textContent).toContain('组合键已被占用');
    expect(original.settings.globalShortcut).toBe('Super+Control+D');
    expect(field.value).toBe('Control + Q');
    await panel.click('保存设置');
    expect(vi.mocked(api.persist).mock.lastCall?.[0].settings.globalShortcut).toBe('Control+Q');
    expect(panel.root.querySelector('.notice')?.textContent).toContain('工具设置已保存');
  });
});

describe('工作台备份导入', () => {
  afterEach(() => disposers.splice(0).forEach((dispose) => dispose()));

  it.each([
    ['merge', true],
    ['replace', true],
    ['replace', false],
  ] as const)('%s 模式按备份内容传递连接（包含连接：%s）', async (mode, hasConnections) => {
    vi.resetAllMocks();
    const current = defaultConfig();
    current.projects = [{ ...newProject(), id: 'local', name: '本地项目', path: '/local' }];
    const incoming = defaultConfig();
    incoming.projects = [{ ...newProject(), id: 'remote', name: '导入项目', path: '/remote' }];
    incoming.settings.jdkPath = '/remote/jdk';
    const connections = { example: { nested: ['opaque-value'] } };
    vi.mocked(api.load).mockResolvedValue(current);
    vi.mocked(api.importBackup).mockResolvedValue(
      hasConnections ? { ...incoming, connections } : incoming,
    );
    const panel = await mount();
    panel.root.querySelector<HTMLButtonElement>('button[aria-label="设置"]')!.click();
    await flush();
    await panel.click('配置随你迁移');
    await panel.click('导入 JSON');
    const dialog = panel.root.querySelector<HTMLElement>('.import-modal')!;
    expect(dialog.textContent).not.toContain('opaque-value');
    if (!hasConnections) expect(dialog.textContent).toContain('保留本机连接');
    dialog.querySelector<HTMLInputElement>(`input[value="${mode}"]`)!.click();
    await panel.click('确认导入');
    const projects =
      mode === 'merge' ? [...current.projects, ...incoming.projects] : incoming.projects;
    expect(api.applyBackup).toHaveBeenCalledExactlyOnceWith(
      {
        ...incoming,
        projects,
        settings: mode === 'merge' ? current.settings : incoming.settings,
      },
      hasConnections ? connections : null,
      mode,
    );
    expect(panel.root.querySelector('.import-modal')).toBeNull();
    expect(panel.root.querySelector('.backup-count')?.textContent).toContain(
      String(projects.length),
    );
  });
});
