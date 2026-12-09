// @vitest-environment happy-dom
import { Channel, invoke } from '@tauri-apps/api/core';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { createApp, h, nextTick, ref } from 'vue';
import { api } from '../api';
import type { JumpConfig, JumpHistoryRecord } from '../types';
import JumpLogs from './JumpLogs.vue';

vi.mock('@tauri-apps/api/core', () => ({
  isTauri: () => true,
  invoke: vi.fn(),
  Channel: class<T> {
    onmessage?: (message: T) => void;
  },
}));
const native = vi.mocked(invoke);
const config: JumpConfig = {
  host: 'jump.example.test',
  port: 22,
  username: 'sample-user',
  legacyRsa: false,
  environments: [{ name: 'test-a', asset: 'sample-host-a', systemUser: 'logreader' }],
  restrictLogRoot: true,
};
const status = { config, passwordRemembered: true };
const root = document.createElement('div');
let app: ReturnType<typeof createApp> | undefined;
let historyResponse: JumpHistoryRecord[];
let statusResponse: typeof status | Error;

const field = <T extends HTMLElement>(name: string) => root.querySelector<T>(`[name="${name}"]`)!;
const button = (name: string) =>
  [...root.querySelectorAll('button')].find((item) => item.textContent?.trim() === name)!;
const calls = (command: string) => native.mock.calls.filter(([name]) => name === command);

async function fill(name: string, value: string) {
  const input = field<HTMLInputElement | HTMLTextAreaElement | HTMLSelectElement>(name);
  input.value = value;
  input.dispatchEvent(
    new Event(input.tagName === 'SELECT' ? 'change' : 'input', { bubbles: true }),
  );
  await nextTick();
}

function mountView(view: 'connection' | 'logs', onOpenConnection = vi.fn()) {
  app = createApp(JumpLogs, { view, onOpenConnection });
  app.mount(root);
  return onOpenConnection;
}

async function editConnection() {
  await vi.waitFor(() => expect(button('编辑配置')?.disabled).toBe(false));
  button('编辑配置').click();
  await nextTick();
}

async function mountConnection() {
  mountView('connection');
  await editConnection();
}

async function openManualQuery() {
  await vi.waitFor(() => expect(button('手动查询')?.disabled).toBe(false));
  button('手动查询').click();
  await nextTick();
}

async function mountManualLogs() {
  mountView('logs');
  await openManualQuery();
  await vi.waitFor(() => expect(field('keyword').closest('fieldset')?.disabled).toBe(false));
}

beforeEach(() => {
  historyResponse = [];
  statusResponse = status;
  native.mockReset();
  native.mockImplementation(async (command) => {
    if (command === 'jump_status') {
      if (statusResponse instanceof Error) throw statusResponse;
      return statusResponse;
    }
    if (command === 'jump_history') return historyResponse;
    if (command === 'jump_history_limit') return 200;
    throw new Error(`Unexpected command: ${command}`);
  });
  document.body.append(root);
});

afterEach(() => {
  app?.unmount();
  app = undefined;
  root.remove();
});

const emptyStatus = {
  config: { ...config, host: '', username: '', environments: [] },
  passwordRemembered: false,
};

it('连接视图显示测试环境和配置状态，刷新只重读配置', async () => {
  native.mockResolvedValueOnce(emptyStatus);
  mountView('connection');
  const header = root.querySelector('header')!;
  const state = () => header.querySelector('[role="status"]')?.textContent;
  await vi.waitFor(() => expect(field<HTMLInputElement>('host')?.value).toBe(''));
  expect(state()).toBe('未配置');
  expect(header.textContent).toContain('Jump 测试日志');
  expect(header.textContent).toContain('测试环境');
  expect(root.textContent).not.toContain('测试日志查询');
  expect(root.textContent).not.toContain('Jump 执行记录');
  expect(field('host')).not.toBeNull();
  const refresh = button('刷新状态');
  native.mockRejectedValueOnce(new Error('mock status failure'));
  refresh.click();
  await vi.waitFor(() => expect(state()).toBe('读取失败'));
  expect(root.textContent).toContain('读取 Jump 配置失败');
  refresh.click();
  await vi.waitFor(() => expect(state()).toBe('已配置'));
  expect(field('host')).toBeNull();
  expect(root.textContent).toContain(`${config.host}:${config.port}`);
  expect(header.textContent).not.toContain('退出登录');
  expect(header.textContent).not.toContain('已登录');
  expect(native.mock.calls.map(([command]) => command)).toEqual([
    'jump_status',
    'jump_status',
    'jump_status',
  ]);
});

it('已配置时默认显示摘要，取消编辑恢复保存值并清除密码和导入候选', async () => {
  mountView('connection');
  await vi.waitFor(() => expect(root.textContent).toContain(`${config.host}:${config.port}`));
  expect(root.textContent).toContain(config.username);
  expect(root.textContent).toContain('1 个环境');
  expect(root.textContent).toContain('已在此设备记住');
  expect(root.textContent).toContain('仅 /data/logs 目录');
  expect(root.textContent).not.toContain('已登录');
  expect(root.querySelector('form')).toBeNull();

  await editConnection();
  await fill('host', 'draft.example.test');
  await fill('username', 'draft-user');
  await fill('password', 'fixture-secret');
  await fill('environment-0', 'test-draft');
  field('rememberPassword').click();
  field('restrictLogRoot').click();
  native.mockResolvedValueOnce({ assets: ['sample-host-a'] });
  button('测试 SSH / SFTP 并导入资产').click();
  await vi.waitFor(() => expect(root.querySelectorAll('datalist option')).toHaveLength(1));
  expect(button('刷新状态').disabled).toBe(true);
  button('刷新状态').click();
  expect(calls('jump_status')).toHaveLength(1);
  expect(field<HTMLInputElement>('host').value).toBe('draft.example.test');
  button('取消').click();
  await nextTick();
  expect(root.querySelector('form')).toBeNull();
  expect(root.textContent).toContain(`${config.host}:${config.port}`);
  expect(root.innerHTML).not.toContain('fixture-secret');
  expect(button('刷新状态').disabled).toBe(false);
  expect(calls('jump_save')).toHaveLength(0);

  await editConnection();
  expect(field<HTMLInputElement>('host').value).toBe(config.host);
  expect(field<HTMLInputElement>('username').value).toBe(config.username);
  expect(field<HTMLInputElement>('password').value).toBe('');
  expect(field<HTMLInputElement>('environment-0').value).toBe('test-a');
  expect(field<HTMLInputElement>('rememberPassword').checked).toBe(true);
  expect(field<HTMLInputElement>('restrictLogRoot').checked).toBe(true);
  expect(root.querySelectorAll('datalist option')).toHaveLength(0);
});

it('首次配置保存失败时保留草稿，重试成功后显示摘要', async () => {
  native.mockResolvedValueOnce(emptyStatus);
  mountView('connection');
  await vi.waitFor(() => expect(field<HTMLInputElement>('host')?.value).toBe(''));
  expect(button('编辑配置')).toBeUndefined();
  await fill('host', config.host);
  await fill('username', config.username);
  await fill('password', 'fixture-secret');
  expect(button('刷新状态').disabled).toBe(true);
  native.mockRejectedValueOnce(new Error('mock save failure'));
  button('保存 Jump 配置').click();
  await vi.waitFor(() => expect(root.textContent).toContain('保存 Jump 配置失败'));
  expect(field<HTMLInputElement>('host').value).toBe(config.host);
  expect(field<HTMLInputElement>('password').value).toBe('fixture-secret');

  native.mockResolvedValueOnce({
    config: { ...config, environments: [] },
    passwordRemembered: false,
  });
  button('保存 Jump 配置').click();
  await vi.waitFor(() => expect(root.textContent).toContain('Jump 配置已保存'));
  expect(root.querySelector('form')).toBeNull();
  expect(root.textContent).toContain('0 个环境');
  expect(root.textContent).toContain('未记住');
  expect(root.innerHTML).not.toContain('fixture-secret');
});

const mcpRecord: JumpHistoryRecord = {
  id: 'mcp-record',
  timestamp: 1700000000000,
  environment: 'test-a',
  service: 'mcp-service',
  kind: 'info',
  hours: [],
  durationMs: 45,
  matchedLines: 0,
  status: 'success',
  source: 'mcp',
};

it('日志页默认仅显示 MCP 记录，进入手动页时才读取配置，返回时恢复 MCP 记录', async () => {
  historyResponse = [
    mcpRecord,
    { ...mcpRecord, id: 'manual-record', service: 'manual-service', source: 'manual' },
  ];
  mountView('logs');
  await vi.waitFor(() => expect(root.textContent).toContain('mcp-service'));
  expect(native.mock.calls.map(([command]) => command)).toEqual([
    'jump_history',
    'jump_history_limit',
  ]);
  expect(root.textContent).toContain('MCP 查询记录');
  expect(root.textContent).not.toContain('manual-service');
  expect(field('keyword')).toBeNull();
  expect(button('前往连接与权限')).toBeUndefined();

  await openManualQuery();
  await vi.waitFor(() => expect(field('keyword').closest('fieldset')?.disabled).toBe(false));
  expect(calls('jump_status')).toHaveLength(1);
  expect(root.textContent).toContain('测试日志查询');
  const history = root.querySelector('[aria-label="手动查询记录"]')!;
  expect(history.textContent).toContain('manual-service');
  expect(history.textContent).not.toContain('mcp-service');
  expect(document.activeElement?.textContent).toBe('测试日志查询');
  expect(field('host')).toBeNull();

  button('返回 MCP 记录').click();
  await nextTick();
  expect(root.textContent).toContain('mcp-service');
  expect(root.textContent).not.toContain('manual-service');
  expect(field('keyword')).toBeNull();
  expect(document.activeElement?.textContent).toBe('MCP 查询记录');
});

it('Jump 记录显示关键词，按需读取本机原文并渲染为纯文本', async () => {
  historyResponse = [
    { ...mcpRecord, keyword: 'sample-keyword', matchedLines: 3 },
    { ...mcpRecord, id: 'legacy-mcp', service: 'legacy-mcp' },
    { ...mcpRecord, id: 'failed-mcp', keyword: 'failed-keyword', status: 'failed' },
  ];
  mountView('logs');
  await vi.waitFor(() => expect(root.textContent).toContain('sample-keyword'));
  expect(root.textContent).toContain('failed-keyword');
  expect(root.textContent?.match(/查看原文/g)).toHaveLength(1);
  expect(calls('jump_history_detail')).toHaveLength(0);
  native.mockRejectedValueOnce(new Error('private-fixture-error'));
  button('查看原文').click();
  await vi.waitFor(() => expect(root.textContent).toContain('读取 Jump 日志原文失败'));
  expect(root.textContent).not.toContain('private-fixture-error');

  const line = '<b>sample log</b>';
  native.mockResolvedValueOnce({ lines: [line], truncated: true });
  button('重试').click();
  const raw = () => root.querySelector('[aria-label="已保存的日志原文"]');
  await vi.waitFor(() => expect(raw()?.textContent).toBe(line));
  expect(raw()?.querySelector('b')).toBeNull();
  expect(root.textContent).toContain('本次查询返回的原文已截断');
  expect(calls('jump_history_detail')).toEqual([
    ['jump_history_detail', { id: mcpRecord.id }],
    ['jump_history_detail', { id: mcpRecord.id }],
  ]);
  button('刷新记录').click();
  await vi.waitFor(() => expect(raw()).toBeNull());
  expect(calls('jump_history_detail')).toHaveLength(2);
});

it('手动详情找不到原文时提示，并忽略切回 MCP 后迟到的原文', async () => {
  historyResponse = [{ ...mcpRecord, source: 'manual', keyword: 'manual-keyword' }];
  await mountManualLogs();
  native.mockResolvedValueOnce(null);
  button('查看原文').click();
  await vi.waitFor(() => expect(root.textContent).toContain('没有可查看的已保存原文'));
  button('收起原文').click();
  await nextTick();
  let resolveDetail!: (detail: { lines: string[]; truncated: boolean }) => void;
  native.mockReturnValueOnce(new Promise((resolve) => (resolveDetail = resolve)));
  button('查看原文').click();
  await nextTick();
  expect(root.textContent).toContain('正在读取原文');
  button('返回 MCP 记录').click();
  resolveDetail({ lines: ['late-fixture-line'], truncated: false });
  await nextTick();
  await openManualQuery();
  expect(root.textContent).not.toContain('late-fixture-line');
  expect(button('查看原文').getAttribute('aria-expanded')).toBe('false');
});

it('来源不明的旧记录既没有单独入口，也不混入 MCP 或手动记录', async () => {
  const { source: _source, ...legacyRecord } = mcpRecord;
  historyResponse = [
    mcpRecord,
    { ...mcpRecord, id: 'manual-record', service: 'manual-service', source: 'manual' },
    { ...mcpRecord, id: 'unknown-record', service: 'unknown-service', source: 'unknown' },
    { ...legacyRecord, id: 'legacy-record', service: 'legacy-service' },
  ];
  mountView('logs');
  await vi.waitFor(() => expect(root.textContent).toContain('mcp-service'));
  expect(root.textContent).not.toContain('来源未记录');
  expect(root.textContent).not.toContain('unknown-service');
  expect(root.textContent).not.toContain('legacy-service');
  await openManualQuery();
  expect(root.textContent).toContain('manual-service');
  expect(root.textContent).not.toContain('unknown-service');
  expect(root.textContent).not.toContain('legacy-service');
});

it('确认后清空全部 Jump 本机记录，取消则不调用后端', async () => {
  historyResponse = [mcpRecord];
  mountView('logs');
  await vi.waitFor(() => expect(button('清空记录').disabled).toBe(false));
  const dialog = () => root.querySelector<HTMLDialogElement>('dialog[open][role="alertdialog"]');
  expect(dialog()).toBeNull();
  button('清空记录').click();
  await nextTick();
  expect(dialog()?.textContent).toContain('清空全部 Jump 本机查询记录后无法恢复');
  expect(calls('jump_clear_history')).toHaveLength(0);
  button('取消').click();
  await nextTick();
  expect(dialog()).toBeNull();
  expect(calls('jump_clear_history')).toHaveLength(0);
  expect(root.textContent).toContain('mcp-service');
  expect(document.activeElement).toBe(button('清空记录'));

  button('清空记录').click();
  await nextTick();
  dialog()?.dispatchEvent(new Event('cancel', { cancelable: true }));
  await nextTick();
  expect(dialog()).toBeNull();
  expect(calls('jump_clear_history')).toHaveLength(0);

  button('清空记录').click();
  await nextTick();
  native.mockResolvedValueOnce(undefined);
  button('确认清空').click();
  await vi.waitFor(() => expect(root.textContent).toContain('暂无记录'));
  expect(dialog()).toBeNull();
  expect(document.activeElement).toBe(button('刷新记录'));
  expect(calls('jump_clear_history')).toHaveLength(1);
  expect(button('清空记录').disabled).toBe(true);
  expect(field<HTMLInputElement>('historyLimit').value).toBe('200');
});

it('清空记录失败时保留现有列表，并提示重试', async () => {
  historyResponse = [{ ...mcpRecord, source: 'manual' }];
  await mountManualLogs();
  button('清空记录').click();
  await nextTick();
  native.mockRejectedValueOnce(new Error('private error'));
  button('确认清空').click();
  await vi.waitFor(() => expect(root.textContent).toContain('清空 Jump 执行记录失败'));
  expect(root.textContent).toContain('mcp-service');
  expect(root.textContent).not.toContain('private error');
});

it('校验共享记录上限，降低前可取消，确认保存后刷新记录', async () => {
  historyResponse = [mcpRecord];
  mountView('logs');
  const limit = () => field<HTMLInputElement>('historyLimit');
  await vi.waitFor(() => expect(limit()?.value).toBe('200'));
  expect(root.textContent).toContain('此上限适用于全部 Jump 执行记录');
  const save = button('保存保留上限');
  for (const invalid of ['', '0', '1001', '1.5', '200']) {
    await fill('historyLimit', invalid);
    expect(save.disabled, invalid).toBe(true);
  }
  await fill('historyLimit', '1');
  save.click();
  await nextTick();
  expect(root.textContent).toContain('清理超出的最旧记录');
  expect(calls('jump_set_history_limit')).toHaveLength(0);
  button('取消降低').click();
  await nextTick();
  expect(calls('jump_set_history_limit')).toHaveLength(0);
  expect(limit().value).toBe('1');
  save.click();
  await nextTick();
  historyResponse = [];
  native.mockResolvedValueOnce(1);
  button('确认降低').click();
  await vi.waitFor(() => expect(root.textContent).not.toContain('mcp-service'));
  expect(calls('jump_set_history_limit')).toEqual([['jump_set_history_limit', { limit: 1 }]]);
  expect(calls('jump_history')).toHaveLength(2);
  expect(limit().value).toBe('1');
  expect(save.disabled).toBe(true);
});

it('读取和保存保留上限失败后可重试，已有记录和输入仍保留', async () => {
  native.mockResolvedValueOnce([mcpRecord]).mockRejectedValueOnce(new Error('mock limit read'));
  mountView('logs');
  await vi.waitFor(() => expect(button('重读保留上限')).toBeDefined());
  expect(root.textContent).toContain('读取保留上限失败');
  expect(root.textContent).toContain('mcp-service');
  button('重读保留上限').click();
  await vi.waitFor(() => expect(field<HTMLInputElement>('historyLimit').value).toBe('200'));

  await fill('historyLimit', '1000');
  native.mockRejectedValueOnce(new Error('mock limit save'));
  button('保存保留上限').click();
  await vi.waitFor(() => expect(root.textContent).toContain('保存保留上限失败'));
  expect(root.textContent).toContain('mcp-service');
  expect(field<HTMLInputElement>('historyLimit').value).toBe('1000');
  expect(calls('jump_history')).toHaveLength(1);
  native.mockResolvedValueOnce(1000);
  button('保存保留上限').click();
  await vi.waitFor(() => expect(button('刷新记录').disabled).toBe(false));
  expect(calls('jump_set_history_limit')).toEqual([
    ['jump_set_history_limit', { limit: 1000 }],
    ['jump_set_history_limit', { limit: 1000 }],
  ]);
  expect(calls('jump_history')).toHaveLength(2);
});

it.each([
  ['未配置', emptyStatus, '尚未配置 Jump'],
  ['没有测试环境', { ...status, config: { ...config, environments: [] } }, '绑定测试环境'],
  ['读取失败', undefined, '读取 Jump 配置失败'],
])('手动页在%s时禁用查询并引导到连接与权限，仍显示手动记录', async (_, response, guidance) => {
  historyResponse = [
    { ...mcpRecord, id: 'manual-record', service: 'manual-service', source: 'manual' },
  ];
  statusResponse = response ?? new Error('mock status failure');
  const onOpenConnection = mountView('logs');
  await openManualQuery();
  await vi.waitFor(() => expect(root.textContent).toContain(guidance));
  expect(root.textContent).toContain('「连接与权限」');
  expect(root.textContent).toContain('manual-service');
  expect(field('keyword').closest('fieldset')?.disabled).toBe(true);
  expect(button('查询日志').disabled).toBe(true);
  button('前往连接与权限').click();
  expect(onOpenConnection).toHaveBeenCalledOnce();
  expect(native.mock.calls.map(([command]) => command)).toEqual([
    'jump_history',
    'jump_history_limit',
    'jump_status',
  ]);
});

it.each([
  ['JumpHostKey', '主机密钥校验失败'],
  ['JumpLegacyRsa', '只提供旧版 ssh-rsa 主机签名'],
  ['JumpAuthentication', 'SSH 密码认证未通过'],
  ['JumpSftpUnavailable', '无法建立 SFTP 会话'],
  ['JumpSftpAssets', '无法读取授权资产列表'],
  ['JumpNetwork', '无法连接 JumpServer SSH 端口'],
  ['JumpTimeout', '连接测试超时'],
  ['请输入有效的 Jump 主机名、SSH 端口和用户名。', '不要填写网页 URL'],
  ['remote message with fixture-secret', 'SSH / SFTP 测试失败'],
])('连接测试只显示已知诊断：%s', async (error, expected) => {
  await mountConnection();
  native.mockRejectedValueOnce(error);
  button('测试 SSH / SFTP 并导入资产').click();
  await vi.waitFor(() => expect(root.textContent).toContain(expected));
  expect(root.textContent).not.toContain('fixture-secret');
});

it('测试 SSH / SFTP 后导入资产供绑定，并支持手工资产及仅会话密码', async () => {
  await mountConnection();
  expect(field<HTMLInputElement>('password').value).toBe('');
  expect(field<HTMLInputElement>('rememberPassword').checked).toBe(true);
  expect(root.textContent).not.toContain('保存时清除本机已记住的密码');
  expect(root.textContent).toContain('资产名填 SFTP 列表中的主机名');
  expect(root.textContent).toContain('手填时须确认已获授权');
  const systemUser = field<HTMLInputElement>('systemUser-0');
  expect(systemUser.value).toBe('logreader');
  const systemUserNote = document.getElementById(systemUser.getAttribute('aria-describedby')!);
  expect(systemUserNote?.textContent).toContain('默认 www');
  expect(systemUserNote?.textContent).toContain('不是 Jump 账号');
  await fill('password', ' test-pass ');
  let resolveTest!: (value: { assets: string[] }) => void;
  native.mockReturnValueOnce(new Promise((resolve) => (resolveTest = resolve)));
  button('测试 SSH / SFTP 并导入资产').click();
  await nextTick();
  expect(button('刷新状态').disabled).toBe(true);
  resolveTest({ assets: ['sample-host-a', 'sample-host-b', 'sample-host-b'] });
  await vi.waitFor(() => expect(root.querySelectorAll('datalist option')).toHaveLength(2));
  expect(calls('jump_test')).toEqual([['jump_test', { config, password: ' test-pass ' }]]);
  expect(calls('jump_save')).toHaveLength(0);

  button('添加环境').click();
  await nextTick();
  expect(field<HTMLInputElement>('systemUser-1').value).toBe('www');
  await fill('environment-1', 'test-b');
  const assetInput = field<HTMLInputElement>('asset-1');
  assetInput.focus();
  await fill('asset-1', 'sample-host');
  expect(assetInput.getAttribute('list')).toBe('jump-authorized-assets');
  await fill('asset-1', 'sample-host-b');
  assetInput.dispatchEvent(new Event('change', { bubbles: true }));
  expect(assetInput.value).toBe('sample-host-b');
  expect(assetInput.getAttribute('list')).toBeNull();
  expect(document.activeElement).not.toBe(assetInput);

  assetInput.focus();
  await fill('asset-1', 'sample-host-c');
  expect(assetInput.getAttribute('list')).toBe('jump-authorized-assets');
  expect(button('保存 Jump 配置').disabled).toBe(false);
  await fill('systemUser-1', '');
  expect(button('保存 Jump 配置').disabled).toBe(true);
  await fill('systemUser-1', 'sample-reader');
  field<HTMLInputElement>('rememberPassword').click();
  await nextTick();
  const updated = {
    ...config,
    environments: [
      ...config.environments,
      { name: 'test-b', asset: 'sample-host-c', systemUser: 'sample-reader' },
    ],
  };
  native.mockResolvedValueOnce({ config: updated, passwordRemembered: false });
  button('保存 Jump 配置').click();
  await vi.waitFor(() => expect(root.textContent).toContain('Jump 配置已保存'));
  expect(root.querySelector('form')).toBeNull();
  expect(root.textContent).toContain('2 个环境');
  expect(root.textContent).toContain('未记住');
  expect(calls('jump_save')).toEqual([
    ['jump_save', { config: updated, rememberPassword: false, password: ' test-pass ' }],
  ]);
  await editConnection();
  expect(field<HTMLInputElement>('password').value).toBe('');
  expect(field<HTMLInputElement>('rememberPassword').checked).toBe(false);
  expect(field<HTMLInputElement>('environment-1').value).toBe('test-b');
  expect(root.querySelectorAll('datalist option')).toHaveLength(0);
  expect(calls('jump_history')).toHaveLength(0);
});

it('默认勾选日志根目录限制，取消后须保存才能查询其他目录', async () => {
  // 模拟连接设置和查询共用组件时，尚未保存的设置仍是草稿。
  const view = ref<'connection' | 'logs'>('connection');
  app = createApp({ render: () => h(JumpLogs, { view: view.value }) });
  app.mount(root);
  await editConnection();
  expect(field('services')).toBeNull();
  const restrictLogRoot = field<HTMLInputElement>('restrictLogRoot');
  expect(restrictLogRoot.checked).toBe(true);
  expect(restrictLogRoot.labels?.[0]?.textContent).toContain('只允许查询 /data/logs 目录下的文件');
  const note = document.getElementById(restrictLogRoot.getAttribute('aria-describedby')!);
  expect(note?.textContent).toContain('取消勾选并保存后');
  expect(note?.textContent).toContain('普通日志文件');
  restrictLogRoot.click();
  view.value = 'logs';
  await nextTick();
  await openManualQuery();
  expect(root.textContent).toContain('请先保存 Jump 配置');
  expect(field('keyword').closest('fieldset')?.disabled).toBe(true);
  expect(calls('jump_search')).toHaveLength(0);

  view.value = 'connection';
  await nextTick();
  const updated = { ...config, restrictLogRoot: false };
  native.mockResolvedValueOnce({ ...status, config: updated });
  button('保存 Jump 配置').click();
  await vi.waitFor(() => expect(root.textContent).toContain('Jump 配置已保存'));
  expect(calls('jump_save')).toEqual([['jump_save', { config: updated, rememberPassword: true }]]);
  expect(root.textContent).toContain('有权读取的普通日志文件');
  view.value = 'logs';
  await nextTick();
  await openManualQuery();
  await fill('environment', 'test-a');
  await fill('kind', 'file');
  await fill('filePath', '/var/log/example.log');
  await fill('keyword', 'request');
  expect(button('查询日志').disabled).toBe(false);
});

it('保存时省略空白密码字段，并清除切换端点后的资产建议', async () => {
  await mountConnection();
  native.mockResolvedValueOnce({ assets: ['sample-host-a'] });
  button('测试 SSH / SFTP 并导入资产').click();
  await vi.waitFor(() => expect(root.querySelectorAll('datalist option')).toHaveLength(1));
  expect(calls('jump_test')).toEqual([['jump_test', { config }]]);
  await fill('host', 'other.example.test');
  expect(root.querySelectorAll('datalist option')).toHaveLength(0);
  await fill('host', config.host);
  native.mockResolvedValueOnce(status);
  button('保存 Jump 配置').click();
  await vi.waitFor(() => expect(root.textContent).toContain('Jump 配置已保存'));
  expect(calls('jump_save')).toEqual([['jump_save', { config, rememberPassword: true }]]);
});

it('当前查询以纯文本展示截断的原文，刷新历史只更新摘要', async () => {
  await mountManualLogs();
  const lines = ['  request <b>fixture</b>', '\trequest complete'];
  const record: JumpHistoryRecord = {
    source: 'manual',
    id: 'search-1',
    timestamp: 1700000000000,
    environment: 'test-a',
    service: 'sample-service',
    kind: 'info',
    hours: [],
    durationMs: 45,
    matchedLines: 24,
    status: 'success',
  };
  const historyRecord = {
    ...record,
    keyword: 'private keyword',
    password: 'secret',
    lines: ['history-only body'],
  };
  native
    .mockResolvedValueOnce({ matchedLines: 24, durationMs: 45, lines, truncated: true })
    .mockResolvedValueOnce([mcpRecord, historyRecord]);
  await fill('keyword', 'private keyword');
  expect(field<HTMLSelectElement>('environment').value).toBe('');
  expect(button('查询日志').disabled).toBe(true);
  await fill('environment', 'test-a');
  await fill('service', 'sample-service');
  button('查询日志').click();
  await vi.waitFor(() => expect(root.textContent).toContain('匹配 24 行，耗时 45 ms'));
  const preview = root.querySelector('pre');
  expect(preview?.textContent).toBe(lines.join('\n'));
  expect(preview?.querySelector('b')).toBeNull();
  expect(root.textContent).toContain('原文已截断');
  expect(calls('jump_search')[0]).toEqual([
    'jump_search',
    {
      onCommand: expect.any(Channel),
      query: {
        environment: 'test-a',
        service: 'sample-service',
        kind: 'info',
        hours: [],
        keyword: 'private keyword',
      },
    },
  ]);
  const history = root.querySelector('[aria-label="手动查询记录"]')!;
  expect(history.textContent).toContain('sample-service');
  expect(history.textContent).not.toContain('mcp-service');
  expect(calls('jump_history')).toHaveLength(2);
  expect(history.textContent).toContain('当前文件');
  expect(history.textContent).toContain('成功');
  expect(history.querySelector('time')?.dateTime).toBe(new Date(record.timestamp).toISOString());
  expect(history.textContent).toContain('private keyword');
  for (const value of ['history-only body', 'secret']) {
    expect(root.textContent).not.toContain(value);
  }
  for (const line of lines) {
    expect(history.textContent).not.toContain(line);
  }

  historyResponse = [{ ...historyRecord, service: 'updated-summary' }];
  await vi.waitFor(() => expect(button('刷新记录').disabled).toBe(false));
  button('刷新记录').click();
  await vi.waitFor(() => expect(history.textContent).toContain('updated-summary'));
  expect(root.querySelector('pre')?.textContent).toBe(lines.join('\n'));
  expect(calls('jump_search')).toHaveLength(1);

  const hours = ['2026-12-08-09', '2026-12-08-12'];
  await fill('kind', 'wf');
  await fill('fileMode', 'archive');
  await fill('hours', `${hours[0]}\n${hours[1]}`);
  native.mockRejectedValueOnce('private keyword and raw body').mockResolvedValueOnce([
    {
      ...record,
      kind: 'wf',
      hours,
      status: 'failed',
      keyword: 'private keyword',
      matchedLines: undefined,
    },
  ]);
  button('查询日志').click();
  await vi.waitFor(() => expect(history.textContent).toContain('2026-12-08-12'));
  expect(calls('jump_search')[1]).toEqual([
    'jump_search',
    {
      onCommand: expect.any(Channel),
      query: {
        environment: 'test-a',
        service: 'sample-service',
        kind: 'wf',
        hours,
        keyword: 'private keyword',
      },
    },
  ]);
  expect(history.textContent).toContain('失败');
  expect(history.textContent).toContain('private keyword');
  expect(root.textContent).not.toContain('private keyword and raw body');
  expect(root.querySelector('pre')).toBeNull();
  expect(root.textContent).not.toContain('原文已截断');
});

it('API 不带回调时仍传递 IPC 要求的查询命令通道', async () => {
  const query = {
    environment: 'test-a',
    service: 'sample-service',
    kind: 'info' as const,
    hours: [],
    keyword: 'fixture',
  };
  native.mockResolvedValueOnce({ matchedLines: 0, durationMs: 8, lines: [], truncated: false });
  await api.jumpSearch(query);
  expect(calls('jump_search')).toEqual([
    ['jump_search', { query, onCommand: expect.any(Channel) }],
  ]);
});

it('查询中收到的命令以纯文本显示，失败和刷新历史后保留，重试时清除', async () => {
  await mountManualLogs();
  await fill('environment', 'test-a');
  await fill('service', 'sample-service');
  await fill('keyword', '<b>fixture</b>');
  const command = "grep -F -- '<b>fixture</b>' '/data/logs/sample-service/info.log'";
  const preview = () => root.querySelector('details pre[aria-label="本次查询命令"]');
  let rejectSearch!: (error: string) => void;
  native.mockReturnValueOnce(new Promise((_, reject) => (rejectSearch = reject)));
  const submit = button('查询日志');
  submit.click();
  await nextTick();
  expect(preview()).toBeNull();

  const args = calls('jump_search')[0]?.[1] as { onCommand?: Channel<string> } | undefined;
  expect(args?.onCommand).toBeInstanceOf(Channel);
  const channel = args!.onCommand!;
  channel.onmessage(command);
  await nextTick();
  expect(preview()?.textContent).toBe(command);
  expect(preview()?.querySelector('b')).toBeNull();
  expect(submit.closest('form')?.nextElementSibling).toBe(preview()?.closest('details'));
  expect(preview()?.closest('details')?.open).toBe(true);
  expect(root.textContent).toContain('正在查询日志');

  historyResponse = [
    {
      ...mcpRecord,
      source: 'manual',
      service: 'sample-service',
      status: 'failed',
    },
  ];
  rejectSearch('login output with fixture-secret');
  await vi.waitFor(() => expect(button('刷新记录').disabled).toBe(false));
  expect(root.querySelector('[role="alert"]')?.textContent).toContain('查询失败');
  expect(preview()?.textContent).toBe(command);
  expect(root.textContent).not.toContain('fixture-secret');
  expect(root.textContent).not.toContain(config.username);
  expect(root.querySelector('[aria-label="手动查询记录"]')?.textContent).not.toContain(command);
  expect(calls('jump_history').every(([, args]) => args === undefined)).toBe(true);

  button('刷新记录').click();
  await vi.waitFor(() => expect(calls('jump_history')).toHaveLength(3));
  expect(preview()?.textContent).toBe(command);
  await vi.waitFor(() => expect(submit.disabled).toBe(false));
  native.mockRejectedValueOnce('JumpSessionTimeout');
  submit.click();
  channel.onmessage(command);
  await vi.waitFor(() => expect(root.textContent).toContain('SSH 登录或进入测试机超时'));
  expect(preview()).toBeNull();
});

it('在服务输入框内显示目录提示，输入无效时关联错误说明', async () => {
  await mountManualLogs();
  const input = field<HTMLInputElement>('service');
  const group = input.closest('.service-field');
  expect(input.closest('label')?.textContent).toContain('服务名称/目录名');
  expect(input.placeholder).toBe('填写 /data/logs 下的目录名');
  expect(input.getAttribute('aria-describedby')).toBeNull();
  expect(group?.querySelector('p')).toBeNull();
  await fill('service', '/var/log/sample-service');
  expect(input.getAttribute('aria-describedby')).toBe('jump-service-error');
  expect(group?.querySelector('#jump-service-error')?.textContent).toContain('不要填完整路径');
});

it.each([
  ['JumpSessionTimeout', 'SSH 登录或进入测试机超时'],
  ['JumpSamplingStartTimeout', '已进入测试机，但未收到采样开始信号'],
  ['JumpSamplingStartTimeout:2700:2700:seen', '2700/2700 字节；命令回显：检测到本次标记'],
  ['JumpSamplingStartTimeout:2700:2700:none', '2700/2700 字节；命令回显：未检测到本次标记'],
  ['JumpSamplingStartTimeout:10:2700:unchecked', '10/2700 字节；命令回显：发送未完成，未校验'],
  [
    'JumpSamplingStartTimeout:2700:2700:seen:seen',
    '命令回显：检测到本次标记。命令末尾回显：已检测到',
  ],
  [
    'JumpSamplingStartTimeout:2700:2700:seen:none',
    '命令回显：检测到本次标记。命令末尾回显：未检测到',
  ],
  [
    'JumpSamplingStartTimeout:2700:2700:none:none',
    '命令回显：未检测到本次标记。命令末尾回显：未检测到',
  ],
  [
    'JumpSamplingStartTimeout:10:2700:unchecked:unchecked',
    '命令回显：发送未完成，未校验。命令末尾回显：发送未完成，未校验',
  ],
  ['JumpSamplingStartTimeout:10:20:none', '查询失败，请检查会话'],
  ['JumpSamplingStartTimeout:10:20:unchecked:none', '查询失败，请检查会话'],
  ['JumpSamplingStartTimeout:10:20:unchecked:seen', '查询失败，请检查会话'],
  ['JumpSamplingStartTimeout:20:20:seen:unchecked', '查询失败，请检查会话'],
  ['JumpSamplingStartTimeout:20:20:none:seen', '查询失败，请检查会话'],
  ['JumpSamplingStartTimeout:4002:4002:seen:seen', '查询失败，请检查会话'],
  ['JumpSamplingStartTimeout:20:20:seen:seen\n', '查询失败，请检查会话'],
  ['JumpSamplingStartTimeout:10:10:seen:sensitive-fixture', '查询失败，请检查会话'],
  ['JumpSamplingTimeout', '日志采样已开始，但等待完整结果超时'],
  ['private upstream diagnostic', '查询失败，请检查会话、配置和日志文件后重试'],
])('手动查询展示固定诊断，不回显原始错误：%s', async (error, message) => {
  await mountManualLogs();
  await fill('environment', 'test-a');
  await fill('service', 'sample-service');
  await fill('keyword', 'fixture');
  native.mockRejectedValueOnce(error);
  button('查询日志').click();
  await vi.waitFor(() =>
    expect(root.querySelector('[role="alert"]')?.textContent).toContain(message),
  );
  expect(root.textContent).not.toContain(error);
  if (!message.includes('命令末尾回显')) {
    expect(root.querySelector('[role="alert"]')?.textContent).not.toContain('命令末尾回显');
  }
});

it('无匹配时展示行数、耗时和空状态', async () => {
  await mountManualLogs();
  await fill('environment', 'test-a');
  await fill('service', 'sample-service');
  await fill('keyword', 'missing request');
  native.mockResolvedValueOnce({ matchedLines: 0, durationMs: 12, lines: [], truncated: false });
  button('查询日志').click();
  await vi.waitFor(() => expect(root.textContent).toContain('匹配 0 行，耗时 12 ms'));
  expect(root.textContent).toContain('未找到匹配的日志。');
  expect(root.querySelector('pre')).toBeNull();
  expect(root.textContent).not.toContain('原文已截断');
});

it('归档时拒绝空值、错误格式和超过 24 个小时，切回当前文件后忽略归档输入', async () => {
  await mountManualLogs();
  await fill('environment', 'test-a');
  await fill('service', 'sample-service');
  await fill('keyword', 'request');
  await fill('kind', 'wf');
  await fill('fileMode', 'archive');
  expect(button('查询日志').disabled).toBe(true);
  await fill('hours', '2026-12-08-24');
  expect(button('查询日志').disabled).toBe(true);
  await fill(
    'hours',
    [
      ...Array.from({ length: 24 }, (_, hour) => `2026-12-08-${String(hour).padStart(2, '0')}`),
      '2026-12-09-00',
    ].join('\n'),
  );
  expect(button('查询日志').disabled).toBe(true);
  expect(calls('jump_search')).toHaveLength(0);
  await fill('fileMode', 'current');
  native.mockResolvedValueOnce({
    matchedLines: 2,
    durationMs: 18,
    lines: ['request started', 'request complete'],
    truncated: false,
  });
  button('查询日志').click();
  await vi.waitFor(() => expect(root.textContent).toContain('匹配 2 行'));
  expect(calls('jump_search')).toEqual([
    [
      'jump_search',
      {
        onCommand: expect.any(Channel),
        query: {
          environment: 'test-a',
          service: 'sample-service',
          kind: 'wf',
          hours: [],
          keyword: 'request',
        },
      },
    ],
  ]);
});

it('切换到启动日志时重置归档选择，仅查询当前文件', async () => {
  await mountManualLogs();
  await fill('environment', 'test-a');
  await fill('service', 'sample-service');
  await fill('keyword', 'sample keyword');
  await fill('fileMode', 'archive');
  await fill('hours', '2026-12-08-12');
  await fill('kind', 'startup');
  expect(field<HTMLSelectElement>('fileMode').value).toBe('current');
  expect(field<HTMLSelectElement>('fileMode').disabled).toBe(true);
  expect(field('hours')).toBeNull();
  native.mockResolvedValueOnce({
    matchedLines: 1,
    durationMs: 8,
    lines: ['request fixture'],
    truncated: false,
  });
  button('查询日志').click();
  await vi.waitFor(() => expect(root.textContent).toContain('匹配 1 行'));
  expect(calls('jump_search')).toEqual([
    [
      'jump_search',
      {
        onCommand: expect.any(Channel),
        query: {
          environment: 'test-a',
          service: 'sample-service',
          kind: 'startup',
          hours: [],
          keyword: 'sample keyword',
        },
      },
    ],
  ]);
});

it('服务查询要求手填有效的单个服务目录名', async () => {
  await mountManualLogs();
  await fill('environment', 'test-a');
  await fill('keyword', 'request');
  expect(field<HTMLInputElement>('service').tagName).toBe('INPUT');
  expect(button('查询日志').disabled).toBe(true);
  for (const value of [
    '/data/logs/sample-service',
    '../sample-service',
    'two services',
    'sample..service',
  ]) {
    await fill('service', value);
    expect(button('查询日志').disabled, value).toBe(true);
  }
  await fill('service', 'new-service');
  expect(button('查询日志').disabled).toBe(false);
});

it('默认只允许指定日志根目录子路径，并以文件模式发送请求和显示文件名', async () => {
  await mountManualLogs();
  await fill('environment', 'test-a');
  await fill('service', 'sample-service');
  await fill('fileMode', 'archive');
  await fill('hours', '2026-12-08-12');
  await fill('keyword', 'request');
  await fill('kind', 'file');
  expect(field('service')).toBeNull();
  expect(field('fileMode')).toBeNull();
  expect(field('hours')).toBeNull();
  expect(button('查询日志').disabled).toBe(true);
  for (const value of [
    'info.log',
    '/data/logs',
    '/data/logs/sample-service/',
    '/data/logs-other/info.log',
    '/var/log/info.log',
    '/data/logs/../info.log',
    '/data/logs/./info.log',
    '/data/logs//info.log',
  ]) {
    await fill('filePath', value);
    expect(button('查询日志').disabled, value).toBe(true);
    button('查询日志').click();
  }
  expect(calls('jump_search')).toHaveLength(0);
  expect(root.querySelector('[aria-label="本次查询命令"]')).toBeNull();
  const filePath = '/data/logs/sample-service/info.log';
  await fill('filePath', filePath);
  expect(button('查询日志').disabled).toBe(false);
  native
    .mockResolvedValueOnce({
      matchedLines: 1,
      durationMs: 8,
      lines: ['request fixture'],
      truncated: false,
    })
    .mockResolvedValueOnce([
      {
        source: 'manual',
        id: 'file-search',
        timestamp: 1700000000000,
        environment: 'test-a',
        service: 'info.log',
        kind: 'file',
        hours: [],
        durationMs: 8,
        matchedLines: 1,
        status: 'success',
      },
    ]);
  button('查询日志').click();
  const history = root.querySelector('[aria-label="手动查询记录"]')!;
  await vi.waitFor(() => expect(history.textContent).toContain('test-a / info.log'));
  expect(history.textContent).toContain('指定文件');
  expect(history.textContent).not.toContain(filePath);
  expect(history.textContent).not.toContain('当前文件');
  expect(calls('jump_search')).toEqual([
    [
      'jump_search',
      {
        onCommand: expect.any(Channel),
        query: {
          environment: 'test-a',
          service: '',
          kind: 'file',
          hours: [],
          keyword: 'request',
          filePath,
        },
      },
    ],
  ]);

  await fill('kind', 'info');
  expect(field('filePath')).toBeNull();
  expect(field<HTMLInputElement>('service').value).toBe('sample-service');
  expect(button('查询日志').disabled).toBe(false);
});

it('读取已保存的取消限制配置后允许查询其他目录的普通文件', async () => {
  statusResponse = { ...status, config: { ...config, restrictLogRoot: false } };
  await mountManualLogs();
  await fill('environment', 'test-a');
  await fill('kind', 'file');
  await fill('keyword', 'request');
  for (const value of [
    'var/log/example.log',
    '/proc/example.log',
    '/sys/example.log',
    '/dev/example.log',
    '/var/log/example\\info.log',
    `/var/log/${'测'.repeat(170)}.log`,
  ]) {
    await fill('filePath', value);
    expect(button('查询日志').disabled, value).toBe(true);
    button('查询日志').click();
  }
  expect(calls('jump_search')).toHaveLength(0);
  expect(root.querySelector('[aria-label="本次查询命令"]')).toBeNull();
  const filePath = '/var/log/example.log';
  await fill('filePath', filePath);
  native.mockResolvedValueOnce({
    matchedLines: 1,
    durationMs: 8,
    lines: ['request fixture'],
    truncated: false,
  });
  button('查询日志').click();
  await vi.waitFor(() => expect(root.textContent).toContain('匹配 1 行'));
  expect(calls('jump_search')).toEqual([
    [
      'jump_search',
      {
        onCommand: expect.any(Channel),
        query: {
          environment: 'test-a',
          service: '',
          kind: 'file',
          hours: [],
          keyword: 'request',
          filePath,
        },
      },
    ],
  ]);
});
