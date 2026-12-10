// @vitest-environment happy-dom
import { createApp, h, nextTick, reactive } from 'vue';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { listen, type EventCallback } from '@tauri-apps/api/event';
import SettingsPage from './SettingsPage.vue';
import { api } from '../api';
import { defaultConfig, type NodeVersion, type ScmHistoryDetail, type Settings } from '../types';

vi.mock('@tauri-apps/api/event', () => ({ listen: vi.fn() }));
vi.mock('../api', () => ({
  desktop: true,
  api: {
    setShortcutRecording: vi.fn().mockResolvedValue(undefined),
    choosePath: vi.fn(),
    nodeVersions: vi.fn(),
    scmStatus: vi.fn(),
    scmLogin: vi.fn(),
    scmLogout: vi.fn(),
    sqlpadExecutionHistory: vi.fn(),
    scmExecutionHistory: vi.fn(),
    scmExecutionDetail: vi.fn(),
    scmHistoryLimit: vi.fn().mockResolvedValue(100),
    scmSetHistoryLimit: vi.fn(),
    scmClearHistory: vi.fn(),
    scmDeleteExecution: vi.fn(),
    sqlpadExecutionDetail: vi.fn(),
    sqlpadHistoryLimit: vi.fn().mockResolvedValue(100),
    sqlpadSetHistoryLimit: vi.fn(),
    sqlpadClearHistory: vi.fn(),
    sqlpadDeleteExecution: vi.fn(),
    sqlpadRerunExecution: vi.fn(),
    mysqlDirectStatus: vi.fn().mockResolvedValue({ connections: [] }),
    jumpStatus: vi.fn().mockResolvedValue({
      config: {
        host: '',
        port: 2222,
        username: '',
        legacyRsa: false,
        environments: [],
        restrictLogRoot: true,
      },
      passwordRemembered: false,
    }),
    jumpHistory: vi.fn().mockResolvedValue([]),
    jumpHistoryLimit: vi.fn().mockResolvedValue(200),
    mysqlExecutionHistory: vi.fn(),
    mysqlExecutionDetail: vi.fn(),
    mysqlHistoryLimit: vi.fn().mockResolvedValue(100),
    mysqlSetHistoryLimit: vi.fn(),
    mysqlDeleteExecution: vi.fn(),
    mysqlClearHistory: vi.fn(),
    sqlpadStatus: vi
      .fn()
      .mockResolvedValue({ connected: false, baseUrl: '', connections: [], selectedId: null }),
    logScmStatus: vi.fn(),
    logScmLogin: vi.fn(),
    logScmLogout: vi.fn(),
    mcpToolCatalog: vi.fn().mockResolvedValue([]),
    logMcpScanScope: vi.fn().mockResolvedValue('first'),
    logMcpStatus: vi.fn(),
    logMcpToken: vi.fn(),
    mcpClientStatus: vi.fn(),
  },
}));
async function flush() {
  await Promise.resolve();
  await nextTick();
  await Promise.resolve();
}
function mount(settings: Settings = defaultConfig().settings, focusProjectScm = false) {
  const state = reactive({ settings, saving: false, busy: false });
  const detectTools = vi.fn();
  const save = vi.fn();
  const exportSettings = vi.fn();
  const error = vi.fn();
  const root = document.createElement('div');
  document.body.append(root);
  const app = createApp({
    render: () =>
      h(SettingsPage, {
        ...state,
        focusProjectScm,
        tools: { hbuilderxPath: '', terminals: [], jdks: [] },
        detecting: false,
        projectCount: 0,
        onDetect: detectTools,
        onSave: save,
        onExport: exportSettings,
        onError: error,
      }),
  });
  app.mount(root);
  return {
    state,
    root,
    detectTools,
    save,
    exportSettings,
    error,
    submit: () =>
      root
        .querySelector('form')!
        .dispatchEvent(new Event('submit', { bubbles: true, cancelable: true })),
    export: () =>
      Array.from(root.querySelectorAll<HTMLButtonElement>('button'))
        .find((button) => button.textContent?.includes('导出 JSON'))!
        .click(),
    detect: () =>
      Array.from(root.querySelectorAll<HTMLButtonElement>('button'))
        .find(
          (button) =>
            button.textContent?.includes('检测本地目录') || button.textContent?.includes('检测中…'),
        )!
        .click(),
    dispose() {
      app.unmount();
      root.remove();
    },
  };
}
async function change(root: HTMLElement, selector: string, value: string) {
  const field = root.querySelector<HTMLInputElement | HTMLSelectElement>(selector)!;
  field.value = value;
  field.dispatchEvent(
    new Event(field instanceof HTMLSelectElement ? 'change' : 'input', { bubbles: true }),
  );
  await flush();
}
const rootSelector = '[aria-label="公共 Node.js 版本数据目录"]';
function version(manager: 'nvm' | 'fnm', dir: string): NodeVersion {
  return {
    manager,
    version: 'v22.0.0',
    path: `${dir}/example-node`,
    nvmDir: manager === 'nvm' ? dir : '',
    ...(manager === 'fnm' ? { fnmDir: dir } : {}),
  };
}
beforeEach(() => vi.clearAllMocks());
it('任务通知默认全部，保存时提交当前选择', async () => {
  const panel = mount();
  try {
    const radios = Array.from(
      panel.root.querySelectorAll<HTMLInputElement>(
        'input[type="radio"][name="task-notifications"]',
      ),
    );
    expect(radios.map((radio) => radio.value)).toEqual(['all', 'failure', 'off']);
    expect(radios[0].checked).toBe(true);
    expect(panel.root.querySelector('#task-notifications-help')?.textContent).toContain(
      'SCM 编译部署',
    );
    for (const mode of ['failure', 'off', 'all']) {
      radios.find((radio) => radio.value === mode)!.click();
      await flush();
      expect(radios.filter((radio) => radio.checked).map((radio) => radio.value)).toEqual([mode]);
      panel.submit();
      expect(panel.save).toHaveBeenLastCalledWith(
        expect.objectContaining({ taskNotifications: mode }),
      );
    }
  } finally {
    panel.dispose();
  }
});

it('录制、取消和清空只更新草稿，保存和导出使用相同的规范值', async () => {
  const release = vi.fn();
  vi.mocked(listen).mockResolvedValue(release);
  const panel = mount();
  const field = panel.root.querySelector<HTMLInputElement>('#global-shortcut')!;
  const press = (options: KeyboardEventInit) =>
    field.dispatchEvent(new KeyboardEvent('keydown', options));
  try {
    field.focus();
    await flush();
    expect(api.setShortcutRecording).toHaveBeenLastCalledWith(true);
    for (const options of [
      { key: 'A', shiftKey: true },
      { key: 'F13', ctrlKey: true },
      { key: ' ', altKey: true },
    ]) {
      press(options);
      await flush();
      expect(panel.root.querySelector('#global-shortcut-help')?.textContent).toContain('至少一个');
    }
    press({ key: 'Escape' });
    expect(api.setShortcutRecording).toHaveBeenLastCalledWith(false);
    expect(release).toHaveBeenCalledOnce();
    panel.submit();
    expect(panel.save.mock.lastCall?.[0].globalShortcut).toBe('Super+Control+D');
    field.focus();
    press({ key: '!', code: 'Digit1', metaKey: true, ctrlKey: true, altKey: true, shiftKey: true });
    panel.export();
    expect(panel.exportSettings.mock.lastCall?.[0].globalShortcut).toBe(
      'Super+Control+Alt+Shift+1',
    );
    field.focus();
    await flush();
    const receive = vi.mocked(listen).mock.lastCall![1] as EventCallback<string>;
    receive({ event: 'global-shortcut-recorded', id: 1, payload: 'Control+F12' });
    await flush();
    expect(field.value).toBe('Control + F12');
    field.focus();
    window.dispatchEvent(new Event('blur'));
    receive({ event: 'global-shortcut-recorded', id: 1, payload: 'Alt+A' });
    panel.submit();
    expect(panel.save.mock.lastCall?.[0].globalShortcut).toBe('Control+F12');
    field.parentElement!.querySelector('button')!.click();
    panel.submit();
    expect(panel.save.mock.lastCall?.[0].globalShortcut).toBe('');
    expect(panel.state.settings.globalShortcut).toBe('Super+Control+D');
  } finally {
    panel.dispose();
  }
});

describe('SettingsPage 公共 Node.js 环境', () => {
  beforeEach(() => {
    vi.mocked(api.nodeVersions).mockResolvedValue([]);
    vi.mocked(api.choosePath).mockResolvedValue(null);
  });
  it('自动检测同时检测工具与所选 Node 管理器，顶部保存提交检测后的草稿', async () => {
    vi.mocked(api.nodeVersions).mockResolvedValue([version('fnm', '/example/fnm')]);
    const panel = mount({ ...defaultConfig().settings, nodeManager: 'fnm' });
    try {
      const actions = panel.root.querySelector('.settings-tool-actions')!;
      const buttons = actions.querySelectorAll<HTMLButtonElement>('button');
      buttons[0].click();
      expect(panel.detectTools).toHaveBeenCalledTimes(1);
      expect(api.nodeVersions).toHaveBeenCalledWith({ manager: 'fnm' });
      panel.submit();
      expect(panel.save).not.toHaveBeenCalled();
      await flush();
      expect(buttons[1].textContent).toContain('保存设置');
      buttons[1].click();
      expect(panel.save).toHaveBeenCalledWith(
        expect.objectContaining({ nodeManager: 'fnm', fnmDir: '/example/fnm' }),
      );
      expect(panel.state.settings.fnmDir).toBe('');
    } finally {
      panel.dispose();
    }
  });
  it.each(['', 'system'] as const)(
    '自动检测在模式 %s 下发现管理器但不覆盖选择',
    async (manager) => {
      vi.mocked(api.nodeVersions).mockResolvedValue([
        version('nvm', '/example/nvm'),
        version('fnm', '/example/fnm'),
      ]);
      const panel = mount({ ...defaultConfig().settings, nodeManager: manager });
      try {
        panel.root.querySelector<HTMLButtonElement>('.settings-tool-actions button')!.click();
        await flush();
        expect(panel.detectTools).toHaveBeenCalledTimes(1);
        expect(api.nodeVersions).toHaveBeenCalledWith(undefined);
        expect(panel.root.textContent).toContain('已检测到 nvm、fnm，共 2 个 Node.js 版本');
        panel.submit();
        expect(panel.save).toHaveBeenCalledWith(expect.objectContaining({ nodeManager: manager }));
      } finally {
        panel.dispose();
      }
    },
  );
  it.each([undefined, ''] as const)(
    '旧配置 %s 在保存其它偏好时保持兼容，不自动启用覆盖',
    async (manager) => {
      const settings = defaultConfig().settings;
      if (manager === undefined) delete settings.nodeManager;
      else settings.nodeManager = manager;
      const panel = mount(settings);
      try {
        expect(panel.root.querySelector<HTMLSelectElement>('#settings-node-manager')!.value).toBe(
          '',
        );
        expect(panel.root.textContent).toContain('未设置（保留已有项目配置）');
        await change(panel.root, '[aria-label="默认 JDK 路径"]', '/example/jdk');
        panel.submit();
        panel.export();
        expect(panel.save.mock.calls[0][0].nodeManager).toBe(manager);
        expect(panel.exportSettings.mock.calls[0][0].nodeManager).toBe(manager);
        expect(Object.hasOwn(panel.save.mock.calls[0][0], 'nodeManager')).toBe(
          manager !== undefined,
        );
        expect(api.nodeVersions).not.toHaveBeenCalled();
      } finally {
        panel.dispose();
      }
    },
  );
  it('system 无需目录，fnm 自定义绝对目录保存及导出，草稿不污染 props', async () => {
    const panel = mount();
    try {
      await change(panel.root, '#settings-node-manager', 'system');
      panel.submit();
      expect(panel.save).toHaveBeenLastCalledWith(
        expect.objectContaining({ nodeManager: 'system' }),
      );
      expect(panel.root.querySelector(rootSelector)).toBeNull();
      await change(panel.root, '#settings-node-manager', 'fnm');
      await change(panel.root, rootSelector, '/example/custom fnm');
      panel.submit();
      panel.export();
      const expected = expect.objectContaining({
        nodeManager: 'fnm',
        fnmDir: '/example/custom fnm',
      });
      expect(panel.save).toHaveBeenLastCalledWith(expected);
      expect(panel.exportSettings).toHaveBeenCalledWith(expected);
      expect(panel.state.settings.fnmDir || '').toBe('');
      expect(panel.state.settings.nodeManager || '').toBe('');
    } finally {
      panel.dispose();
    }
  });
  it.each([
    ['unknown', '/example/root'],
    ['nvm', ''],
    ['fnm', ''],
    ['nvm', 'relative/root'],
    ['fnm', '~/fnm'],
    ['fnm', 'C:relative'],
  ])('无效模式或目录拦截保存与备份：%s %s', async (manager, dir) => {
    const settings = {
      ...defaultConfig().settings,
      nodeManager: manager,
      nvmDir: dir,
      fnmDir: dir,
    } as Settings;
    const panel = mount(settings);
    try {
      panel.submit();
      panel.export();
      expect(panel.save).not.toHaveBeenCalled();
      expect(panel.exportSettings).not.toHaveBeenCalled();
      expect(panel.error).toHaveBeenCalledTimes(2);
    } finally {
      panel.dispose();
    }
  });
  it.each(['C:\\example\\fnm', '\\\\example-server\\share\\fnm'])(
    '接受 Windows 绝对数据目录 %s',
    (dir) => {
      const panel = mount({ ...defaultConfig().settings, nodeManager: 'fnm', fnmDir: dir });
      try {
        panel.submit();
        expect(panel.save).toHaveBeenCalledWith(expect.objectContaining({ fnmDir: dir }));
      } finally {
        panel.dispose();
      }
    },
  );
  it.each(['nvm', 'fnm'] as const)(
    '检测 %s 唯一数据根，兼容旧 nvm DTO，并忽略其它管理器',
    async (manager) => {
      const local = version(manager, `/example/${manager}`);
      if (manager === 'nvm') delete local.manager;
      vi.mocked(api.nodeVersions).mockResolvedValue([
        local,
        { ...local, version: 'v24.0.0' },
        version(manager === 'nvm' ? 'fnm' : 'nvm', '/example/other'),
      ]);
      const panel = mount({ ...defaultConfig().settings, nodeManager: manager });
      try {
        panel.detect();
        await flush();
        expect(api.nodeVersions).toHaveBeenCalledWith({ manager });
        expect(panel.root.querySelector<HTMLInputElement>(rootSelector)!.value).toBe(
          `/example/${manager}`,
        );
        expect(panel.state.settings[manager === 'fnm' ? 'fnmDir' : 'nvmDir'] || '').toBe('');
        panel.submit();
        expect(panel.save).toHaveBeenCalledWith(
          expect.objectContaining({
            [manager === 'fnm' ? 'fnmDir' : 'nvmDir']: `/example/${manager}`,
          }),
        );
      } finally {
        panel.dispose();
      }
    },
  );
  it('多个根不自动选择，用户选择后才写入草稿', async () => {
    vi.mocked(api.nodeVersions).mockResolvedValue([
      version('fnm', '/example/one'),
      version('fnm', '/example/two'),
    ]);
    const panel = mount({
      ...defaultConfig().settings,
      nodeManager: 'fnm',
      fnmDir: '/example/manual',
    });
    try {
      panel.detect();
      await flush();
      expect(panel.root.querySelector<HTMLInputElement>(rootSelector)!.value).toBe(
        '/example/manual',
      );
      expect(panel.root.textContent).toContain('检测到多个版本数据目录');
      expect(panel.root.querySelector<HTMLSelectElement>('#settings-node-root')!.value).toBe('');
      await change(panel.root, '#settings-node-root', '/example/two');
      panel.submit();
      expect(panel.save).toHaveBeenCalledWith(expect.objectContaining({ fnmDir: '/example/two' }));
    } finally {
      panel.dispose();
    }
  });
  it('无目录时说明手动选择或终端默认，并可通过文件夹选择器配置', async () => {
    const panel = mount({ ...defaultConfig().settings, nodeManager: 'nvm' });
    try {
      panel.detect();
      await flush();
      expect(panel.root.textContent).toContain(
        '未检测到本地版本数据目录，可手动选择目录，或使用终端默认模式',
      );
      vi.mocked(api.choosePath).mockResolvedValue('/example/selected');
      panel.root
        .querySelector<HTMLButtonElement>('[aria-label="选择公共 Node.js 版本数据目录"]')!
        .click();
      await flush();
      expect(api.choosePath).toHaveBeenCalledWith(true);
      panel.submit();
      expect(panel.save).toHaveBeenCalledWith(
        expect.objectContaining({ nvmDir: '/example/selected' }),
      );
    } finally {
      panel.dispose();
    }
  });
  it('切换模式后忽略旧异步响应，返回原模式也不会接受旧响应', async () => {
    let resolve!: (versions: NodeVersion[]) => void;
    vi.mocked(api.nodeVersions).mockReturnValueOnce(
      new Promise((done) => {
        resolve = done;
      }),
    );
    const panel = mount({ ...defaultConfig().settings, nodeManager: 'nvm' });
    try {
      panel.detect();
      await change(panel.root, '#settings-node-manager', 'fnm');
      await change(panel.root, rootSelector, '/example/fnm');
      await change(panel.root, '#settings-node-manager', 'nvm');
      resolve([version('nvm', '/example/stale')]);
      await flush();
      expect(panel.root.querySelector<HTMLInputElement>(rootSelector)!.value).toBe('');
      expect(panel.root.textContent).not.toContain('已检测到唯一版本数据目录');
    } finally {
      panel.dispose();
    }
  });
  it('检测期间手动修改目录不会被响应覆盖', async () => {
    let resolve!: (versions: NodeVersion[]) => void;
    vi.mocked(api.nodeVersions).mockReturnValueOnce(
      new Promise((done) => {
        resolve = done;
      }),
    );
    const panel = mount({ ...defaultConfig().settings, nodeManager: 'fnm' });
    try {
      panel.detect();
      await change(panel.root, rootSelector, '/example/manual');
      resolve([version('fnm', '/example/detected')]);
      await flush();
      expect(panel.root.querySelector<HTMLInputElement>(rootSelector)!.value).toBe(
        '/example/manual',
      );
    } finally {
      panel.dispose();
    }
  });
  it.each(['saving', 'busy'] as const)('%s 禁用公共设置、检测、保存与导出', async (flag) => {
    const panel = mount({
      ...defaultConfig().settings,
      nodeManager: 'fnm',
      fnmDir: '/example/fnm',
    });
    try {
      panel.state[flag] = true;
      await flush();
      expect(panel.root.querySelector<HTMLFieldSetElement>('.settings-node-fields')!.disabled).toBe(
        true,
      );
      // happy-dom 的 :disabled 不继承 fieldset，直接验证表单控件处于禁用字段组中。
      for (const selector of [
        '#settings-node-manager',
        rootSelector,
        '[aria-label="选择公共 Node.js 版本数据目录"]',
      ]) {
        expect(panel.root.querySelector(selector)!.closest('fieldset[disabled]')).not.toBeNull();
      }
      panel.detect();
      panel.submit();
      panel.export();
      expect(api.nodeVersions).not.toHaveBeenCalled();
      expect(panel.save).not.toHaveBeenCalled();
      expect(panel.exportSettings).not.toHaveBeenCalled();
    } finally {
      panel.dispose();
    }
  });
  it('主题外部更新保留 Node 草稿，父保存回执同步全部公共字段', async () => {
    const panel = mount();
    try {
      await change(panel.root, '#settings-node-manager', 'fnm');
      await change(panel.root, rootSelector, '/example/draft');
      panel.state.settings = { ...panel.state.settings, theme: 'blue' };
      await flush();
      expect(panel.root.querySelector<HTMLInputElement>(rootSelector)!.value).toBe(
        '/example/draft',
      );
      panel.submit();
      expect(panel.save).toHaveBeenCalledWith(
        expect.objectContaining({ theme: 'blue', fnmDir: '/example/draft' }),
      );
      panel.state.settings = {
        ...panel.state.settings,
        nodeManager: 'nvm',
        nvmDir: '/example/receipt',
        fnmDir: '/example/retained',
      };
      await flush();
      expect(panel.root.querySelector<HTMLSelectElement>('#settings-node-manager')!.value).toBe(
        'nvm',
      );
      expect(panel.root.querySelector<HTMLInputElement>(rootSelector)!.value).toBe(
        '/example/receipt',
      );
      panel.submit();
      expect(panel.save).toHaveBeenLastCalledWith(
        expect.objectContaining({
          nodeManager: 'nvm',
          nvmDir: '/example/receipt',
          fnmDir: '/example/retained',
        }),
      );
      panel.state.settings = { ...panel.state.settings, nvmDir: '/example/new-root' };
      await flush();
      expect(panel.root.querySelector<HTMLInputElement>(rootSelector)!.value).toBe(
        '/example/new-root',
      );
    } finally {
      panel.dispose();
    }
  });
});

it('重新执行期间阻止重复请求，结束后按桌面端顺序刷新并提示失败', async () => {
  const source = {
    id: 'source',
    startedAt: 1,
    tool: 'query',
    connection: 'demo',
    hasResult: false,
  };
  const replayable = { ...source, canRerun: true };
  const legacy = { ...source, id: 'legacy' };
  const blocked = { ...source, id: 'blocked', canRerun: false };
  const inserted = { ...replayable, id: 'new', startedAt: 3 };
  vi.mocked(api.sqlpadExecutionHistory)
    .mockResolvedValueOnce([legacy, replayable, blocked])
    .mockResolvedValueOnce([legacy, inserted, replayable, blocked])
    .mockResolvedValueOnce([inserted]);
  let finish!: () => void;
  vi.mocked(api.sqlpadRerunExecution)
    .mockImplementationOnce(
      () =>
        new Promise<void>((resolve) => {
          finish = resolve;
        }),
    )
    .mockRejectedValueOnce(new Error('private endpoint'));
  const panel = mount();
  try {
    [...panel.root.querySelectorAll<HTMLButtonElement>('nav button')]
      .find((b) => b.textContent?.trim() === '连接与工具')!
      .click();
    await flush();
    panel.root.querySelector<HTMLButtonElement>('#mcp-history-tab')!.click();
    await flush();
    const history = panel.root.querySelector<HTMLElement>('#mcp-history-panel')!;
    const buttons = () => [
      ...history.querySelectorAll<HTMLButtonElement>('.history-row button.primary'),
    ];
    for (const button of [buttons()[0], buttons()[2]]) {
      expect(button.disabled).toBe(true);
      expect(
        document.getElementById(button.getAttribute('aria-describedby')!)?.textContent,
      ).toContain('安全重新执行');
      button.click();
    }
    const original = buttons()[1];
    expect(original.textContent?.trim()).toBe('重新执行');
    original.click();
    original.click();
    await flush();
    expect(api.sqlpadRerunExecution).toHaveBeenCalledTimes(1);
    expect(api.sqlpadRerunExecution).toHaveBeenCalledWith('source');
    expect(original.disabled).toBe(true);
    expect(original.textContent).toContain('重新执行中');
    expect(api.sqlpadExecutionHistory).toHaveBeenCalledTimes(1);
    finish();
    await flush();
    expect(buttons()).toHaveLength(4);
    expect(buttons()[2]).toBe(original);
    expect(original.disabled).toBe(false);
    original.click();
    await flush();
    expect(api.sqlpadExecutionHistory).toHaveBeenCalledTimes(3);
    expect(history.querySelector('[role=alert]')?.textContent).toContain('重新执行失败');
    expect(history.textContent).not.toContain('private endpoint');
    expect(buttons()).toHaveLength(1);
    expect(buttons()[0].disabled).toBe(false);
  } finally {
    panel.dispose();
  }
});

async function openScmTab(root: HTMLElement, kind: 'log' | 'project') {
  root.querySelector<HTMLButtonElement>(`#mcp-${kind}-tab`)!.click();
  await flush();
  return root.querySelector<HTMLElement>(`#mcp-${kind}-panel`)!;
}
function scmButton(root: ParentNode, text: string) {
  const button = [...root.querySelectorAll('button')].find(
    (item) => item.textContent?.trim() === text && !item.closest('dialog:not([open])'),
  );
  if (!button) throw new Error(`未找到按钮：${text}`);
  return button;
}
async function clickScm(root: ParentNode, text: string) {
  scmButton(root, text).click();
  await flush();
}
async function checkRemovalDismissal(view: HTMLElement, operation: '删除' | '清空记录') {
  const clearing = operation === '清空记录';
  const trigger = scmButton(view, operation);
  expect(trigger.classList.contains('danger')).toBe(true);
  for (const method of ['escape', 'button']) {
    trigger.click();
    await flush();
    const dialog = view.querySelector<HTMLDialogElement>('dialog[open][role="alertdialog"]')!;
    expect(dialog.getAttribute('aria-label')).toBe(clearing ? '确认清空记录' : '确认删除执行记录');
    expect(dialog.textContent).toMatch(
      clearing ? /清空全部.*记录后无法恢复/ : /删除这条执行记录后无法恢复/,
    );
    expect(scmButton(dialog, clearing ? '确认清空' : '确认删除').classList.contains('danger')).toBe(
      true,
    );
    expect(document.activeElement).toBe(scmButton(dialog, '取消'));
    if (method === 'escape') dialog.dispatchEvent(new Event('cancel', { cancelable: true }));
    else scmButton(dialog, '取消').click();
    await flush();
    expect(dialog.open).toBe(false);
    expect(document.activeElement).toBe(trigger);
  }
}
async function toggleScm(row: HTMLDetailsElement, open = true) {
  row.open = open;
  row.dispatchEvent(new Event('toggle'));
  await flush();
}
it('SCM 记录按当前页签读取，刷新区分失败、空记录和摘要', async () => {
  const timestamp = 1700000000000;
  const summary = {
    operation: 'scan',
    source: 'mcp',
    status: 'partial',
    totalMatches: 0,
    targetCount: 2,
    successCount: 1,
    failureCount: 1,
    failedTargetIds: ['target-2'] as string[],
    truncated: true,
    raw: 'private log payload',
  } as const;
  const logMeta = {
    operation: 'scan',
    source: 'mcp',
    status: 'partial',
    moduleId: 'm-2',
    moduleName: '网关服务',
  } as const;
  const removal = {
    operation: 'removeModule',
    source: 'desktop',
    status: 'success',
    projectId: '42',
    moduleId: '7',
  } as const;
  const update = {
    operation: 'update',
    source: 'mcp',
    status: 'success',
    projectName: '仅有项目名',
  } as const;
  vi.mocked(api.scmExecutionDetail)
    .mockResolvedValueOnce({ ...summary, ...logMeta })
    .mockResolvedValueOnce(removal)
    .mockResolvedValueOnce({
      ...update,
      submittedFields: ['name', 'details', 'branchSuffix', 'user', 'authors', 'projectType'],
    });
  vi.mocked(api.scmExecutionHistory)
    .mockResolvedValueOnce([{ id: 'l', timestamp, summary: logMeta }])
    .mockRejectedValueOnce(new Error('private endpoint'))
    .mockResolvedValueOnce([])
    .mockResolvedValueOnce([
      { id: 'p', timestamp, summary: removal },
      { id: 'update', timestamp, summary: update },
    ]);
  const panel = mount();
  try {
    await flush();
    expect(api.scmExecutionHistory).not.toHaveBeenCalled();
    expect(api.scmHistoryLimit).not.toHaveBeenCalled();
    const log = await openScmTab(panel.root, 'log');
    const row = log.querySelector('details')!;
    for (const text of ['扫描日志', 'm-2', '网关服务'])
      expect(row.querySelector('summary')?.textContent).toContain(text);
    expect(row.textContent).not.toContain('target-2');
    expect(api.scmExecutionDetail).not.toHaveBeenCalled();
    await toggleScm(row);
    expect(api.scmExecutionDetail).toHaveBeenCalledExactlyOnceWith('log', 'l');
    for (const text of [
      '扫描日志',
      'MCP',
      '部分成功',
      '匹配 0',
      '目标 2',
      '成功 1',
      '失败 1',
      '失败实例 ID target-2',
      '匹配数仅统计成功实例',
      '结果已截断',
    ])
      expect(log.textContent).toContain(text);
    expect(log.querySelector('time')?.dateTime).toBe(new Date(timestamp).toISOString());
    expect(log.textContent).not.toContain('private log payload');
    await clickScm(log, '刷新记录');
    expect(log.querySelector('[role=alert]')?.textContent).toContain('读取记录失败');
    expect(log.textContent).not.toMatch(/private endpoint|暂无|扫描日志/);
    await clickScm(log, '刷新记录');
    expect(log.textContent).toContain('暂无 SCM 生产日志查询记录');
    expect(log.querySelector('[role=alert]')).toBeNull();
    const project = await openScmTab(panel.root, 'project');
    const [legacy, named] = project.querySelectorAll('details');
    expect(legacy.querySelector('summary')!.textContent).toMatch(/42/);
    expect(legacy.querySelector('summary')!.textContent).not.toContain('模块 ID');
    expect(named.querySelector('summary')!.textContent).toContain('仅有项目名');
    expect(project.textContent).not.toMatch(/undefined|null/);
    await toggleScm(legacy);
    await toggleScm(named);
    for (const text of [
      '解除模块关联',
      '桌面端',
      '成功',
      '项目 ID 42',
      '模块 ID 7',
      '提交字段 名称、说明、分支后缀、主负责人、负责人、项目类型',
    ])
      expect(project.textContent).toContain(text);
    expect(project.textContent).not.toContain('未发生变更');
    expect(vi.mocked(api.scmExecutionHistory).mock.calls).toEqual([
      ['log'],
      ['log'],
      ['log'],
      ['project'],
    ]);
    expect(api.sqlpadExecutionHistory).not.toHaveBeenCalled();
  } finally {
    panel.dispose();
  }
});

it('日志摘要仅展示关键词，展开后按原文呈现本机保存的样本', async () => {
  const keyword = '订单'.repeat(60);
  const logLines = ['  <em>订单</em>', 'x'.repeat(5000)];
  const summary = { operation: 'scan', source: 'mcp', status: 'success', keyword } as const;
  vi.mocked(api.scmExecutionHistory).mockResolvedValue([{ id: 'sample', timestamp: 1, summary }]);
  vi.mocked(api.scmExecutionDetail).mockResolvedValue({
    ...summary,
    logLines,
    returnedLines: 5,
    historyTruncated: true,
    targetCount: 10,
    targetIds: ['A', 'B'],
    failedTargetIds: ['B'],
    targetIps: ['192.0.2.1', '2001:db8::2'],
    failedTargetIps: ['2001:db8::2'],
  });
  const panel = mount();
  try {
    await flush();
    const log = await openScmTab(panel.root, 'log');
    const row = log.querySelector('details')!;
    expect(log.textContent).toContain('关键词和日志样本保存在本机，可能含有业务数据');
    expect(row.querySelector('summary')?.textContent).toContain(keyword);
    expect(row.querySelector('pre')).toBeNull();
    expect(api.scmExecutionDetail).not.toHaveBeenCalled();
    await toggleScm(row);
    expect(row.querySelector('.detail-keyword')?.textContent).toContain(keyword);
    expect(row.querySelector('pre')?.textContent).toBe(logLines.join('\n'));
    expect(row.querySelector('em')).toBeNull();
    expect(row.textContent).toContain('查询返回 5 行 · 本机已保存 2 行');
    expect(row.textContent).toContain('本机日志样本已截断');
    expect(row.textContent).not.toContain('查询结果已截断');
    expect(row.textContent).toContain('目标 10');
    expect(row.textContent).toContain('实例 IP 192.0.2.1、2001:db8::2');
    expect(row.textContent).toContain('失败实例 IP 2001:db8::2');
    expect(row.textContent).not.toContain('实例 ID');
    expect(row.querySelector('details')?.open).toBe(false);
  } finally {
    panel.dispose();
  }
});

it.each([
  { status: 'success', totalMatches: 23, returnedLines: 0, logLines: [] },
  { status: 'failure', totalMatches: 0 },
  { status: 'success', returnedLines: 8 },
] satisfies Partial<ScmHistoryDetail>[])(
  '缺少正文时保留已知查询信息 $status $returnedLines',
  async (fields) => {
    const summary = { operation: 'scan', source: 'mcp', status: fields.status } as const;
    vi.mocked(api.scmExecutionHistory).mockResolvedValue([{ id: 'empty', timestamp: 1, summary }]);
    vi.mocked(api.scmExecutionDetail).mockResolvedValue({ ...summary, ...fields });
    const panel = mount();
    try {
      await flush();
      const log = await openScmTab(panel.root, 'log');
      const row = log.querySelector('details')!;
      await toggleScm(row);
      expect(row.textContent).toContain('未保存日志正文');
      expect(row.textContent).not.toMatch(/无匹配|累计匹配 0/);
      if (fields.status === 'failure') expect(row.textContent).toContain('查询失败');
      if (fields.returnedLines != null)
        expect(row.textContent).toContain(`查询返回 ${fields.returnedLines} 行`);
      if (fields.totalMatches === 23) expect(row.textContent).toContain('累计匹配 23');
    } finally {
      panel.dispose();
    }
  },
);

it('项目历史区分已确认的差异和提交字段，解除记录优先展示模块名', async () => {
  const base = { operation: 'update', source: 'mcp' } as const;
  const changes = [
    { field: 'details', before: '', after: '说明第一行\n说明第二行' },
    { field: 'modules', before: '旧模块、保留模块', after: '保留模块、新模块' },
    { field: 'addModuleIds', before: '', after: '新模块' },
    { field: 'removeModuleIds', before: '旧模块', after: '' },
  ];
  const moduleName = 'module-with-long-name-'.repeat(6);
  const records = [
    ...(['success', 'partial', 'failure', 'unknown'] as const).map((status) => ({
      id: status,
      timestamp: 0,
      summary: { ...base, submittedFields: ['name', 'details'], status, changes },
    })),
    {
      id: 'empty',
      timestamp: 0,
      summary: { operation: 'update', source: 'desktop', status: 'success', changes: [] },
    },
    {
      id: 'remove',
      timestamp: 0,
      summary: {
        operation: 'removeModule',
        source: 'mcp',
        status: 'success',
        moduleId: '12345',
        moduleName,
      },
    },
  ] satisfies { id: string; timestamp: number; summary: ScmHistoryDetail }[];
  vi.mocked(api.scmExecutionHistory).mockResolvedValueOnce(
    records.map(({ id, timestamp, summary }) => {
      const { operation, status, source, moduleName, moduleId } = summary as ScmHistoryDetail;
      return { id, timestamp, summary: { operation, status, source, moduleName, moduleId } };
    }),
  );
  for (const record of records)
    vi.mocked(api.scmExecutionDetail).mockResolvedValueOnce(record.summary);
  const panel = mount();
  try {
    const project = await openScmTab(panel.root, 'project');
    const rows = [...project.querySelectorAll('details')];
    expect(rows).toHaveLength(records.length);
    expect(project.textContent).not.toContain('新模块');
    for (const row of rows) await toggleScm(row);
    expect(vi.mocked(api.scmExecutionDetail).mock.calls).toEqual(
      records.map(({ id }) => ['project', id]),
    );
    const [success, ...others] = rows;
    expect([...success.querySelectorAll('dt')].map((item) => item.textContent)).toEqual([
      '说明',
      '关联模块',
      '新增关联模块',
      '解除关联模块',
    ]);
    expect([...success.querySelectorAll('dd')].map((item) => item.textContent)).toEqual([
      '变更前（空）',
      '变更后说明第一行\n说明第二行',
      '变更前旧模块、保留模块',
      '变更后保留模块、新模块',
      '变更前（空）',
      '变更后新模块',
      '变更前旧模块',
      '变更后（空）',
    ]);
    expect(success.textContent).not.toContain('提交字段');
    for (const record of [others[0], others[2]]) {
      expect(record.textContent).toContain('已确认的变更，其余以 SCM 为准');
      expect(record.textContent).toContain('新模块');
      expect(record.textContent).not.toContain('未发生变更');
    }
    expect(others[1].textContent).toContain('提交字段 名称、说明');
    expect(others[1].textContent).not.toMatch(/变更前|变更后|未发生变更|新模块/);
    expect(others[3].textContent).toContain('未发生变更');
    expect(others[4].textContent).toContain(moduleName);
    expect(others[4].textContent).not.toContain('12345');
  } finally {
    panel.dispose();
  }
});

it.each(['log', 'project'] as const)(
  '%s 页签独立保存上限，确认删除或清空后刷新且重置展开行',
  async (kind) => {
    const summary = {
      operation: kind === 'log' ? 'scan' : 'update',
      source: 'mcp',
      status: 'success',
    } as const;
    const rows = ['one', 'two'].map((id) => ({ id, timestamp: 1, summary }));
    const history = vi.mocked(api.scmExecutionHistory);
    history
      .mockResolvedValueOnce(rows)
      .mockResolvedValueOnce(rows)
      .mockResolvedValueOnce(rows)
      .mockResolvedValueOnce([rows[1]])
      .mockResolvedValueOnce([]);
    vi.mocked(api.scmExecutionDetail).mockResolvedValue(summary);
    vi.mocked(api.scmHistoryLimit).mockResolvedValueOnce(kind === 'log' ? 31 : 79);
    vi.mocked(api.scmSetHistoryLimit).mockResolvedValueOnce(2);
    const panel = mount();
    try {
      const view = await openScmTab(panel.root, kind);
      const input = view.querySelector<HTMLInputElement>('input[type=number]')!;
      expect(input.value).toBe(kind === 'log' ? '31' : '79');
      for (const value of ['', '0', '1.5', '10001']) {
        await change(view, 'input[type=number]', value);
        expect(scmButton(view, '保存上限').disabled).toBe(true);
      }
      await change(view, 'input[type=number]', '10000');
      expect(scmButton(view, '保存上限').disabled).toBe(false);
      await change(view, 'input[type=number]', '2');
      const expandSurvivor = () => toggleScm(view.querySelectorAll('details')[1]);
      const expectReset = (count: number) => {
        expect(view.querySelector('details[open]')).toBeNull();
        expect(api.scmExecutionDetail).toHaveBeenCalledTimes(count);
      };
      await expandSurvivor();
      await clickScm(view, '刷新记录');
      expectReset(1);
      await expandSurvivor();
      await change(view, 'input[type=number]', '2');
      await clickScm(view, '保存上限');
      expect(api.scmSetHistoryLimit).toHaveBeenCalledExactlyOnceWith(kind, 2);
      expectReset(2);
      await expandSurvivor();
      await checkRemovalDismissal(view, '删除');
      await checkRemovalDismissal(view, '清空记录');
      expect(api.scmDeleteExecution).not.toHaveBeenCalled();
      expect(api.scmClearHistory).not.toHaveBeenCalled();
      for (const [trigger, confirm, command] of [
        ['删除', '确认删除', api.scmDeleteExecution],
        ['清空记录', '确认清空', api.scmClearHistory],
      ] as const) {
        await clickScm(view, trigger);
        await clickScm(view, '取消');
        expect(command).not.toHaveBeenCalled();
        await clickScm(view, trigger);
        expect(command).not.toHaveBeenCalled();
        scmButton(view, confirm).click();
        await clickScm(view, confirm);
        await vi.waitFor(() => expect(view.querySelector('dialog[open]')).toBeNull());
        expect(document.activeElement).toBe(scmButton(view, '刷新记录'));
        if (trigger === '删除') {
          expect(command).toHaveBeenCalledExactlyOnceWith(kind, 'one');
          expect(view.querySelectorAll('details')).toHaveLength(1);
          expectReset(3);
          await toggleScm(view.querySelector('details')!);
          expect(api.scmExecutionDetail).toHaveBeenCalledTimes(4);
        } else {
          expect(command).toHaveBeenCalledExactlyOnceWith(kind);
        }
      }
      expect(history.mock.calls).toEqual(Array.from({ length: 5 }, () => [kind]));
      expect(view.querySelector('details')).toBeNull();
      expect(scmButton(view, '清空记录').disabled).toBe(true);
      expect(api.sqlpadSetHistoryLimit).not.toHaveBeenCalled();
    } finally {
      panel.dispose();
    }
  },
);

it('详情读取失败可重试；请求中的行不会重复读取，切换后迟到的详情不污染同 ID 行', async () => {
  const log = { operation: 'scan', source: 'mcp', status: 'success' } as const;
  const project = { operation: 'removeModule', source: 'desktop', status: 'success' } as const;
  const record = { id: 'same', timestamp: 1 };
  vi.mocked(api.scmExecutionHistory)
    .mockResolvedValueOnce([{ ...record, summary: log }])
    .mockResolvedValueOnce([{ ...record, summary: project }]);
  vi.mocked(api.scmHistoryLimit).mockResolvedValueOnce(7).mockResolvedValueOnce(87);
  let resolveDetail!: (value: ScmHistoryDetail) => void;
  vi.mocked(api.scmExecutionDetail)
    .mockRejectedValueOnce(new Error('private endpoint'))
    .mockReturnValueOnce(
      new Promise((resolve) => {
        resolveDetail = resolve;
      }),
    )
    .mockResolvedValueOnce({ ...project, removedCount: 9 });
  const panel = mount();
  try {
    const logView = await openScmTab(panel.root, 'log');
    const row = logView.querySelector('details')!;
    await toggleScm(row);
    expect(row.textContent).toMatch(/失败/);
    expect(row.textContent).not.toContain('private endpoint');
    const retry = [...row.querySelectorAll('button')].find((button) =>
      button.textContent?.includes('重试'),
    )!;
    retry.click();
    await flush();
    await toggleScm(row, false);
    await toggleScm(row);
    expect(api.scmExecutionDetail).toHaveBeenCalledTimes(2);
    const view = await openScmTab(panel.root, 'project');
    expect(view.querySelector<HTMLInputElement>('input[type=number]')!.value).toBe('87');
    const current = view.querySelector('details')!;
    await toggleScm(current);
    resolveDetail({ ...log, targetIds: ['old-log-only'] });
    await flush();
    expect(current.textContent).toContain('已移除 9');
    expect(view.textContent).not.toContain('old-log-only');
    await toggleScm(current, false);
    await toggleScm(current);
    expect(vi.mocked(api.scmExecutionDetail).mock.calls).toEqual([
      ['log', 'same'],
      ['log', 'same'],
      ['project', 'same'],
    ]);
    expect(vi.mocked(api.scmHistoryLimit).mock.calls).toEqual([['log'], ['project']]);
  } finally {
    panel.dispose();
  }
});

it('读取上限失败可重试；写入失败保留记录且不暴露底层错误', async () => {
  const failure = new Error('private endpoint');
  const summary = {
    operation: 'scan',
    source: 'mcp',
    status: 'success',
    moduleId: 'legacy-module',
  } as const;
  vi.mocked(api.scmExecutionHistory).mockResolvedValueOnce([{ id: 'old', timestamp: 1, summary }]);
  vi.mocked(api.scmHistoryLimit).mockRejectedValueOnce(failure).mockResolvedValueOnce(30);
  vi.mocked(api.scmSetHistoryLimit).mockRejectedValueOnce(failure);
  vi.mocked(api.scmDeleteExecution).mockRejectedValueOnce(failure);
  vi.mocked(api.scmClearHistory).mockRejectedValueOnce(failure);
  const panel = mount();
  try {
    const view = await openScmTab(panel.root, 'log');
    const input = view.querySelector<HTMLInputElement>('input[type=number]')!;
    expect(input.disabled).toBe(true);
    expect(view.querySelector('summary')!.textContent).toContain('legacy-module');
    expect(view.querySelector('summary')!.textContent).not.toMatch(/undefined|null/);
    await clickScm(view, '重试');
    expect(input.value).toBe('30');
    await change(view, 'input[type=number]', '8');
    for (const [buttons, error] of [
      [['保存上限'], '保存保留上限失败'],
      [['删除', '确认删除'], '删除执行记录失败'],
      [['清空记录', '确认清空'], '清空执行记录失败'],
    ] as const) {
      for (const text of buttons) await clickScm(view, text);
      expect(view.querySelector('[role=alert]')?.textContent).toContain(error);
      expect(view.textContent).not.toContain('private endpoint');
      expect(view.querySelectorAll('details')).toHaveLength(1);
    }
  } finally {
    panel.dispose();
  }
});

it('写入期间切换页签再返回，显示写入后的上限和记录，不串改另一类历史', async () => {
  const base = {
    operation: 'update',
    source: 'mcp',
    status: 'success',
    projectId: 'p-31',
  } as const;
  let limit = 31;
  let finish!: () => void;
  vi.mocked(api.scmSetHistoryLimit).mockImplementationOnce(
    (_kind, next) =>
      new Promise((resolve) => {
        finish = () => {
          limit = next;
          resolve(next);
        };
      }),
  );
  vi.mocked(api.scmHistoryLimit).mockImplementation(async (kind) =>
    kind === 'project' ? limit : 72,
  );
  vi.mocked(api.scmExecutionHistory).mockImplementation(async (kind) =>
    kind === 'project'
      ? [{ id: 'project-1', timestamp: 1, summary: { ...base, projectName: `项目-${limit}` } }]
      : [],
  );
  const panel = mount();
  try {
    let view = await openScmTab(panel.root, 'project');
    await change(view, 'input[type=number]', '15');
    await clickScm(view, '保存上限');
    expect(scmButton(view, '保存上限').disabled).toBe(true);
    const log = await openScmTab(panel.root, 'log');
    expect(log.querySelector<HTMLInputElement>('input[type=number]')!.value).toBe('72');
    expect(log.querySelector('details')).toBeNull();
    view = await openScmTab(panel.root, 'project');
    finish();
    await vi.waitFor(() => {
      expect(view.querySelector<HTMLInputElement>('input[type=number]')!.value).toBe('15');
      const summary = view.querySelector('summary')?.textContent;
      expect(summary).toContain('p-31');
      expect(summary).toContain('项目-15');
    });
    expect(api.scmSetHistoryLimit).toHaveBeenCalledExactlyOnceWith('project', 15);
  } finally {
    panel.dispose();
    vi.mocked(api.scmHistoryLimit).mockReset().mockResolvedValue(100);
    vi.mocked(api.scmExecutionHistory).mockReset();
  }
});

it('打开执行记录才加载 SQL 和结果，刷新可区分失败与空记录', async () => {
  const base = {
    id: 'one',
    startedAt: 1700000000000,
    tool: 'prod_db_query_readonly',
    connection: '只读连接',
    hasResult: true,
  };
  const sql = 'SELECT label FROM demo';
  vi.mocked(api.sqlpadExecutionDetail)
    .mockRejectedValueOnce(new Error('private endpoint'))
    .mockResolvedValueOnce({
      sql,
      result: { rows: [{ label: '<script>sample</script>' }] },
      error: null,
    })
    .mockResolvedValueOnce({ sql, result: null, error: '查询超时' });
  vi.mocked(api.sqlpadExecutionHistory)
    .mockResolvedValueOnce([base, { ...base, id: 'two', hasResult: false }])
    .mockRejectedValueOnce(new Error('private endpoint'))
    .mockResolvedValueOnce([]);
  const panel = mount();
  try {
    [...panel.root.querySelectorAll('nav button')]
      .find((button) => button.textContent?.trim() === '连接与工具')!
      .dispatchEvent(new Event('click'));
    await flush();
    expect(api.sqlpadExecutionHistory).not.toHaveBeenCalled();
    panel.root.querySelector<HTMLButtonElement>('#mcp-history-tab')!.click();
    await flush();
    const history = panel.root.querySelector<HTMLElement>('#mcp-history-panel')!;
    expect(api.sqlpadExecutionDetail).not.toHaveBeenCalled();
    expect(history.textContent).not.toContain(sql);
    expect(
      [...history.querySelectorAll('.record-status')].map((el) => el.textContent?.trim()),
    ).toEqual(['已返回结果', '未取得结果']);
    const rows = history.querySelectorAll('details');
    for (const row of rows) {
      row.open = true;
      row.dispatchEvent(new Event('toggle'));
      await flush();
      if (row === rows[0]) {
        expect(row.textContent).toContain('读取详情失败');
        expect(row.textContent).not.toContain('private endpoint');
        row.querySelector('button')!.click();
        await flush();
      }
    }
    expect(vi.mocked(api.sqlpadExecutionDetail).mock.calls).toEqual([['one'], ['one'], ['two']]);
    for (const text of [base.tool, base.connection, sql, '<script>sample</script>', '查询超时'])
      expect(history.textContent).toContain(text);
    expect(history.querySelector('script')).toBeNull();
    history.querySelector('button')!.click();
    await flush();
    expect(history.querySelector('[role=alert]')?.textContent).toContain('读取执行记录失败');
    expect(history.textContent).not.toContain('private endpoint');
    history.querySelector('button')!.click();
    await flush();
    expect(history.textContent).toContain('暂无执行记录');
    expect(history.textContent).not.toContain(sql);
  } finally {
    panel.dispose();
  }
});

it('校验并保存保留上限，删除和清空都需要再次确认', async () => {
  const first = { id: 'one', startedAt: 1, tool: 'query', connection: 'first', hasResult: true };
  const second = { ...first, id: 'two', connection: 'second' };
  vi.mocked(api.sqlpadExecutionHistory)
    .mockResolvedValueOnce([first, second])
    .mockResolvedValueOnce([first])
    .mockResolvedValueOnce([second])
    .mockResolvedValueOnce([]);
  vi.mocked(api.sqlpadHistoryLimit).mockRejectedValueOnce(new Error('private endpoint'));
  vi.mocked(api.sqlpadSetHistoryLimit)
    .mockRejectedValueOnce(new Error('private endpoint'))
    .mockResolvedValueOnce(1);
  vi.mocked(api.sqlpadDeleteExecution)
    .mockRejectedValueOnce(new Error('private endpoint'))
    .mockResolvedValueOnce();
  vi.mocked(api.sqlpadClearHistory)
    .mockRejectedValueOnce(new Error('private endpoint'))
    .mockResolvedValueOnce();
  const panel = mount();
  const button = (text: string) => scmButton(panel.root, text);
  const click = (text: string) => clickScm(panel.root, text);
  try {
    await click('连接与工具');
    panel.root.querySelector<HTMLButtonElement>('#mcp-history-tab')!.click();
    await flush();
    const selector = 'input[aria-label="历史保留上限"]';
    const field = panel.root.querySelector<HTMLInputElement>(selector)!;
    expect(field.disabled).toBe(true);
    await click('重试');
    expect(field.value).toBe('100');
    for (const value of ['', '0', '1.5', '10001']) {
      await change(panel.root, selector, value);
      expect(button('保存上限').disabled).toBe(true);
    }
    await change(panel.root, selector, '10000');
    expect(button('保存上限').disabled).toBe(false);
    await change(panel.root, selector, '1');
    expect(panel.root.textContent).toContain('清理超出的最旧记录');
    await click('保存上限');
    expect(panel.root.textContent).toContain('保存保留上限失败');
    await click('保存上限');
    expect(api.sqlpadSetHistoryLimit).toHaveBeenCalledWith(1);
    expect(panel.root.querySelectorAll('.history-row')).toHaveLength(1);
    await checkRemovalDismissal(panel.root, '删除');
    await checkRemovalDismissal(panel.root, '清空记录');
    expect(api.sqlpadDeleteExecution).not.toHaveBeenCalled();
    expect(api.sqlpadClearHistory).not.toHaveBeenCalled();
    for (const [trigger, confirm, command, error] of [
      ['删除', '确认删除', api.sqlpadDeleteExecution, '删除执行记录失败'],
      ['清空记录', '确认清空', api.sqlpadClearHistory, '清空执行记录失败'],
    ] as const) {
      await click(trigger);
      await click('取消');
      expect(command).not.toHaveBeenCalled();
      await click(trigger);
      await click(confirm);
      expect(panel.root.textContent).toContain(error);
      expect(document.activeElement).toBe(button(trigger));
      await click(trigger);
      button(confirm).click();
      await click(confirm);
      expect(command).toHaveBeenCalledTimes(2);
      await vi.waitFor(() => expect(panel.root.querySelector('dialog[open]')).toBeNull());
      expect(document.activeElement).toBe(button('刷新记录'));
    }
    expect(api.sqlpadDeleteExecution).toHaveBeenCalledWith('one');
    expect(panel.root.textContent).toContain('暂无执行记录');
    expect(panel.root.textContent).not.toContain('private endpoint');
    expect(button('清空记录').disabled).toBe(true);
  } finally {
    panel.dispose();
  }
});

it('MySQL 历史独立加载，按列位置展示查询结果、写入结果和失败信息，且不能重跑', async () => {
  const summary = {
    id: 'mysql-read',
    startedAt: 1700000000000,
    tool: 'mysql_execute',
    connection: '直连 · demo',
    canRerun: true, // 即使后端误设，也不可在 MySQL 历史中重跑。
    hasResult: true,
  };
  vi.mocked(api.mysqlExecutionHistory).mockResolvedValueOnce([
    summary,
    { ...summary, id: 'mysql-write' },
    { ...summary, id: 'mysql-failed', hasResult: false },
  ]);
  vi.mocked(api.mysqlExecutionDetail)
    .mockResolvedValueOnce({
      sql: 'SELECT label, alias AS label, active FROM demo',
      result: {
        columns: [
          { name: 'label', type: 'VARCHAR' },
          { name: 'label', type: 'VARCHAR' },
          { name: 'active', type: 'BOOLEAN' },
        ],
        rows: [['<script>sample</script>', null, false]],
        truncated: true,
      },
      error: null,
    })
    .mockResolvedValueOnce({
      sql: 'UPDATE demo SET active = FALSE WHERE id = 42',
      result: { affectedRows: 0, lastInsertId: '9007199254740993' },
      error: null,
    })
    .mockResolvedValueOnce({
      sql: 'DELETE FROM demo WHERE id = 42',
      result: null,
      error: '写入失败',
    });
  const panel = mount();
  try {
    expect(api.mysqlExecutionHistory).not.toHaveBeenCalled();
    expect(api.mysqlHistoryLimit).not.toHaveBeenCalled();
    panel.root.querySelector<HTMLButtonElement>('#mcp-mysql-history-tab')!.click();
    await flush();
    const history = panel.root.querySelector<HTMLElement>('#mcp-mysql-history-panel')!;
    expect(history.textContent).toContain('本机保存');
    expect(history.textContent).toContain('业务数据');
    expect(history.textContent).toContain(summary.connection);
    expect(history.textContent).not.toContain('重新执行');
    expect(api.sqlpadExecutionHistory).not.toHaveBeenCalled();
    expect(api.mysqlExecutionDetail).not.toHaveBeenCalled();
    expect(api.mysqlHistoryLimit).toHaveBeenCalledOnce();
    const [read, write, failed] = Array.from(history.querySelectorAll('details'));
    for (const row of [read, write, failed]) {
      row.open = true;
      row.dispatchEvent(new Event('toggle'));
      await flush();
    }
    expect(vi.mocked(api.mysqlExecutionDetail).mock.calls).toEqual([
      ['mysql-read'],
      ['mysql-write'],
      ['mysql-failed'],
    ]);
    expect(api.sqlpadExecutionDetail).not.toHaveBeenCalled();
    expect([...read.querySelectorAll('th')].map((th) => th.textContent)).toEqual([
      'label',
      'label',
      'active',
    ]);
    expect([...read.querySelectorAll('td')].map((td) => td.textContent)).toEqual([
      '<script>sample</script>',
      'NULL',
      'false',
    ]);
    expect(read.querySelector('script')).toBeNull();
    expect(read.textContent).toContain('结果已截断');
    expect(write.textContent).toContain('影响行数：0');
    expect(write.textContent).toContain('9007199254740993');
    expect(failed.textContent).toContain('写入失败');
  } finally {
    panel.dispose();
  }
});

it('MySQL 历史刷新、保留上限、删除和清空只操作 MySQL 记录', async () => {
  const first = {
    id: 'mysql-1',
    startedAt: 1,
    tool: 'mysql_execute',
    connection: '直连',
    hasResult: true,
  };
  const second = { ...first, id: 'mysql-2' };
  vi.mocked(api.mysqlExecutionHistory)
    .mockResolvedValueOnce([first])
    .mockResolvedValueOnce([first, second])
    .mockResolvedValueOnce([first, second])
    .mockResolvedValueOnce([second])
    .mockResolvedValueOnce([]);
  vi.mocked(api.mysqlExecutionDetail)
    .mockResolvedValueOnce({ sql: 'SELECT 1', result: null, error: '尚未取得执行结果' })
    .mockResolvedValueOnce({
      sql: 'SELECT 1',
      result: { columns: [{ name: 'value', type: 'INT' }], rows: [] },
      error: null,
    });
  vi.mocked(api.mysqlSetHistoryLimit).mockResolvedValueOnce(20);
  vi.mocked(api.mysqlDeleteExecution).mockResolvedValueOnce();
  vi.mocked(api.mysqlClearHistory).mockResolvedValueOnce();
  const panel = mount();
  try {
    panel.root.querySelector<HTMLButtonElement>('#mcp-mysql-history-tab')!.click();
    await flush();
    const history = panel.root.querySelector<HTMLElement>('#mcp-mysql-history-panel')!;
    const expandFirst = async () => {
      const row = history.querySelector('details')!;
      row.open = true;
      row.dispatchEvent(new Event('toggle'));
      await flush();
    };
    await expandFirst();
    expect(history.textContent).toContain('尚未取得执行结果');
    await clickScm(history, '刷新记录');
    expect(history.querySelectorAll('.history-row')).toHaveLength(2);
    expect(history.textContent).not.toContain('尚未取得执行结果');
    await expandFirst();
    expect(history.textContent).toContain('没有返回数据行');
    await change(history, 'input[type=number]', '20');
    await clickScm(history, '保存上限');
    expect(api.mysqlSetHistoryLimit).toHaveBeenCalledExactlyOnceWith(20);
    expect(history.querySelector<HTMLInputElement>('input[type=number]')!.value).toBe('20');
    await clickScm(history, '删除');
    expect(api.mysqlDeleteExecution).not.toHaveBeenCalled();
    await clickScm(history, '确认删除');
    expect(api.mysqlDeleteExecution).toHaveBeenCalledExactlyOnceWith('mysql-1');
    expect(history.querySelectorAll('.history-row')).toHaveLength(1);
    await checkRemovalDismissal(history, '清空记录');
    await clickScm(history, '清空记录');
    expect(api.mysqlClearHistory).not.toHaveBeenCalled();
    await clickScm(history, '确认清空');
    expect(api.mysqlClearHistory).toHaveBeenCalledOnce();
    expect(history.textContent).toContain('暂无执行记录');
    expect(api.sqlpadSetHistoryLimit).not.toHaveBeenCalled();
    expect(api.sqlpadDeleteExecution).not.toHaveBeenCalled();
    expect(api.sqlpadClearHistory).not.toHaveBeenCalled();
  } finally {
    panel.dispose();
  }
});

it('设置分类包含使用帮助，点击后在设置内展示帮助内容', async () => {
  const panel = mount();
  try {
    const nav = panel.root.querySelector('nav[aria-label="设置分类"]')!;
    const help = [...nav.querySelectorAll('button')].find(
      (button) => button.textContent?.trim() === '使用帮助',
    )!;
    expect(panel.root.querySelector('[aria-label="帮助分类"]')).toBeNull();
    help.click();
    await flush();
    expect(help.getAttribute('aria-current')).toBe('page');
    expect(panel.root.querySelector('[aria-label="帮助分类"]')).not.toBeNull();
    expect(panel.root.querySelector('[aria-label="本机 MCP 服务"]')).toBeNull();
  } finally {
    panel.dispose();
  }
});

it('工作台登录入口打开连接与权限并将键盘焦点移到项目 SCM 卡片', async () => {
  const panel = mount(defaultConfig().settings, true);
  try {
    await flush();
    expect(panel.root.querySelector('nav [aria-current="page"]')?.textContent).toContain(
      '连接与工具',
    );
    expect(panel.root.querySelector('[role="tab"][aria-selected="true"]')?.textContent).toContain(
      '连接与权限',
    );
    expect(document.activeElement?.getAttribute('aria-label')).toBe('项目 SCM 登录');
  } finally {
    panel.dispose();
  }
});
it('Jump 登录只在连接与权限，查询页可返回并聚焦连接卡片', async () => {
  const panel = mount();
  try {
    const connections = panel.root.querySelector('#mcp-connections-panel')!;
    const logs = panel.root.querySelector('#mcp-jump-panel')!;
    await flush();
    expect(connections.querySelector('input[name="host"]')).not.toBeNull();
    expect(connections.querySelector('[aria-label="MCP 查询记录"]')).toBeNull();
    panel.root.querySelector<HTMLButtonElement>('#mcp-jump-tab')!.click();
    await vi.waitFor(() => expect(api.jumpHistory).toHaveBeenCalledOnce());
    expect(logs.querySelector('input[name="host"]')).toBeNull();
    expect(logs.querySelector('[aria-label="MCP 查询记录"]')).not.toBeNull();
    const manual = [...logs.querySelectorAll('button')].find(
      (button) => button.textContent?.trim() === '手动查询',
    );
    expect(manual).toBeDefined();
    manual!.click();
    await vi.waitFor(() => expect(logs.textContent).toContain('前往连接与权限'));
    expect(logs.querySelector('[aria-label="手动查询记录"]')).not.toBeNull();
    const open = [...logs.querySelectorAll('button')].find((button) =>
      button.textContent?.includes('前往连接与权限'),
    );
    open!.click();
    await flush();
    expect(panel.root.querySelector('#mcp-connections-tab')?.getAttribute('aria-selected')).toBe(
      'true',
    );
    expect(document.activeElement?.querySelector('input[name="host"]')).not.toBeNull();
  } finally {
    panel.dispose();
  }
});
it('设置使用独立日志 SCM 凭据，登录和退出均清除旧令牌并刷新 MCP', async () => {
  const disconnected = {
    connected: false,
    baseUrl: null,
    username: null,
    remembered: false,
    message: null,
  };
  vi.mocked(api.scmStatus).mockResolvedValue(disconnected);
  vi.mocked(api.logScmStatus).mockResolvedValue(disconnected);
  vi.mocked(api.logScmLogin).mockResolvedValue({
    ...disconnected,
    connected: true,
    username: 'logs',
  });
  vi.mocked(api.logScmLogout).mockResolvedValue(disconnected);
  vi.mocked(api.logMcpStatus).mockResolvedValue({
    enabled: true,
    endpoint: 'http://localhost/mcp',
  });
  vi.mocked(api.logMcpToken).mockResolvedValue('fixture-session-token');
  const panel = mount();
  try {
    await flush();
    expect(panel.root.querySelector('[aria-label="日志 SCM 登录"]')).not.toBeNull();
    const menu = [...panel.root.querySelectorAll<HTMLButtonElement>('nav button')];
    expect(menu.map((item) => item.textContent?.trim())).toEqual([
      '连接与工具',
      '开发工具',
      '终端命令',
      '配置随你迁移',
      '外观主题',
      '使用帮助',
    ]);
    expect(menu[0].getAttribute('aria-current')).toBe('page');
    const tabs = [...panel.root.querySelectorAll('[role="tab"]')];
    expect(tabs.map((tab) => tab.textContent?.trim())).toEqual([
      '连接与权限',
      '工具目录',
      'SQLPad记录',
      'MySQL直连记录',
      'SCM项目记录',
      'SCM日志记录',
      'Jump日志记录',
    ]);
    expect(tabs[0].getAttribute('aria-selected')).toBe('true');
    expect(api.mcpToolCatalog).not.toHaveBeenCalled();
    expect(api.logMcpToken).not.toHaveBeenCalled();
    const login = panel.root.querySelector<HTMLElement>('[aria-label="日志 SCM 登录"]')!;
    expect(login).toBeTruthy();
    const cards = panel.root.querySelectorAll('#mcp-connections-panel section[aria-label]');
    expect([...cards].map((card) => card.getAttribute('aria-label'))).toEqual([
      '项目 SCM 登录',
      '日志 SCM 登录',
      '生产 SQLPad 数据库',
      'MySQL 直连',
      'Jump 测试日志',
      '本机 MCP 服务',
    ]);
    expect(login.querySelector('input[value="all"]')).toBeTruthy();
    expect(login.querySelector('input[type="checkbox"][aria-label="允许返回日志原文"]')).toBeNull();
    expect(panel.root.textContent).not.toContain('尚未登录或会话已失效');
    expect(panel.root.querySelector('[aria-label="本机 MCP 服务"] .query-options')).toBeNull();
    expect(panel.root.querySelector('[aria-label="生产 SQLPad 数据库"] form')).toBeTruthy();
    expect(api.sqlpadStatus).toHaveBeenCalledOnce();
    expect(api.mysqlDirectStatus).toHaveBeenCalledOnce();
    expect(api.logScmStatus).toHaveBeenCalled();
    await change(login, '[name=baseUrl]', 'https://example.invalid');
    await change(login, '[name=username]', 'logs');
    await change(login, '[name=password]', 'fixture');
    expect(login.querySelector<HTMLInputElement>('[type=checkbox]')!.checked).toBe(true);
    for (const action of ['login', 'logout']) {
      const tokenButton = Array.from(panel.root.querySelectorAll('button')).find(
        (b) => b.textContent?.trim() === '显示令牌',
      );
      // 换账号会重挂连接面板；等本机服务状态加载完再操作。
      await vi.waitFor(() => expect(tokenButton?.disabled).toBe(false));
      tokenButton!.click();
      await flush();
      expect(panel.root.textContent).toContain('fixture-session-token');
      vi.mocked(api.logMcpStatus).mockClear();
      if (action === 'login')
        login.querySelector('form')!.dispatchEvent(new Event('submit', { cancelable: true }));
      else
        Array.from(login.querySelectorAll('button'))
          .find((b) => b.textContent?.trim() === '退出登录')!
          .click();
      await flush();
      expect(panel.root.textContent).not.toContain('fixture-session-token');
      expect(api.logMcpStatus).toHaveBeenCalledOnce();
    }
    expect(api.logScmLogin).toHaveBeenCalledExactlyOnceWith(
      'https://example.invalid',
      'logs',
      'fixture',
      true,
    );
    expect(api.logScmLogout).toHaveBeenCalledOnce();
    expect(api.scmStatus).toHaveBeenCalledOnce();
    expect(api.scmLogin).not.toHaveBeenCalled();
    expect(api.scmLogout).not.toHaveBeenCalled();
  } finally {
    panel.dispose();
  }
});
