// @vitest-environment happy-dom
import { createApp, nextTick } from 'vue';
import { afterEach, expect, it, vi } from 'vitest';
import { invoke } from '@tauri-apps/api/core';
import ScmDeployDialog from './ScmDeployDialog.vue';

vi.mock('@tauri-apps/api/core', () => ({ invoke: vi.fn(), isTauri: () => true }));
const root = document.createElement('div');
let app: ReturnType<typeof createApp>;
async function settle() {
  for (let i = 0; i < 8; i++) await nextTick();
}
async function mount(extra = {}) {
  document.body.append(root);
  app = createApp(ScmDeployDialog, { projectId: '9081', ...extra });
  app.mount(root);
  await settle();
}
function click(text: string) {
  const button = [...root.querySelectorAll('button')].find((b) => b.textContent?.trim() === text);
  expect(button).toBeDefined();
  button!.click();
}
afterEach(() => {
  app.unmount();
  root.remove();
  vi.resetAllMocks();
});
it('默认串行，显式分组后只预检，确认才执行', async () => {
  const modules = ['one', 'two-api'].map((moduleName, i) => ({
    moduleName,
    branch: 'test',
    gitId: String(i),
    environment: '测试',
    canCompile: true,
    canRelease: true,
    canMaven: true,
  }));
  vi.mocked(invoke)
    .mockResolvedValueOnce(null)
    .mockResolvedValueOnce(modules)
    .mockResolvedValueOnce({
      planId: 'p',
      batches: [
        modules.map((m) => ({
          ...m,
          branch: 'confirmed-branch',
          action: m.moduleName.endsWith('-api') ? 'maven' : 'compile-release',
        })),
      ],
    })
    .mockResolvedValueOnce('task')
    .mockResolvedValueOnce({ status: 'success', items: [] });
  await mount();
  for (const input of root.querySelectorAll<HTMLInputElement>('input[type=checkbox]'))
    input.click();
  await settle();
  expect(root.querySelectorAll('.job')).toHaveLength(2);
  expect(root.querySelectorAll('option[value=maven]')).toHaveLength(1);
  expect(
    root.querySelector<HTMLSelectElement>('select[aria-label="two-api 动作"]')?.selectedOptions[0]
      .textContent,
  ).toBe('deploy');
  (root.querySelectorAll('.controls')[1].lastElementChild as HTMLButtonElement).click();
  await settle();
  click('下一步：核对部署计划');
  await settle();
  expect(invoke).toHaveBeenLastCalledWith('scm_deploy_prepare', {
    projectId: '9081',
    batches: [
      modules.map((m) => ({
        moduleName: m.moduleName,
        action: m.moduleName.endsWith('-api') ? 'maven' : 'compile-release',
      })),
    ],
  });
  expect(root.textContent).toContain('confirmed-branch');
  click('确认执行');
  await settle();
  expect(invoke).toHaveBeenCalledWith('scm_deploy_execute', { planId: 'p' });
});
it('从最近失败任务导出对应阶段；不启动或发送至 AI', async () => {
  const item = {
    moduleName: 'one',
    stage: 'release',
    action: 'compile-release',
    status: 'failed',
    message: '超时',
    logUrl: 'https://example.test/log',
  };
  vi.mocked(invoke)
    .mockResolvedValueOnce('id')
    .mockResolvedValueOnce({ status: 'failed', items: [item] })
    .mockResolvedValueOnce([])
    .mockResolvedValueOnce({ status: 'failed', items: [item] })
    .mockResolvedValueOnce({ filePath: '/tmp/test.log' });
  await mount();
  click('查看最近任务');
  await settle();
  expect(root.textContent).toContain(item.logUrl);
  click('导出并复制分析提示');
  await settle();
  expect(invoke).toHaveBeenLastCalledWith('scm_export_task_log', {
    taskId: 'id',
    moduleName: 'one',
    stage: 'release',
  });
  expect(root.querySelector('textarea')?.value).toContain('/tmp/test.log');
  expect(root.textContent).toContain('不会自动发送');
});

it('Maven 日志持续超限时可打开 SCM 项目页并保留人工核实入口', async () => {
  const item = {
    moduleName: 'one-api',
    stage: 'maven',
    action: 'maven',
    status: 'unverified',
    message:
      'Maven deploy 已启动，SCM Maven 日志响应超过 8 MiB 限制，已停止自动读取，请到 SCM 核对结果。',
    projectUrl: 'https://example.test/kpi/project/project?show_type=2&id=9081',
  };
  vi.mocked(invoke)
    .mockResolvedValueOnce('id')
    .mockResolvedValueOnce({ status: 'unverified', items: [item] });
  await mount();
  expect(root.textContent).toContain(item.message);
  expect(root.textContent).toContain(item.projectUrl);
  expect(root.textContent).toContain('人工确认已完成');
  expect(root.textContent).not.toContain('打开日志');
  click('打开 SCM 项目页');
  await settle();
  expect(invoke).toHaveBeenLastCalledWith('scm_deploy_open_log', {
    taskId: 'id',
    moduleName: 'one-api',
    stage: 'maven',
  });
  expect(invoke).not.toHaveBeenCalledWith('scm_deploy_execute', expect.anything());
});

it.each(['running', 'unverified', 'blocked'])(
  '取消 %s 部署后重新打开可以选择服务',
  async (status) => {
    const modules = [
      { moduleName: 'one', gitId: '1', canCompile: true },
      { moduleName: 'two', gitId: '2', canCompile: true },
    ];
    const cancelled = { status: 'cancelled', items: [] };
    vi.mocked(invoke)
      .mockResolvedValueOnce('id')
      .mockResolvedValueOnce({ status, items: [] })
      .mockResolvedValueOnce(cancelled)
      .mockResolvedValueOnce('id')
      .mockResolvedValueOnce(cancelled)
      .mockResolvedValueOnce(modules)
      .mockResolvedValueOnce({
        planId: 'new-plan',
        batches: [[{ ...modules[1], action: 'compile' }]],
      })
      .mockResolvedValueOnce('new-task')
      .mockResolvedValueOnce({ status: 'running', items: [] });
    await mount();
    click('取消部署');
    await settle();
    expect(root.textContent).toContain('已发给 SCM 的操作可能仍在运行');
    expect(invoke).not.toHaveBeenCalledWith('scm_deploy_cancel', expect.anything());
    click('确认取消部署');
    await settle();
    expect(invoke).toHaveBeenCalledWith('scm_deploy_cancel', { taskId: 'id' });
    expect(root.textContent).toContain('已取消');
    expect(root.textContent).toContain('新建计划');
    click('关闭');
    app.unmount();
    await mount();
    expect(root.querySelector('.module-list')?.textContent).toContain('two');
    expect(root.textContent).toContain('查看最近任务');
    root.querySelectorAll<HTMLInputElement>('.module-list input')[1].click();
    await settle();
    click('下一步：核对部署计划');
    await settle();
    expect(invoke).toHaveBeenLastCalledWith('scm_deploy_prepare', {
      projectId: '9081',
      batches: [[{ moduleName: 'two', action: 'compile' }]],
    });
    expect(invoke).not.toHaveBeenCalledWith('scm_deploy_execute', expect.anything());
    click('确认执行');
    await settle();
    expect(invoke).toHaveBeenCalledWith('scm_deploy_execute', { planId: 'new-plan' });
  },
);

it('取消后忽略迟到的执行中状态', async () => {
  let reply!: (value: unknown) => void;
  const stale = new Promise((resolve) => {
    reply = resolve;
  });
  const running = { status: 'running', items: [] };
  vi.mocked(invoke)
    .mockResolvedValueOnce('id')
    .mockResolvedValueOnce(running)
    .mockReturnValueOnce(stale)
    .mockResolvedValueOnce({ status: 'cancelled', items: [] });
  await mount();
  click('刷新状态');
  click('取消部署');
  await settle();
  click('确认取消部署');
  await settle();
  reply(running);
  await settle();
  expect(root.textContent).toContain('已取消');
  expect(root.textContent).not.toContain('执行中');
});

it.each([
  ['重试', 'scm_deploy_retry', {}],
  ['人工确认已完成', 'scm_deploy_confirm', { success: true }],
])('对失败模块执行%s，只操作对应模块', async (button, command, extra) => {
  const items = [
    { moduleName: 'first', status: 'failed', stage: 'release', action: 'compile-release' },
    { moduleName: 'next', status: 'pending', action: 'compile' },
  ];
  vi.mocked(invoke)
    .mockResolvedValueOnce('id')
    .mockResolvedValueOnce({ status: 'blocked', items })
    .mockResolvedValueOnce(undefined)
    .mockResolvedValueOnce({ status: 'running', items: [] });
  await mount();
  expect(root.querySelectorAll('.job')[1].textContent).not.toContain(button);
  click(button);
  await settle();
  expect(invoke).toHaveBeenCalledWith(command, { taskId: 'id', moduleName: 'first', ...extra });
  expect(invoke).not.toHaveBeenCalledWith('scm_deploy_execute', expect.anything());
});

it('Maven 结果待核实时不允许重试，确认失败后才显示重试', async () => {
  const moduleName = 'one-api';
  const item = { moduleName, stage: 'maven', action: 'maven', status: 'unverified' };
  vi.mocked(invoke)
    .mockResolvedValueOnce('id')
    .mockResolvedValueOnce({ status: 'unverified', items: [item] })
    .mockResolvedValueOnce(undefined)
    .mockResolvedValueOnce({ status: 'blocked', items: [{ ...item, status: 'failed' }] });
  await mount();
  const hasRetry = () =>
    [...root.querySelectorAll('button')].some((button) => button.textContent?.trim() === '重试');
  expect(hasRetry()).toBe(false);
  click('确认失败');
  await settle();
  expect(invoke).toHaveBeenCalledWith('scm_deploy_confirm', {
    taskId: 'id',
    moduleName,
    success: false,
  });
  expect(hasRetry()).toBe(true);
  expect(invoke).not.toHaveBeenCalledWith('scm_deploy_retry', expect.anything());
});

it('默认按开发 Git ID 限定候选，保留测试目标并允许展开全部', async () => {
  const modules = ['a', 'b'].map((moduleName, i) => ({
    moduleName,
    gitId: String(i),
    branch: 'test-' + moduleName,
    environment: 'test-ip',
    canCompile: true,
    canRelease: true,
  }));
  vi.mocked(invoke).mockResolvedValueOnce(null).mockResolvedValueOnce(modules);
  await mount({
    developmentId: '14057',
    developmentModules: [{ gitId: '1', moduleName: 'b', branch: 'dev-b' }],
  });
  expect(root.querySelector('.module-list')?.textContent).toContain('test-b');
  expect(root.querySelector('.module-list')?.textContent).not.toContain('test-a');
  expect(root.querySelector<HTMLInputElement>('.module-list input')?.checked).toBe(true);
  expect(root.querySelectorAll('.job')).toHaveLength(1);
  expect(root.querySelector('.step-main')?.textContent).toContain('test-ip');
  expect(root.querySelector('.step-branch')?.textContent).toContain('test-b');
  root.querySelector<HTMLInputElement>('.scope-controls input')?.click();
  await settle();
  expect(root.querySelector('.module-list')?.textContent).toContain('test-a');
});

it('自动将 API 和普通模块各自成批，不加入禁用项，也不因展开全部重新勾选', async () => {
  const modules = ['first', 'first-api', 'locked', 'second-api', 'second', 'extra'].map(
    (moduleName, i) => ({ moduleName, gitId: String(i), canCompile: i !== 2, canRelease: i !== 2 }),
  );
  vi.mocked(invoke).mockResolvedValueOnce(null).mockResolvedValueOnce(modules);
  await mount({ developmentId: '14057', developmentModules: modules.slice(0, -1) });
  const names = () =>
    Array.from(root.querySelectorAll('.job'), (batch) =>
      Array.from(batch.querySelectorAll('.step-main strong'), (e) => e.textContent),
    );
  expect(names()).toEqual([
    ['first-api', 'second-api'],
    ['first', 'second'],
  ]);
  root.querySelector<HTMLInputElement>('.module-list input')?.click();
  await settle();
  root.querySelector<HTMLInputElement>('.scope-controls input')?.click();
  await settle();
  expect(names()).toEqual([['first-api', 'second-api'], ['second']]);
  expect(invoke).not.toHaveBeenCalledWith('scm_deploy_execute', expect.anything());
});

it('箭头仅移动当前模块，跨批后保留其他模块的相对顺序', async () => {
  const modules = ['a-api', 'b-api', 'c', 'd'].map((moduleName, i) => ({
    moduleName,
    gitId: String(i),
    canCompile: true,
    canRelease: true,
  }));
  vi.mocked(invoke).mockResolvedValueOnce(null).mockResolvedValueOnce(modules);
  await mount({ developmentId: '1', developmentModules: modules });
  const names = () =>
    Array.from(root.querySelectorAll('.job'), (b) =>
      Array.from(b.querySelectorAll('.step-main strong'), (n) => n.textContent),
    );
  const arrow = (name: string) =>
    root.querySelector<HTMLButtonElement>(`button[aria-label="${name}"]`)!;
  expect(arrow('上移 a-api').disabled).toBe(true);
  arrow('上移 b-api').click();
  await settle();
  expect(names()).toEqual([
    ['b-api', 'a-api'],
    ['c', 'd'],
  ]);
  arrow('上移 c').click();
  await settle();
  expect(names()).toEqual([['b-api', 'a-api', 'c'], ['d']]);
  arrow('上移 d').click();
  await settle();
  expect(names()).toEqual([['b-api', 'a-api', 'c', 'd']]);
  expect(arrow('下移 d').disabled).toBe(true);
});

it('从计划移除模块会同步取消勾选并清理空批次，不修改 SCM', async () => {
  const modules = ['one-api', 'two', 'three'].map((moduleName, i) => ({
    moduleName,
    gitId: String(i),
    canCompile: true,
  }));
  vi.mocked(invoke).mockResolvedValueOnce(null).mockResolvedValueOnce(modules);
  await mount({ developmentId: '1', developmentModules: modules });
  const calls = vi.mocked(invoke).mock.calls.length;
  for (const name of ['two', 'one-api', 'three']) {
    root.querySelector<HTMLButtonElement>(`button[aria-label="从本次计划移除 ${name}"]`)!.click();
    await settle();
    expect(
      Array.from(root.querySelectorAll('.step-main strong'), (el) => el.textContent),
    ).not.toContain(name);
    const label = Array.from(root.querySelectorAll('.module-list label')).find(
      (el) => el.querySelector('span')?.textContent === name,
    )!;
    expect(label.querySelector('input')?.checked).toBe(false);
  }
  expect(root.querySelectorAll('.job')).toHaveLength(0);
  expect(
    Array.from(root.querySelectorAll('button')).find(
      (b) => b.textContent?.trim() === '下一步：核对部署计划',
    )?.disabled,
  ).toBe(true);
  expect(vi.mocked(invoke).mock.calls).toHaveLength(calls);
});

it('启动被拒绝时直接显示 SCM 原因，不展示日志操作', async () => {
  const message = '启动 Maven deploy 失败：SCM HTTP 200，错误码 500：check_pom_version_start 失败';
  const task = {
    status: 'failed',
    items: [
      {
        moduleName: 'one-api',
        stage: 'maven',
        action: 'maven',
        status: 'failed',
        startFailed: true,
        message,
      },
    ],
  };
  vi.mocked(invoke)
    .mockResolvedValueOnce('task')
    .mockResolvedValueOnce(task)
    .mockResolvedValueOnce([])
    .mockResolvedValueOnce(task);
  await mount();
  click('查看最近任务');
  await settle();
  expect(root.textContent).toContain(message);
  expect(root.textContent).not.toContain('没有可直接打开');
  expect(root.textContent).not.toContain('导出并复制分析提示');
});
