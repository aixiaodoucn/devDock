// @vitest-environment happy-dom
import { createApp, h, nextTick } from 'vue';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import QuickPanel from './QuickPanel.vue';
import { api } from './api';
import { defaultConfig, newProject, type Project } from './types';

const handlers = vi.hoisted(() => new Map<string, (event: { payload: unknown }) => void>());
vi.mock('./api', () => ({
  desktop: true,
  api: {
    load: vi.fn(),
    gitBranch: vi.fn(),
    quickPanelStatuses: vi.fn(),
    quickPanelSetMcpEnabled: vi.fn(),
    runAction: vi.fn(),
    showMain: vi.fn(),
    hideQuickPanel: vi.fn(),
    openProjectTerminal: vi.fn(),
    openProjectCommand: vi.fn(),
  },
}));
vi.mock('@tauri-apps/api/event', () => ({
  listen: vi.fn(async (name: string, handler: (event: { payload: unknown }) => void) => {
    handlers.set(name, handler);
    return () => {
      handlers.delete(name);
    };
  }),
}));
const node: Project = {
  ...newProject(),
  id: 'node',
  name: '管理后台',
  type: 'nodejs',
  path: '/tmp/admin',
  platforms: ['web'],
  nodeVersion: 'v16.20.2',
  nvmDir: '/tmp/nvm',
  commands: [
    {
      id: 'dev',
      name: '开发服务',
      platform: 'web',
      kind: 'shell',
      menuPath: [],
      command: 'npm run dev',
      envVars: '',
    },
  ],
};
const uni: Project = {
  ...newProject(),
  id: 'uni',
  name: '门店小程序',
  path: '/tmp/shop',
  platforms: ['miniapp'],
  commands: [
    {
      id: 'weixin',
      name: '微信开发',
      platform: 'miniapp',
      kind: 'menu',
      menuPath: ['运行', '运行到小程序模拟器', '微信开发者工具'],
      command: '',
      envVars: '',
    },
  ],
};
const config = { ...defaultConfig(), projects: [node, uni] };
async function flush() {
  for (let i = 0; i < 8; i++) await Promise.resolve();
  await nextTick();
}
async function toggleFirstProject(root: HTMLElement) {
  root.querySelector<HTMLButtonElement>('.quick-project-toggle')!.click();
  await nextTick();
}
async function mount() {
  const root = document.createElement('div');
  document.body.append(root);
  const app = createApp({ render: () => h(QuickPanel) });
  app.mount(root);
  await flush();
  return {
    root,
    dispose: () => {
      app.unmount();
      root.remove();
    },
  };
}
describe('菜单栏快捷弹框', () => {
  beforeEach(() => {
    vi.clearAllMocks();
    handlers.clear();
    vi.mocked(api.load).mockResolvedValue(config);
    vi.mocked(api.gitBranch).mockResolvedValue('main');
    vi.mocked(api.quickPanelStatuses).mockReset().mockResolvedValue({
      mcp: false,
      projectScm: false,
      logScm: false,
      sqlpad: false,
    });
    vi.mocked(api.runAction).mockResolvedValue('task-1');
    vi.mocked(api.openProjectTerminal).mockResolvedValue('task-1');
    vi.mocked(api.openProjectCommand).mockResolvedValue('task-2');
    vi.mocked(api.showMain).mockResolvedValue();
    vi.mocked(api.hideQuickPanel).mockResolvedValue();
  });
  it('每次展开刷新六个状态灯，Jump 和 MySQL 独立显示三态，读取失败不影响项目', async () => {
    const statuses = { mcp: false, projectScm: false, logScm: null, sqlpad: true };
    vi.mocked(api.quickPanelStatuses)
      .mockResolvedValueOnce({ ...statuses, mysqlDirect: true, jump: true })
      .mockResolvedValueOnce({ ...statuses, mcp: true, mysqlDirect: false, jump: false })
      .mockResolvedValueOnce({ ...statuses, mysqlDirect: null, jump: null })
      .mockResolvedValueOnce(statuses)
      .mockRejectedValueOnce(new Error('读取失败'));
    const panel = await mount();
    try {
      const dots = () =>
        Array.from(panel.root.querySelectorAll<HTMLElement>('.quick-footer [role="img"]'));
      const open = () => handlers.get('quick-panel-opened')?.({ payload: null });
      expect(api.quickPanelStatuses).not.toHaveBeenCalled();
      open();
      await flush();
      expect(dots().map((dot) => dot.title)).toEqual([
        '本机 MCP：未启用',
        '项目 SCM：未登录',
        '日志 SCM：状态未知',
        'SQLPad：已登录',
        'MySQL 直连：已启用',
        'Jump 日志：已就绪',
      ]);
      expect(
        dots().map((dot) => [dot.classList.contains('online'), dot.classList.contains('offline')]),
      ).toEqual([
        [false, true],
        [false, true],
        [false, false],
        [true, false],
        [true, false],
        [true, false],
      ]);
      expect(dots().map((dot) => dot.textContent?.trim())).toEqual([
        '本机 MCP',
        '项目 SCM',
        '日志 SCM',
        'SQLPad',
        'MySQL 直连',
        'Jump 日志',
      ]);
      expect(panel.root.querySelector('.quick-header .quick-services')).toBeNull();
      expect(panel.root.textContent).not.toContain('本地运行 · 日志在对应工具查看');
      for (const [state, jumpState, offline] of [
        ['未启用', '未就绪', true],
        ['状态未知', '状态未知', false],
        ['状态未知', '状态未知', false],
      ] as const) {
        open();
        await flush();
        const mysql = dots().find((dot) => dot.textContent?.trim() === 'MySQL 直连');
        expect(mysql?.title).toBe(`MySQL 直连：${state}`);
        expect(mysql?.getAttribute('aria-label')).toBe(mysql?.title);
        expect(mysql?.classList.contains('online')).toBe(false);
        expect(mysql?.classList.contains('offline')).toBe(offline);
        const jump = dots().find((dot) => dot.textContent?.trim() === 'Jump 日志');
        expect(jump?.title).toBe(`Jump 日志：${jumpState}`);
        expect(jump?.getAttribute('aria-label')).toBe(jump?.title);
        expect(jump?.classList.contains('online')).toBe(false);
        expect(jump?.classList.contains('offline')).toBe(offline);
      }
      open();
      await flush();
      expect(api.quickPanelStatuses).toHaveBeenCalledTimes(5);
      expect(dots().every((dot) => dot.title.endsWith('状态未知'))).toBe(true);
      expect(panel.root.querySelectorAll('.quick-project')).toHaveLength(2);
    } finally {
      panel.dispose();
    }
  });
  it('托盘启停只修改 MCP，等待确认时禁止重复提交', async () => {
    vi.mocked(api.quickPanelStatuses).mockResolvedValueOnce({
      mcp: false,
      projectScm: true,
      logScm: false,
      sqlpad: true,
      mysqlDirect: true,
      jump: true,
    });
    let finish!: (enabled: boolean) => void;
    vi.mocked(api.quickPanelSetMcpEnabled)
      .mockReturnValueOnce(new Promise((resolve) => (finish = resolve)))
      .mockResolvedValueOnce(false);
    const panel = await mount();
    try {
      handlers.get('quick-panel-opened')?.({ payload: null });
      await flush();
      const toggle = panel.root.querySelector<HTMLButtonElement>('.quick-mcp-toggle')!;
      expect(toggle.textContent?.trim()).toBe('启用 MCP');
      toggle.click();
      toggle.click();
      await flush();
      expect(toggle.disabled).toBe(true);
      expect(api.quickPanelSetMcpEnabled).toHaveBeenCalledExactlyOnceWith(true);
      finish(true);
      await flush();
      expect(toggle.textContent?.trim()).toBe('停用 MCP');
      toggle.click();
      await flush();
      expect(api.quickPanelSetMcpEnabled).toHaveBeenLastCalledWith(false);
      expect(toggle.textContent?.trim()).toBe('启用 MCP');
      expect(panel.root.querySelectorAll('.quick-service-dot.online')).toHaveLength(4);
      expect(panel.root.querySelector('[aria-label="MySQL 直连：已启用"]')).not.toBeNull();
      expect(panel.root.querySelector('[aria-label="Jump 日志：已就绪"]')).not.toBeNull();
    } finally {
      panel.dispose();
    }
  });
  it('启停失败不误报服务状态，刷新后可以重试', async () => {
    const offline = { mcp: false, projectScm: true, logScm: true, sqlpad: true };
    vi.mocked(api.quickPanelStatuses)
      .mockResolvedValueOnce({ ...offline, mysqlDirect: false })
      .mockResolvedValueOnce({ ...offline, mysqlDirect: true });
    vi.mocked(api.quickPanelSetMcpEnabled).mockRejectedValueOnce(new Error('内部信息'));
    const panel = await mount();
    try {
      handlers.get('quick-panel-opened')?.({ payload: null });
      await flush();
      const button = panel.root.querySelector<HTMLButtonElement>('.quick-mcp-toggle')!;
      button.click();
      await flush();
      expect(panel.root.querySelector('[role="alert"]')?.textContent).toContain('启用 MCP 失败');
      expect(panel.root.textContent).not.toContain('内部信息');
      expect(button.textContent?.trim()).toBe('刷新状态');
      expect(panel.root.querySelector('[aria-label="MySQL 直连：未启用"]')).not.toBeNull();
      button.click();
      await flush();
      expect(button.textContent?.trim()).toBe('启用 MCP');
      expect(panel.root.querySelector('[aria-label="MySQL 直连：已启用"]')).not.toBeNull();
      expect(api.quickPanelSetMcpEnabled).toHaveBeenCalledTimes(1);
    } finally {
      panel.dispose();
    }
  });
  it('状态查询不阻塞项目列表，快速重开时忽略旧查询', async () => {
    let finish!: (statuses: Awaited<ReturnType<typeof api.quickPanelStatuses>>) => void;
    vi.mocked(api.quickPanelStatuses)
      .mockReturnValueOnce(new Promise((resolve) => (finish = resolve)))
      .mockResolvedValueOnce({
        mcp: true,
        projectScm: true,
        logScm: true,
        sqlpad: true,
        mysqlDirect: true,
      });
    const panel = await mount();
    try {
      const open = () => handlers.get('quick-panel-opened')?.({ payload: null });
      open();
      await flush();
      for (const name of ['项目 SCM', '日志 SCM', 'SQLPad']) {
        const dot = panel.root.querySelector(`[aria-label="${name}：状态未知"]`);
        expect(dot).not.toBeNull();
        expect(dot?.classList.contains('offline')).toBe(false);
      }
      await toggleFirstProject(panel.root);
      expect(panel.root.querySelector<HTMLButtonElement>('.quick-action')?.disabled).toBe(false);
      open();
      await flush();
      finish({ mcp: false, projectScm: false, logScm: false, sqlpad: false, mysqlDirect: false });
      await flush();
      expect(panel.root.querySelectorAll('.quick-service-dot.online')).toHaveLength(5);
      for (const name of ['项目 SCM', '日志 SCM', 'SQLPad']) {
        expect(panel.root.querySelector(`[aria-label="${name}：已登录"].online`)).not.toBeNull();
      }
    } finally {
      panel.dispose();
    }
  });
  it('首次显示和重新打开弹框时所有项目都收起', async () => {
    const panel = await mount();
    const states = () =>
      Array.from(panel.root.querySelectorAll('.quick-project-toggle'), (button) =>
        button.getAttribute('aria-expanded'),
      );
    try {
      expect(states()).toEqual(['false', 'false']);
      await toggleFirstProject(panel.root);
      expect(states()).toEqual(['true', 'false']);
      handlers.get('quick-panel-opened')?.({ payload: null });
      await flush();
      expect(states()).toEqual(['false', 'false']);
    } finally {
      panel.dispose();
    }
  });
  it('展开才读分支，允许立即执行命令，重开后忽略上次读取', async () => {
    const fullName = `feature/${'long-branch-name-'.repeat(12)}end`;
    let finish!: (branch: string) => void;
    vi.mocked(api.gitBranch)
      .mockReturnValueOnce(new Promise((resolve) => (finish = resolve)))
      .mockResolvedValueOnce(fullName);
    const panel = await mount();
    try {
      expect(api.gitBranch).not.toHaveBeenCalled();
      await toggleFirstProject(panel.root);
      expect(api.gitBranch).toHaveBeenCalledExactlyOnceWith(node.path);
      expect(panel.root.querySelector<HTMLButtonElement>('.quick-action')?.disabled).toBe(false);
      await toggleFirstProject(panel.root);
      expect(panel.root.querySelector('.quick-branch')).toBeNull();
      await toggleFirstProject(panel.root);
      finish('obsolete');
      await flush();
      const row = panel.root.querySelector<HTMLElement>('.quick-branch')!;
      expect(row.title).toBe(fullName);
      expect(row.textContent).toBe(fullName);
    } finally {
      panel.dispose();
    }
  });
  it('按子仓库显示实际分支，单个仓库失败仍显示其他结果', async () => {
    const subProjects = ['订单', '库存'].map((name, index) => ({
      id: String(index),
      name,
      path: `/tmp/repo-${index}`,
      remote: 'origin',
      scmGitId: '',
      scmModuleName: '',
      developmentBranch: 'configured-dev',
      testBranch: 'configured-test',
    }));
    vi.mocked(api.load).mockResolvedValueOnce({
      ...config,
      projects: [{ ...node, type: 'backend', subProjects }],
    });
    vi.mocked(api.gitBranch)
      .mockRejectedValueOnce(new Error('unavailable'))
      .mockResolvedValueOnce('release/next');
    const panel = await mount();
    try {
      await toggleFirstProject(panel.root);
      await flush();
      expect(vi.mocked(api.gitBranch).mock.calls).toEqual(subProjects.map(({ path }) => [path]));
      expect(panel.root.querySelector<HTMLElement>('.quick-branch')?.title).toBe(
        '订单 · 分支读取失败；库存 · release/next',
      );
    } finally {
      panel.dispose();
    }
  });
  it('读取已配置项目，并按命令名称搜索和展开对应项目', async () => {
    const panel = await mount();
    try {
      expect(panel.root.querySelectorAll('.quick-project')).toHaveLength(2);
      const input = panel.root.querySelector('input')!;
      input.value = '微信开发';
      input.dispatchEvent(new Event('input', { bubbles: true }));
      await nextTick();
      expect(panel.root.querySelectorAll('.quick-project')).toHaveLength(1);
      expect(panel.root.querySelector('.quick-action')?.textContent).toContain('微信开发');
      expect(panel.root.querySelector('.quick-action')?.getAttribute('title')).toBe(
        '运行 → 运行到小程序模拟器 → 微信开发者工具',
      );
    } finally {
      panel.dispose();
    }
  });
  it('折叠箭头右侧提供目录与执行两个入口，项目命令优先于全局默认', async () => {
    const privateProject = { ...node, aiToolId: 'claude' };
    vi.mocked(api.load).mockResolvedValue({
      ...config,
      projects: [privateProject, uni],
      settings: {
        ...config.settings,
        defaultAiToolId: 'git',
        aiTools: [
          { id: 'git', name: '拉取代码', command: 'git pull', enabled: true },
          { id: 'claude', name: 'Claude Code', command: 'claude', enabled: true },
        ],
      },
    });
    const panel = await mount();
    try {
      const rows = panel.root.querySelectorAll('.quick-project-header');
      expect(
        rows[0]
          .querySelector('.quick-project-toggle')
          ?.nextElementSibling?.classList.contains('quick-open-terminal'),
      ).toBe(true);
      expect(rows[0].querySelector('.quick-run-command')?.getAttribute('title')).toContain(
        'claude',
      );
      expect(rows[1].querySelector('.quick-run-command')?.getAttribute('title')).toContain(
        'git pull',
      );
      rows[0].querySelector<HTMLButtonElement>('.quick-open-terminal')!.click();
      await flush();
      expect(api.openProjectTerminal).toHaveBeenCalledWith(privateProject);
      expect(api.openProjectCommand).not.toHaveBeenCalled();
      handlers.get('task-event')?.({
        payload: {
          taskId: 'task-1',
          projectId: node.id,
          kind: 'status',
          status: 'triggered',
          message: '已触发',
        },
      });
      await flush();
      rows[0].querySelector<HTMLButtonElement>('.quick-run-command')!.click();
      await flush();
      expect(api.openProjectCommand).toHaveBeenCalledWith(privateProject);
    } finally {
      panel.dispose();
    }
  });
  it('未选择可用命令时，快捷执行入口明确提示仅打开目录', async () => {
    const panel = await mount();
    try {
      expect(panel.root.querySelector('.quick-run-command')?.getAttribute('title')).toContain(
        '仅打开项目目录',
      );
      panel.root.querySelector<HTMLButtonElement>('.quick-run-command')!.click();
      await flush();
      expect(api.openProjectCommand).toHaveBeenCalledWith(node);
      expect(api.runAction).not.toHaveBeenCalled();
    } finally {
      panel.dispose();
    }
  });
  it('fnm 项目显示正确来源，快捷执行保留完整环境配置', async () => {
    const fnm: Project = { ...node, nodeManager: 'fnm', nvmDir: '', fnmDir: '/tmp/example-fnm' };
    vi.mocked(api.load).mockResolvedValueOnce({ ...config, projects: [fnm] });
    const panel = await mount();
    try {
      expect(panel.root.querySelector('.quick-project-title small')?.textContent).toContain('fnm');
      expect(panel.root.querySelector('.quick-project-title small')?.textContent).toContain(
        'v16.20.2',
      );
      await toggleFirstProject(panel.root);
      panel.root.querySelector<HTMLButtonElement>('.quick-action')!.click();
      await flush();
      expect(api.runAction).toHaveBeenCalledWith(fnm, fnm.commands[0], config.settings);
    } finally {
      panel.dispose();
    }
  });
  it('公共 fnm 模式统一展示并随快捷执行传入，不改写旧项目路径', async () => {
    const settings = { ...config.settings, nodeManager: 'fnm' as const, fnmDir: '/tmp/shared-fnm' };
    vi.mocked(api.load).mockResolvedValueOnce({ ...config, settings, projects: [node] });
    const panel = await mount();
    try {
      expect(panel.root.querySelector('.quick-project-title small')?.textContent).toContain('fnm');
      await toggleFirstProject(panel.root);
      panel.root.querySelector<HTMLButtonElement>('.quick-action')!.click();
      await flush();
      expect(api.runAction).toHaveBeenCalledWith(node, node.commands[0], settings);
      expect(node.nvmDir).toBe('/tmp/nvm');
    } finally {
      panel.dispose();
    }
  });
  it('继承公共环境但尚未配置时不误报终端默认可运行', async () => {
    const shared: Project = { ...node, nodeManager: 'inherit', nvmDir: '', fnmDir: '' };
    vi.mocked(api.load).mockResolvedValueOnce({ ...config, projects: [shared] });
    const panel = await mount();
    try {
      expect(panel.root.querySelector('.quick-project-title small')?.textContent).toContain(
        '公共环境待配置',
      );
    } finally {
      panel.dispose();
    }
  });
  it('快捷执行复用项目完整配置，包括所选 nvm 版本', async () => {
    const panel = await mount();
    try {
      await toggleFirstProject(panel.root);
      panel.root.querySelector<HTMLButtonElement>('.quick-action')!.click();
      await flush();
      expect(api.runAction).toHaveBeenCalledWith(node, node.commands[0], config.settings);
    } finally {
      panel.dispose();
    }
  });
  it('快捷停止派生同一项目的停止菜单，且终端命令不显示停止入口', async () => {
    const panel = await mount();
    try {
      expect(panel.root.querySelector('.quick-stop')).toBeNull();
      const input = panel.root.querySelector('input')!;
      input.value = '微信开发';
      input.dispatchEvent(new Event('input', { bubbles: true }));
      await nextTick();
      panel.root.querySelector<HTMLButtonElement>('.quick-stop')!.click();
      await flush();
      expect(api.runAction).toHaveBeenCalledWith(
        uni,
        expect.objectContaining({
          id: uni.commands[0].id,
          name: '停止 · 微信开发',
          menuPath: ['运行', '运行到小程序模拟器', '停止微信开发者工具'],
        }),
        config.settings,
      );
      expect(uni.commands[0].menuPath).toEqual(['运行', '运行到小程序模拟器', '微信开发者工具']);
    } finally {
      panel.dispose();
    }
  });
  it('从项目入口打开主窗口时传递项目 ID', async () => {
    const panel = await mount();
    try {
      panel.root.querySelector<HTMLButtonElement>('.quick-open-project')!.click();
      await flush();
      expect(api.showMain).toHaveBeenCalledWith('node');
    } finally {
      panel.dispose();
    }
  });
  it('顶部打开入口和 Esc 隐藏使用原生窗口命令', async () => {
    const panel = await mount();
    try {
      panel.root.querySelector<HTMLButtonElement>('.quick-header .button')!.click();
      await flush();
      expect(api.showMain).toHaveBeenCalledWith(undefined);
      panel.root
        .querySelector('input')!
        .dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }));
      await flush();
      expect(api.hideQuickPanel).toHaveBeenCalledTimes(1);
    } finally {
      panel.dispose();
    }
  });
  it('配置读取失败时显示错误，不显示可执行的项目命令', async () => {
    vi.mocked(api.load).mockRejectedValue(new Error('配置损坏'));
    const panel = await mount();
    try {
      expect(panel.root.textContent).toContain('配置损坏');
      expect(panel.root.querySelector('.quick-action')).toBeNull();
      expect(api.runAction).not.toHaveBeenCalled();
    } finally {
      panel.dispose();
    }
  });
  it('项目占用提示不会被通用任务结束状态覆盖', async () => {
    vi.mocked(api.runAction).mockImplementation(async () => {
      handlers.get('task-event')?.({
        payload: {
          taskId: 'occupied',
          projectId: 'node',
          kind: 'notice',
          message: '有项目「example-project」已经在运行了；当前项目未启动',
        },
      });
      handlers.get('task-event')?.({
        payload: {
          taskId: 'occupied',
          projectId: 'node',
          kind: 'status',
          status: 'triggered',
          message: '任务结束',
        },
      });
      return 'occupied';
    });
    const panel = await mount();
    try {
      await toggleFirstProject(panel.root);
      panel.root.querySelector<HTMLButtonElement>('.quick-action')!.click();
      await flush();
      expect(panel.root.querySelector('[role="status"]')?.textContent).toContain('example-project');
      expect(panel.root.querySelector('[role="status"]')?.textContent).toContain('当前项目未启动');
    } finally {
      panel.dispose();
    }
  });
  it('不会遗漏 invoke 返回前已到达的任务失败事件', async () => {
    vi.mocked(api.runAction).mockImplementation(async () => {
      handlers.get('task-event')?.({
        payload: {
          taskId: 'early',
          projectId: 'node',
          kind: 'status',
          status: 'error',
          message: 'Node 版本不存在',
        },
      });
      return 'early';
    });
    const panel = await mount();
    try {
      await toggleFirstProject(panel.root);
      panel.root.querySelector<HTMLButtonElement>('.quick-action')!.click();
      await flush();
      expect(panel.root.querySelector('[role="status"]')?.textContent).toContain('Node 版本不存在');
      expect(panel.root.querySelector<HTMLButtonElement>('.quick-action')!.disabled).toBe(false);
    } finally {
      panel.dispose();
    }
  });
  it('收到配置更新后重新读取，卸载时取消订阅', async () => {
    const panel = await mount();
    try {
      vi.mocked(api.load).mockResolvedValue({ ...config, projects: [uni] });
      handlers.get('config-updated')?.({ payload: null });
      await flush();
      expect(panel.root.querySelectorAll('.quick-project')).toHaveLength(1);
      expect(panel.root.querySelector('.quick-project-title')?.textContent).toContain('门店小程序');
    } finally {
      panel.dispose();
    }
    expect(handlers.size).toBe(0);
  });
});
