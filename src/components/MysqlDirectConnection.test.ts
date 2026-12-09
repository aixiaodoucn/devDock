// @vitest-environment happy-dom
import { createApp, nextTick } from 'vue';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { invoke } from '@tauri-apps/api/core';
import MysqlDirectConnection from './MysqlDirectConnection.vue';

vi.mock('@tauri-apps/api/core', () => ({ isTauri: () => true, invoke: vi.fn() }));
const saved = {
  id: 'a',
  name: '业务库',
  host: 'db.invalid',
  port: 3306,
  database: 'orders',
  username: 'reader',
  enabled: true,
  hasPassword: true,
  sessionReady: true,
  passwordRemembered: true,
};
const other = { ...saved, id: 'b', name: '归档库', databases: ['archive', 'history'] };
const root = document.createElement('div');
const tlsModeInputs = () => [...root.querySelectorAll<HTMLInputElement>('input[name=tlsMode]')];
const checkedTlsMode = () => tlsModeInputs().find((item) => item.checked)?.value;
let app: ReturnType<typeof createApp>;
async function settle() {
  await Promise.resolve();
  await nextTick();
}
const button = (text: string) =>
  [...root.querySelectorAll('button')].find((item) => item.textContent?.trim() === text)!;
const databaseInputs = () => [...root.querySelectorAll<HTMLInputElement>('[name=databases]')];
const databaseNames = () => databaseInputs().map((item) => item.value);
const selectedDatabases = () =>
  databaseInputs()
    .filter((item) => item.checked)
    .map((item) => item.value);
const databaseInput = (name: string) => databaseInputs().find((item) => item.value === name)!;
const {
  database: legacyDatabase,
  hasPassword: _,
  sessionReady: _ready,
  passwordRemembered: _remembered,
  ...savedInput
} = saved;
const savedConnection = { ...savedInput, databases: [legacyDatabase], rememberPassword: true };
const rememberPassword = () => root.querySelector<HTMLInputElement>('[name=rememberPassword]')!;
function fill(name: string, value: string) {
  const input = root.querySelector<HTMLInputElement>(`[name=${name}]`)!;
  input.value = value;
  input.dispatchEvent(new Event('input', { bubbles: true }));
}
beforeEach(async () => {
  vi.resetAllMocks();
  vi.mocked(invoke).mockResolvedValueOnce({ connections: [saved, other] });
  document.body.append(root);
  app = createApp(MysqlDirectConnection);
  app.mount(root);
  await settle();
});
afterEach(() => {
  app.unmount();
  root.remove();
});
it('在标题栏中把新增连接放在刷新状态之后', () => {
  const refresh = root.querySelector('header [aria-label="刷新 MySQL 直连状态"]');
  expect(refresh?.nextElementSibling).toBe(button('新增连接'));
});
it('新增默认禁用且记住密码，取消勾选后保存只提交配置', async () => {
  button('新增连接').click();
  await nextTick();
  expect(rememberPassword().checked).toBe(true);
  expect(root.textContent).toContain('在此设备记住密码');
  expect(root.textContent).not.toContain('本机私有文件中明文保存');
  rememberPassword().click();
  expect(button('保存连接').disabled).toBe(true);
  expect(checkedTlsMode()).toBe('verifyIdentity');
  expect(tlsModeInputs().map((item) => item.value)).toEqual([
    'verifyIdentity',
    'required',
    'disabled',
  ]);
  const input = {
    name: '开发库',
    host: 'dev.invalid',
    databases: [],
    username: 'dev',
    port: 3306,
    enabled: false,
    tlsMode: 'verifyIdentity',
  };
  const credentials = { password: 'fixture', rememberPassword: false };
  for (const name of ['name', 'host', 'username'] as const) fill(name, input[name]);
  fill('password', credentials.password);
  await nextTick();
  expect(button('保存连接').disabled).toBe(true);
  vi.mocked(invoke).mockResolvedValueOnce({ databases: ['dev', 'shared', 'dev'] });
  button('测试连接').click();
  await settle();
  expect(invoke).toHaveBeenLastCalledWith('mysql_direct_test', {
    connection: { ...input, ...credentials },
  });
  expect(invoke).toHaveBeenCalledTimes(2);
  expect(root.textContent).toContain('测试连接成功');
  expect(databaseNames()).toEqual(['dev', 'shared']);
  expect(selectedDatabases()).toEqual([]);
  expect(button('保存连接').disabled).toBe(true);
  databaseInput('dev').click();
  await nextTick();
  databaseInput('shared').click();
  await nextTick();
  const connection = { ...input, databases: ['dev', 'shared'] };
  vi.mocked(invoke).mockResolvedValueOnce({
    connections: [
      saved,
      other,
      { ...connection, id: 'new', hasPassword: false, sessionReady: false },
    ],
  });
  button('保存连接').click();
  await settle();
  expect(invoke).toHaveBeenLastCalledWith('mysql_direct_save', {
    connection: { ...connection, rememberPassword: false },
  });
  expect(root.textContent).toContain('dev、shared');
  expect(root.querySelector('form')).toBeNull();
  expect(root.textContent).toContain('开发库');
  expect(root.textContent).toContain('归档库');
});
it('大量数据库分批展示并可搜索全量，隐藏的选择仍随保存提交', async () => {
  button('编辑').click();
  await nextTick();
  const manyDatabases = Array.from({ length: 5000 }, (_, index) => `tenant_${index}`);
  vi.mocked(invoke).mockResolvedValueOnce({ databases: manyDatabases });
  button('测试连接').click();
  await settle();
  expect(databaseInputs().length).toBe(100);
  expect(root.textContent).toContain('已选 1 / 5001');
  button('显示更多数据库').click();
  await nextTick();
  expect(databaseInputs().length).toBe(200);

  fill('databaseSearch', '  TENANT_4999  ');
  await nextTick();
  expect(databaseNames()).toEqual(['tenant_4999']);
  expect(root.textContent).toContain('已选 1 / 5001');
  databaseInput('tenant_4999').click();
  await nextTick();
  fill('databaseSearch', 'missing');
  await nextTick();
  expect(root.textContent).toContain('没有匹配的数据库');
  expect(root.textContent).toContain('已选 2 / 5001');
  expect(button('保存连接').disabled).toBe(false);
  fill('databaseSearch', '');
  await nextTick();
  expect(databaseInputs().length).toBe(100);
  expect(databaseInput(legacyDatabase).checked).toBe(true);
  vi.mocked(invoke).mockResolvedValueOnce({ connections: [saved, other] });
  button('保存连接').click();
  await settle();
  expect(invoke).toHaveBeenLastCalledWith('mysql_direct_save', {
    connection: {
      ...savedConnection,
      databases: [legacyDatabase, 'tenant_4999'],
      tlsMode: 'verifyIdentity',
    },
  });
});

it('编辑多库连接时保留旧选择，可取消更改并重新选择', async () => {
  expect(root.querySelectorAll('.mysql-row p')[1]?.textContent?.trim()).toBe(
    'reader@db.invalid:3306 / archive、history',
  );
  const editOther = () =>
    root.querySelectorAll<HTMLButtonElement>('.mysql-row .row-actions button')[2].click();
  editOther();
  await nextTick();
  expect(selectedDatabases()).toEqual(['archive', 'history']);
  vi.mocked(invoke).mockResolvedValueOnce({ databases: ['history', 'reports'] });
  button('测试连接').click();
  await settle();
  databaseInput('archive').click();
  await nextTick();
  databaseInput('reports').click();
  await nextTick();
  button('取消').click();
  await nextTick();
  editOther();
  await nextTick();
  expect(selectedDatabases()).toEqual(['archive', 'history']);
  expect(databaseNames()).not.toContain('reports');
  databaseInput('archive').click();
  await nextTick();
  databaseInput('history').click();
  await nextTick();
  expect(button('保存连接').disabled).toBe(true);
  databaseInput('history').click();
  await nextTick();
  vi.mocked(invoke).mockResolvedValueOnce({ connections: [saved, other] });
  button('保存连接').click();
  await settle();
  expect(invoke).toHaveBeenLastCalledWith('mysql_direct_save', {
    connection: {
      ...savedConnection,
      id: other.id,
      name: other.name,
      databases: ['history'],
      tlsMode: 'verifyIdentity',
    },
  });
});

it.each([
  ['主机', () => fill('host', 'other.invalid')],
  ['端口', () => fill('port', '3307')],
  ['用户名', () => fill('username', 'another-user')],
  ['密码', () => fill('password', 'new-fixture')],
  [
    'TLS',
    () =>
      tlsModeInputs()
        .find((item) => item.value === 'required')!
        .click(),
  ],
] as const)('%s变更后，必须重新测试以获取数据库候选', async (_, changeConnection) => {
  button('新增连接').click();
  await nextTick();
  fill('name', '测试连接');
  fill('host', 'db.invalid');
  fill('username', 'reader');
  fill('password', 'fixture');
  await nextTick();
  vi.mocked(invoke).mockResolvedValueOnce({ databases: ['previous'] });
  button('测试连接').click();
  await settle();
  databaseInput('previous').click();
  await nextTick();
  changeConnection();
  await nextTick();
  expect(databaseNames()).toEqual([]);
  expect(button('保存连接').disabled).toBe(true);
  expect(root.textContent).toContain('测试连接以获取数据库');
  vi.mocked(invoke).mockResolvedValueOnce({ databases: ['current'] });
  button('测试连接').click();
  await settle();
  expect(invoke).toHaveBeenLastCalledWith('mysql_direct_test', {
    connection: expect.objectContaining({ databases: [] }),
  });
  expect(databaseNames()).toEqual(['current']);
  expect(selectedDatabases()).toEqual([]);
});

it('端点变更后不会把旧配置的库带到新服务器，清除密码也会使候选失效', async () => {
  button('编辑').click();
  await nextTick();
  vi.mocked(invoke).mockResolvedValueOnce({ databases: [legacyDatabase, 'discovered'] });
  button('测试连接').click();
  await settle();
  databaseInput('discovered').click();
  await nextTick();
  root.querySelector<HTMLInputElement>('[name=useEmptyPassword]')!.click();
  await nextTick();
  expect(databaseNames()).toEqual([legacyDatabase]);
  expect(selectedDatabases()).toEqual([legacyDatabase]);
  fill('host', 'other.invalid');
  await nextTick();
  expect(databaseNames()).toEqual([]);
  expect(button('保存连接').disabled).toBe(true);
  vi.mocked(invoke).mockResolvedValueOnce({ databases: [] });
  button('测试连接').click();
  await settle();
  expect(invoke).toHaveBeenLastCalledWith('mysql_direct_test', {
    connection: expect.objectContaining({ databases: [], password: '' }),
  });
  expect(root.textContent).toContain('当前账号未发现可选数据库');
  expect(button('保存连接').disabled).toBe(true);
});

it('忽略连接参数变化前发起的测试结果', async () => {
  button('编辑').click();
  await nextTick();
  let resolveTest!: (result: { databases: string[] }) => void;
  vi.mocked(invoke).mockReturnValueOnce(new Promise((resolve) => (resolveTest = resolve)));
  button('测试连接').click();
  await nextTick();
  fill('host', 'other.invalid');
  resolveTest({ databases: ['outdated'] });
  await settle();
  expect(databaseNames()).toEqual([]);
  expect(button('保存连接').disabled).toBe(true);
  expect(root.textContent).not.toContain('测试连接成功');
});

it('旧连接默认严格校验，可停用，保留原密码且不会将其复用于变更的端点', async () => {
  button('编辑').click();
  await nextTick();
  expect(checkedTlsMode()).toBe('verifyIdentity');
  expect(root.querySelector<HTMLInputElement>('[name=password]')!.value).toBe('');
  fill('host', 'other.invalid');
  await nextTick();
  expect(button('测试连接').disabled).toBe(true);
  fill('host', saved.host);
  root.querySelector<HTMLInputElement>('[name=enabled]')!.click();
  await nextTick();
  vi.mocked(invoke).mockResolvedValueOnce({ connections: [{ ...saved, enabled: false }, other] });
  button('保存连接').click();
  await settle();
  expect(invoke).toHaveBeenLastCalledWith('mysql_direct_save', {
    connection: { ...savedConnection, enabled: false, tlsMode: 'verifyIdentity' },
  });
  expect(root.textContent).toContain('1 / 2 可用');
});
it.each([
  { sessionReady: true, passwordRemembered: undefined, checked: false, available: '2 / 2 可用' },
  { sessionReady: true, passwordRemembered: false, checked: false, available: '2 / 2 可用' },
  { sessionReady: false, passwordRemembered: true, checked: true, available: '1 / 2 可用' },
])(
  '编辑按持久状态 $passwordRemembered 回显，连接可用性独立判断',
  async ({ sessionReady, passwordRemembered, checked, available }) => {
    vi.mocked(invoke).mockResolvedValueOnce({
      connections: [{ ...saved, sessionReady, passwordRemembered }, other],
    });
    root.querySelector<HTMLButtonElement>('[aria-label="刷新 MySQL 直连状态"]')!.click();
    await settle();
    expect(root.textContent).toContain(available);
    button('编辑').click();
    await nextTick();
    expect(rememberPassword().checked).toBe(checked);
    expect(root.querySelector<HTMLInputElement>('[name=password]')?.value).toBe('');
    expect(button('测试连接').disabled).toBe(true);
  },
);

it('勾选后保存若未实际持久化，提示配置已保存但未确认密码已保存', async () => {
  button('编辑').click();
  await nextTick();
  expect(rememberPassword().checked).toBe(true);
  vi.mocked(invoke).mockResolvedValueOnce({
    connections: [{ ...saved, passwordRemembered: false }, other],
  });
  button('保存连接').click();
  await settle();
  expect(root.textContent).toContain('未确认密码已保存到此设备');
  button('编辑').click();
  await nextTick();
  expect(rememberPassword().checked).toBe(false);
});

it('保存失败时提示重试且不展示命令原始内容', async () => {
  button('编辑').click();
  await nextTick();
  vi.mocked(invoke).mockRejectedValueOnce('private fixture');
  button('保存连接').click();
  await settle();
  expect(root.querySelector('[role=alert]')?.textContent).toContain('保存失败');
  expect(root.textContent).not.toContain('private fixture');
  expect(root.querySelector('form')).not.toBeNull();
});

it('取消记住密码后，须提供当次测试凭据，保存清除会话且保留已选库', async () => {
  button('编辑').click();
  await nextTick();
  expect(rememberPassword().checked).toBe(true);
  rememberPassword().click();
  await nextTick();
  expect(button('测试连接').disabled).toBe(true);
  expect(selectedDatabases()).toEqual([legacyDatabase]);
  fill('password', 'test-only');
  await nextTick();
  vi.mocked(invoke).mockResolvedValueOnce({ databases: [legacyDatabase, 'reports'] });
  button('测试连接').click();
  await settle();
  const connection = { ...savedConnection, tlsMode: 'verifyIdentity', rememberPassword: false };
  expect(invoke).toHaveBeenLastCalledWith('mysql_direct_test', {
    connection: { ...connection, password: 'test-only' },
  });
  databaseInput('reports').click();
  await nextTick();
  vi.mocked(invoke).mockResolvedValueOnce({
    connections: [
      { ...saved, hasPassword: false, sessionReady: false, passwordRemembered: false },
      other,
    ],
  });
  button('保存连接').click();
  await settle();
  expect(invoke).toHaveBeenLastCalledWith('mysql_direct_save', {
    connection: { ...connection, databases: [legacyDatabase, 'reports'] },
  });
  expect(root.textContent).toContain('需重新输入密码');
});
it('重启后需要重新输入密码；可只编辑配置，测试不会恢复会话', async () => {
  const pending = { ...saved, hasPassword: false, sessionReady: false, passwordRemembered: false };
  vi.mocked(invoke).mockResolvedValueOnce({ connections: [pending, other] });
  root.querySelector<HTMLButtonElement>('[aria-label="刷新 MySQL 直连状态"]')!.click();
  await settle();
  expect(root.textContent).toContain('1 / 2 可用');
  expect(root.querySelector('.mysql-row')?.textContent).toContain('已启用');
  expect(root.querySelector('.mysql-row')?.textContent).toContain('需重新输入密码');
  button('编辑').click();
  await nextTick();
  expect(rememberPassword().checked).toBe(false);
  expect(button('测试连接').disabled).toBe(true);
  expect(button('保存连接').disabled).toBe(false);
  expect(root.textContent).toContain('保存只保留配置');

  root.querySelector<HTMLInputElement>('[name=enabled]')!.click();
  vi.mocked(invoke).mockResolvedValueOnce({ connections: [{ ...pending, enabled: false }, other] });
  await nextTick();
  button('保存连接').click();
  await settle();
  expect(invoke).toHaveBeenLastCalledWith('mysql_direct_save', {
    connection: {
      ...savedConnection,
      enabled: false,
      tlsMode: 'verifyIdentity',
      rememberPassword: false,
    },
  });
  button('编辑').click();
  await nextTick();
  fill('password', 'fixture');
  await nextTick();
  vi.mocked(invoke).mockResolvedValueOnce({ databases: [legacyDatabase] });
  button('测试连接').click();
  await settle();
  expect(invoke).toHaveBeenLastCalledWith('mysql_direct_test', {
    connection: {
      ...savedConnection,
      enabled: false,
      tlsMode: 'verifyIdentity',
      rememberPassword: false,
      password: 'fixture',
    },
  });
  expect(root.textContent).toContain('需重新输入密码');
  expect(
    vi.mocked(invoke).mock.calls.filter(([command]) => command === 'mysql_direct_save'),
  ).toHaveLength(1);
  root.querySelector<HTMLInputElement>('[name=enabled]')!.click();
  rememberPassword().click();
  await nextTick();
  vi.mocked(invoke).mockResolvedValueOnce({ connections: [saved, other] });
  button('保存连接').click();
  await settle();
  expect(invoke).toHaveBeenLastCalledWith('mysql_direct_save', {
    connection: { ...savedConnection, tlsMode: 'verifyIdentity', password: 'fixture' },
  });
  expect(root.textContent).toContain('2 / 2 可用');
  button('编辑').click();
  await nextTick();
  expect(root.querySelector<HTMLInputElement>('[name=password]')!.value).toBe('');
});
it('新增须明确使用空密码；勾选并保存后空密码会话也可复用', async () => {
  button('新增连接').click();
  await nextTick();
  fill('name', '无密码连接');
  fill('host', 'db.invalid');
  fill('username', 'reader');
  await nextTick();
  expect(button('测试连接').disabled).toBe(true);
  root.querySelector<HTMLInputElement>('[name=useEmptyPassword]')!.click();
  await nextTick();
  expect(root.textContent).toContain('使用空密码');
  expect(root.querySelector<HTMLInputElement>('[name=password]')!.disabled).toBe(true);
  vi.mocked(invoke).mockResolvedValueOnce({ databases: ['public_data'] });
  button('测试连接').click();
  await settle();
  expect(invoke).toHaveBeenLastCalledWith('mysql_direct_test', {
    connection: expect.objectContaining({ password: '' }),
  });
  databaseInput('public_data').click();
  root.querySelector<HTMLInputElement>('[name=enabled]')!.click();
  await nextTick();
  const empty = {
    ...savedConnection,
    name: '无密码连接',
    databases: ['public_data'],
    tlsMode: 'verifyIdentity',
  };
  const { id, rememberPassword: remember, ...newConnection } = empty;
  vi.mocked(invoke).mockResolvedValueOnce({
    connections: [
      { ...newConnection, id, hasPassword: false, sessionReady: true, passwordRemembered: true },
      other,
    ],
  });
  button('保存连接').click();
  await settle();
  expect(invoke).toHaveBeenLastCalledWith('mysql_direct_save', {
    connection: { ...newConnection, rememberPassword: remember, password: '' },
  });
  expect(root.textContent).toContain('2 / 2 可用');
  button('编辑').click();
  await nextTick();
  vi.mocked(invoke).mockResolvedValueOnce({ databases: ['public_data'] });
  button('测试连接').click();
  await settle();
  expect(invoke).toHaveBeenLastCalledWith('mysql_direct_test', { connection: empty });
});
it('选择仅加密时提示中间人风险，测试和保存均提交所选模式', async () => {
  button('编辑').click();
  await nextTick();
  expect(root.textContent).not.toContain('中间人攻击');
  tlsModeInputs()
    .find((item) => item.value === 'required')!
    .click();
  await nextTick();
  expect(root.textContent).toContain('中间人攻击');

  expect(button('测试连接').disabled).toBe(true);
  fill('password', 'fixture');
  await nextTick();
  const connection = { ...savedConnection, tlsMode: 'required', password: 'fixture' };
  vi.mocked(invoke).mockResolvedValueOnce({ databases: [legacyDatabase] });
  button('测试连接').click();
  await settle();
  expect(invoke).toHaveBeenLastCalledWith('mysql_direct_test', { connection });

  vi.mocked(invoke).mockResolvedValueOnce({
    connections: [{ ...saved, tlsMode: 'required' }, other],
  });
  button('保存连接').click();
  await settle();
  expect(invoke).toHaveBeenLastCalledWith('mysql_direct_save', { connection });

  button('编辑').click();
  await nextTick();
  expect(checkedTlsMode()).toBe('required');
  tlsModeInputs()
    .find((item) => item.value === 'verifyIdentity')!
    .click();
  await nextTick();
  expect(checkedTlsMode()).toBe('verifyIdentity');
  expect(root.textContent).not.toContain('中间人攻击');
  expect(button('测试连接').disabled).toBe(true);
  fill('password', 'fixture');
  await nextTick();
  vi.mocked(invoke).mockResolvedValueOnce({ databases: [legacyDatabase] });
  button('测试连接').click();
  await settle();
  expect(invoke).toHaveBeenLastCalledWith('mysql_direct_test', {
    connection: { ...savedConnection, tlsMode: 'verifyIdentity', password: 'fixture' },
  });
});
it('可为单个连接手动禁用 TLS，显示明文风险，并在回读时保留该模式', async () => {
  button('编辑').click();
  await nextTick();
  tlsModeInputs()
    .find((item) => item.value === 'disabled')!
    .click();
  await nextTick();
  expect(
    tlsModeInputs()
      .filter((item) => item.checked)
      .map((item) => item.value),
  ).toEqual(['disabled']);
  expect(root.querySelector('#mysql-direct-tls-plaintext')?.textContent).toContain('明文传输');
  expect(button('测试连接').disabled).toBe(true);
  fill('password', 'fixture');
  await nextTick();
  const connection = { ...savedConnection, tlsMode: 'disabled', password: 'fixture' };
  vi.mocked(invoke).mockResolvedValueOnce({ databases: [legacyDatabase] });
  button('测试连接').click();
  await settle();
  expect(invoke).toHaveBeenLastCalledWith('mysql_direct_test', { connection });
  vi.mocked(invoke).mockResolvedValueOnce({
    connections: [{ ...saved, tlsMode: 'disabled' }, other],
  });
  button('保存连接').click();
  await settle();
  expect(invoke).toHaveBeenLastCalledWith('mysql_direct_save', { connection });
  expect(root.querySelector('.mysql-row')?.textContent).toContain('TLS 已禁用');

  button('编辑').click();
  await nextTick();
  expect(checkedTlsMode()).toBe('disabled');
  expect(root.querySelector('#mysql-direct-tls-plaintext')).toBeTruthy();
  button('取消').click();
  await nextTick();
  root.querySelectorAll<HTMLButtonElement>('.mysql-row .row-actions button')[2].click();
  await nextTick();
  expect(checkedTlsMode()).toBe('verifyIdentity');
  expect(root.querySelector('#mysql-direct-tls-plaintext')).toBeNull();
});
it('连接测试显示已知错误分类，不回显未知错误，也不改变 TLS 模式', async () => {
  button('编辑').click();
  await nextTick();
  vi.mocked(invoke).mockRejectedValueOnce('MySQL 服务器不支持 TLS');
  button('测试连接').click();
  await settle();
  expect(root.querySelector('[role=alert]')?.textContent).toBe('MySQL 服务器不支持 TLS');
  expect(invoke).toHaveBeenCalledTimes(2);
  expect(invoke).toHaveBeenLastCalledWith('mysql_direct_test', {
    connection: expect.objectContaining({ tlsMode: 'verifyIdentity' }),
  });
  expect(checkedTlsMode()).toBe('verifyIdentity');

  vi.mocked(invoke).mockRejectedValueOnce('fixture-sensitive-error');
  button('测试连接').click();
  await settle();
  expect(root.querySelector('[role=alert]')?.textContent).toContain('连接测试失败');
  expect(root.textContent).not.toContain('fixture-sensitive-error');
  expect(checkedTlsMode()).toBe('verifyIdentity');
});
it('删除需再次确认且只提交目标 ID，错误不显示驱动原文', async () => {
  button('删除').click();
  await nextTick();
  expect(invoke).toHaveBeenCalledTimes(1);
  vi.mocked(invoke).mockRejectedValueOnce(new Error('fixture-sensitive-error'));
  button('确认删除').click();
  await settle();
  expect(root.querySelector('[role=alert]')?.textContent).toContain('删除失败');
  expect(root.textContent).not.toContain('fixture-sensitive-error');
  vi.mocked(invoke).mockResolvedValueOnce({ connections: [other] });
  button('确认删除').click();
  await settle();
  expect(invoke).toHaveBeenLastCalledWith('mysql_direct_remove', { connectionId: saved.id });
  expect(root.textContent).not.toContain(saved.name);
  expect(root.textContent).toContain(other.name);
});
