// @vitest-environment happy-dom
import { createApp, nextTick } from 'vue';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { invoke } from '@tauri-apps/api/core';
import SqlpadConnection from './SqlpadConnection.vue';

vi.mock('@tauri-apps/api/core', () => ({ isTauri: () => true, invoke: vi.fn() }));
const offline = {
  connected: false,
  username: null,
  remembered: false,
  warning: null,
  baseUrl: 'https://fixture.invalid',
  connections: [],
  selectedId: null,
};
const online = {
  ...offline,
  connected: true,
  connections: ['one', 'two'].map((id) => ({ id, name: `连接 ${id}`, driver: 'test' })),
};
const root = document.createElement('div');
let app: ReturnType<typeof createApp>;
async function settle() {
  await Promise.resolve();
  await nextTick();
}
async function mount() {
  document.body.append(root);
  app = createApp(SqlpadConnection);
  app.mount(root);
  await settle();
}
async function togglePicker() {
  root.querySelector<HTMLButtonElement>('[aria-controls="sqlpad-picker"]')!.click();
  await nextTick();
}
function tag(id: string) {
  return root.querySelector<HTMLButtonElement>(`.selected-connections button[value="${id}"]`)!;
}
function fill(type: string, value: string) {
  const input = root.querySelector<HTMLInputElement>(`input[type=${type}]`)!;
  input.value = value;
  input.dispatchEvent(new Event('input'));
}
function submit() {
  root.querySelector('form')!.dispatchEvent(new Event('submit', { cancelable: true }));
}
beforeEach(() => vi.resetAllMocks());
afterEach(() => {
  app.unmount();
  root.remove();
  vi.restoreAllMocks();
});

it('只向独立登录命令发送一次凭据，失败时清空表单并隐藏原始错误', async () => {
  const saved = vi.spyOn(Storage.prototype, 'setItem');
  vi.mocked(invoke).mockResolvedValue(offline);
  await mount();
  const email = 'test@example.invalid';
  const password = 'fixture-password-only';
  fill('email', email);
  fill('password', password);
  for (const url of [
    'http://fixture.invalid',
    'https://name:secret@fixture.invalid',
    'https://fixture.invalid/api',
    'https://fixture.invalid/?token=x',
  ]) {
    fill('url', url);
    submit();
    expect(invoke).toHaveBeenCalledTimes(1);
  }
  vi.mocked(invoke).mockRejectedValueOnce(new Error(`${email} ${password}`));
  fill('url', `${offline.baseUrl}/`);
  submit();
  await settle();
  expect(invoke).toHaveBeenLastCalledWith('sqlpad_login', {
    baseUrl: offline.baseUrl,
    email,
    password,
    remember: false,
    rememberPassword: false,
  });
  expect(root.textContent).toContain('登录失败');
  expect(root.textContent).not.toContain(password);
  expect(root.textContent).not.toContain(email);
  root.querySelector('button')!.click();
  await settle();
  for (const field of root.querySelectorAll<HTMLInputElement>(
    'input[type=email],input[type=password]',
  )) {
    expect(field.value).toBe('');
  }
  expect(saved).not.toHaveBeenCalled();
});

it('多选与默认库变更均需重新确认，保存后采用返回的授权和默认库', async () => {
  vi.mocked(invoke).mockResolvedValueOnce({ ...online, selectedId: 'one' });
  await mount();
  await togglePicker();
  const checkbox = (id: string) => root.querySelector<HTMLInputElement>(`input[value="${id}"]`)!;
  const confirm = () => root.querySelector<HTMLInputElement>('#sqlpad-confirm')!;
  const save = root.querySelector<HTMLButtonElement>('.actions .primary')!;
  expect(checkbox('one').checked).toBe(true);
  checkbox('two').click();
  await nextTick();
  expect(root.querySelector('#sqlpad-auto-approve')).toBeNull();
  expect(save.disabled).toBe(true);
  confirm().click();
  await nextTick();
  expect(save.disabled).toBe(false);
  tag('two').click();
  await nextTick();
  expect(save.disabled).toBe(true);
  confirm().click();
  await nextTick();
  vi.mocked(invoke).mockResolvedValueOnce({
    ...online,
    allowedIds: ['one', 'two'],
    selectedId: 'one',
    autoApprove: false,
  });
  save.click();
  await settle();
  expect(invoke).toHaveBeenLastCalledWith('sqlpad_set_connections', {
    allowedIds: ['one', 'two'],
    defaultId: 'two',
  });
  expect(tag('one').getAttribute('aria-pressed')).toBe('true');
  expect(tag('two').getAttribute('aria-pressed')).toBe('false');
  expect(root.querySelector<HTMLInputElement>('#sqlpad-auto-approve')?.checked).toBe(false);
  expect(root.querySelector('.selected-connections')?.textContent).toContain('连接 one（默认）');
  expect(root.querySelector('.selected-connections')?.textContent).toContain('连接 two');
  root.querySelector<HTMLInputElement>('#sqlpad-auto-approve')!.click();
  expect(invoke).toHaveBeenLastCalledWith('sqlpad_set_auto_approve', {
    connectionId: 'one',
    allowedIds: ['one', 'two'],
    enabled: true,
  });
  expect(save.disabled).toBe(true);
});

it('首次勾选时将该连接设为默认库', async () => {
  vi.mocked(invoke).mockResolvedValueOnce({ ...online, allowedIds: [] });
  await mount();
  await togglePicker();
  root.querySelector<HTMLInputElement>('input[value="two"]')!.click();
  await nextTick();
  expect(tag('two').textContent).toContain('（默认）');
});

it('移除默认库后必须手选新默认库，清空全部授权前须再次确认', async () => {
  vi.mocked(invoke).mockResolvedValueOnce({
    ...online,
    allowedIds: ['one', 'two'],
    selectedId: 'one',
  });
  await mount();
  await togglePicker();
  const save = root.querySelector<HTMLButtonElement>('.actions .primary')!;
  root.querySelector<HTMLInputElement>('input[value="one"]')!.click();
  await nextTick();
  expect(root.textContent).toContain('请点击标签选择默认库');
  root.querySelector<HTMLInputElement>('#sqlpad-confirm')!.click();
  await nextTick();
  expect(save.disabled).toBe(true);
  save.click();
  expect(invoke).toHaveBeenCalledTimes(1);
  tag('two').click();
  await nextTick();
  expect(save.disabled).toBe(true);
  root.querySelector<HTMLInputElement>('#sqlpad-confirm')!.click();
  await nextTick();
  expect(save.disabled).toBe(false);
  root.querySelector<HTMLInputElement>('input[value="two"]')!.click();
  await nextTick();
  expect(save.disabled).toBe(true);
  expect(root.textContent).toContain('清空所有只读连接授权');
  root.querySelector<HTMLInputElement>('#sqlpad-confirm')!.click();
  await nextTick();
  vi.mocked(invoke).mockResolvedValueOnce({ ...online, allowedIds: [], selectedId: null });
  save.click();
  await settle();
  expect(invoke).toHaveBeenLastCalledWith('sqlpad_set_connections', {
    allowedIds: [],
    defaultId: null,
  });
  expect(root.querySelector('#sqlpad-auto-approve')).toBeNull();
  expect(save.disabled).toBe(true);
});

it.each([
  { remembered: true, warning: null, label: '已记住登录' },
  { remembered: false, warning: '无法记住登录，会话仅保存在内存中。', label: '仅本次会话' },
])('勾选记住登录后展示实际保存状态 $label', async ({ remembered, warning, label }) => {
  vi.mocked(invoke)
    .mockResolvedValueOnce(offline)
    .mockResolvedValueOnce({ ...online, username: 'account@example.invalid', remembered, warning });
  await mount();
  const checkbox = root.querySelector<HTMLInputElement>('form input[type=checkbox]')!;
  expect(checkbox.checked).toBe(false);
  checkbox.click();
  fill('email', 'fixture@example.invalid');
  fill('password', 'test-only');
  submit();
  await settle();
  expect(invoke).toHaveBeenLastCalledWith('sqlpad_login', {
    baseUrl: offline.baseUrl,
    email: 'fixture@example.invalid',
    password: 'test-only',
    remember: true,
    rememberPassword: false,
  });
  expect(root.querySelector('header')?.textContent).toContain('已登录');
  expect(Array.from(root.querySelectorAll('dt'), (item) => item.textContent)).toEqual([
    'SQLPad URL',
    '登录用户',
    '默认库',
  ]);
  expect(root.querySelectorAll('dd')[1]?.textContent).toBe('account@example.invalid');
  expect(root.querySelector('.connection-summary + [role=status]')?.textContent).toContain(label);
  if (remembered) expect(root.textContent).toContain('恢复选中的连接，免审批需重新开启');
  if (warning) expect(root.textContent).toContain(warning);
  vi.mocked(invoke).mockResolvedValueOnce(offline);
  root.querySelector<HTMLButtonElement>('header button.negative')!.click();
  await settle();
  expect(root.querySelector<HTMLInputElement>('form input[type=checkbox]')?.checked).toBe(false);
  if (warning) expect(root.textContent).not.toContain(warning);
});

it('记住密码须主动选择，包含记住会话，只展示是否保存成功', async () => {
  vi.mocked(invoke)
    .mockResolvedValueOnce(offline)
    .mockResolvedValueOnce({ ...online, remembered: true, passwordRemembered: true });
  await mount();
  const [session, secret] = root.querySelectorAll<HTMLInputElement>('form input[type=checkbox]');
  expect(secret.checked).toBe(false);
  secret.click();
  await settle();
  expect(session.checked).toBe(true);
  session.click();
  await settle();
  expect(secret.checked).toBe(false);
  secret.click();
  fill('email', 'fixture@example.invalid');
  fill('password', 'test-only');
  submit();
  await settle();
  expect(invoke).toHaveBeenLastCalledWith('sqlpad_login', {
    baseUrl: offline.baseUrl,
    email: 'fixture@example.invalid',
    password: 'test-only',
    remember: true,
    rememberPassword: true,
  });
  expect(root.textContent).toContain('已记住密码');
  expect(root.textContent).not.toContain('test-only');
});

it('免审批默认关闭，仅主动操作时向后端授权当前连接', async () => {
  const selected = { ...online, selectedId: 'one', autoApprove: false };
  vi.mocked(invoke).mockResolvedValueOnce(selected);
  await mount();
  const toggle = root.querySelector<HTMLInputElement>('[aria-label="已选库免审批"]')!;
  expect(toggle.checked).toBe(false);
  expect(invoke).toHaveBeenCalledTimes(1);
  for (const enabled of [true, false]) {
    vi.mocked(invoke).mockResolvedValueOnce({ ...selected, autoApprove: enabled });
    toggle.click();
    await settle();
    expect(invoke).toHaveBeenLastCalledWith('sqlpad_set_auto_approve', {
      connectionId: 'one',
      allowedIds: ['one'],
      enabled,
    });
    expect(toggle.checked).toBe(enabled);
  }
});

it('使用本次凭据独立登录，刷新发现会话失效后移除连接信息', async () => {
  vi.mocked(invoke)
    .mockResolvedValueOnce(offline)
    .mockResolvedValueOnce(online)
    .mockResolvedValueOnce(offline);
  await mount();
  fill('email', 'fixture@example.invalid');
  fill('password', 'test-only');
  submit();
  await settle();
  expect(root.querySelector('.selected-connections')).toBeTruthy();
  expect(root.querySelectorAll('dd')[1]?.textContent).toBe('未知');
  expect(root.textContent).not.toContain('fixture@example.invalid');
  expect(root.querySelector('[type=password]')).toBeNull();
  root.querySelector('header button')!.dispatchEvent(new Event('click'));
  await settle();
  expect(root.querySelector('.selected-connections')).toBeNull();
  expect(root.textContent).toContain('未登录');
  expect(root.textContent).not.toContain('尚未登录或会话已失效');
  expect(root.querySelector<HTMLInputElement>('[type=email]')?.value).toBe('');
  expect(root.querySelector<HTMLInputElement>('[type=password]')?.value).toBe('');
  expect(vi.mocked(invoke).mock.calls.map(([command]) => command)).toEqual([
    'sqlpad_status',
    'sqlpad_login',
    'sqlpad_status',
  ]);
});

it('候选库列表默认折叠，搜索只过滤显示而不丢失勾选', async () => {
  const connections = Array.from({ length: 48 }, (_, i) => ({
    id: `db-${i}`,
    name: `库 ${i}`,
    driver: 'mysql',
  }));
  vi.mocked(invoke).mockResolvedValue({
    ...online,
    connections,
    allowedIds: ['db-1'],
    selectedId: 'db-1',
  });
  await mount();
  expect(root.querySelector('#sqlpad-picker')).toBeNull();
  expect(root.textContent).toContain('已选 1 / 48');
  await togglePicker();
  fill('search', 'DB-47');
  await nextTick();
  const rows = () => root.querySelectorAll<HTMLInputElement>('#sqlpad-picker input[type=checkbox]');
  expect(rows()).toHaveLength(1);
  rows()[0].click();
  await nextTick();
  fill('search', '不存在');
  await nextTick();
  expect(root.textContent).toContain('没有匹配的连接');
  await togglePicker();
  expect(root.textContent).toContain('已选 2 / 48');
  await togglePicker();
  expect(rows()).toHaveLength(48);
  expect([...rows()].filter((r) => r.checked).map((r) => r.value)).toEqual(['db-1', 'db-47']);
  expect(invoke).toHaveBeenCalledTimes(1);
});

it('点击已授权库标签立即切换默认值，不重新登录或保存授权范围', async () => {
  const original = { ...online, allowedIds: ['one', 'two'], selectedId: 'one' };
  vi.mocked(invoke)
    .mockResolvedValueOnce(original)
    .mockResolvedValueOnce({ ...original, selectedId: 'two' });
  await mount();
  tag('two').click();
  await settle();
  expect(invoke).toHaveBeenLastCalledWith('sqlpad_set_default_connection', { connectionId: 'two' });
  expect(invoke).toHaveBeenCalledTimes(2);
  expect(tag('two').getAttribute('aria-pressed')).toBe('true');
  expect(root.querySelector('#sqlpad-confirm')).toBeNull();
});
