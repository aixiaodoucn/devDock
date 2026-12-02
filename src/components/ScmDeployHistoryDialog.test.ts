// @vitest-environment happy-dom
import { createApp, nextTick } from 'vue';
import { afterEach, expect, it, vi } from 'vitest';
import { invoke } from '@tauri-apps/api/core';
import ScmDeployHistoryDialog from './ScmDeployHistoryDialog.vue';

vi.mock('@tauri-apps/api/core', () => ({ invoke: vi.fn() }));
const root = document.createElement('div');
const onClose = vi.fn();
let app: ReturnType<typeof createApp>;

async function mount() {
  document.body.append(root);
  app = createApp(ScmDeployHistoryDialog, {
    projects: [{ id: '9106', name: '收银中心测试', status: null }],
    onClose,
  });
  app.mount(root);
  await settle();
}

async function settle() {
  for (let i = 0; i < 6; i++) await nextTick();
}

function click(label: string) {
  const button = [...root.querySelectorAll('button')].find(
    (item) => item.textContent?.trim() === label,
  );
  expect(button).toBeDefined();
  button!.click();
}

afterEach(() => {
  app.unmount();
  root.remove();
  vi.resetAllMocks();
});

it('按任务展示项目、时间和各模块状态，未结束任务不显示结束时间', async () => {
  vi.mocked(invoke).mockResolvedValue([
    {
      taskId: 'latest',
      projectId: '9106',
      startedAt: 1796179800000,
      status: 'unverified',
      items: [
        { moduleName: 'pos-center-api', action: 'maven', stage: 'maven', status: 'unverified' },
      ],
    },
    {
      taskId: 'older',
      projectId: '42',
      startedAt: 1796179000000,
      endedAt: 1796179060000,
      status: 'success',
      items: [
        {
          moduleName: 'pos-center',
          action: 'compile-release',
          stage: 'release',
          status: 'success',
        },
      ],
    },
  ]);
  await mount();
  expect(invoke).toHaveBeenCalledExactlyOnceWith('scm_deploy_history');
  const [latest, older] = root.querySelectorAll('.history-record');
  expect(latest.textContent).toContain('收银中心测试');
  expect(latest.textContent).toContain('1 个模块');
  expect(latest.textContent).not.toContain('pos-center-api');
  expect(latest.textContent).toContain('待核实');
  expect(latest.querySelectorAll('time')).toHaveLength(1);
  expect(older.textContent).toContain('项目 42');
  expect(older.textContent).toContain('成功');
  expect(older.querySelectorAll('time')).toHaveLength(2);
  const [latestToggle, olderToggle] = root.querySelectorAll<HTMLButtonElement>('.record-toggle');
  expect(latestToggle.getAttribute('aria-expanded')).toBe('false');
  latestToggle.click();
  await settle();
  expect(latestToggle.getAttribute('aria-expanded')).toBe('true');
  expect(latest.textContent).toContain('pos-center-api');
  olderToggle.click();
  await settle();
  expect(latest.textContent).not.toContain('pos-center-api');
  expect(older.querySelector('.modules')?.textContent).toContain('pos-center');
  olderToggle.click();
  await settle();
  expect(root.querySelector('.modules')).toBeNull();
});

it('模块多时默认只展示数量和状态汇总，不渲染逐模块明细', async () => {
  const items = Array.from({ length: 32 }, (_, index) => ({
    moduleName: `service-${index}`,
    action: 'compile-release',
    stage: 'release',
    status: index === 0 ? 'failed' : index === 1 ? 'unverified' : 'success',
  }));
  vi.mocked(invoke).mockResolvedValue([
    { taskId: 'many', projectId: '9106', startedAt: 1796179800000, status: 'blocked', items },
  ]);
  await mount();
  expect(root.querySelector('.module-count')?.textContent).toContain('32 个模块');
  const summary = root.querySelector('.module-summary')?.textContent;
  expect(summary).toContain('失败 1');
  expect(summary).toContain('待核实 1');
  expect(summary).toContain('成功 30');
  expect(root.textContent).not.toContain('service-31');
  click('展开模块');
  await settle();
  expect(root.querySelectorAll('.modules li')).toHaveLength(32);
});

it('刷新移除旧记录后不会继续展开已清理的任务', async () => {
  const record = {
    taskId: 'old',
    projectId: '9106',
    startedAt: 1796179800000,
    status: 'success',
    items: [{ moduleName: 'service', action: 'maven', stage: 'maven', status: 'success' }],
  };
  vi.mocked(invoke).mockResolvedValueOnce([record]).mockResolvedValueOnce([]);
  await mount();
  expect(root.textContent).toContain('本机仅保留最新 20 条记录');
  click('展开模块');
  await settle();
  expect(root.querySelector('.modules')).not.toBeNull();
  click('刷新记录');
  await settle();
  expect(root.querySelector('.modules')).toBeNull();
  expect(root.textContent).toContain('暂无编译部署记录');
});

it('读取失败后可以刷新，空历史可直接关闭', async () => {
  vi.mocked(invoke).mockRejectedValueOnce('历史文件无法读取').mockResolvedValueOnce([]);
  await mount();
  expect(root.querySelector('[role=alert]')?.textContent).toContain('历史文件无法读取');
  click('刷新记录');
  await settle();
  expect(root.querySelector('[role=alert]')).toBeNull();
  expect(root.textContent).toContain('暂无编译部署记录');
  click('关闭');
  expect(onClose).toHaveBeenCalledOnce();
});
