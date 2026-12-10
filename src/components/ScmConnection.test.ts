// @vitest-environment happy-dom
import { createApp, h, nextTick } from 'vue';
import { beforeEach, expect, it, vi } from 'vitest';
import ScmConnection from './ScmConnection.vue';
import { api } from '../api';
const env = vi.hoisted(() => ({ desktop: true }));
vi.mock('../api', () => ({
  get desktop() {
    return env.desktop;
  },
  api: {
    scmStatus: vi.fn(),
    scmLogin: vi.fn(),
    scmLogout: vi.fn(),
    logScmStatus: vi.fn(),
    logScmLogin: vi.fn(),
    logScmLogout: vi.fn(),
  },
}));
const status = {
  connected: true,
  baseUrl: 'https://example.invalid',
  username: 'example',
  remembered: false,
  passwordRemembered: false,
  message: null,
};
async function flush() {
  for (let i = 0; i < 5; i++) {
    await Promise.resolve();
    await nextTick();
  }
}
function mount(scope: 'project' | 'logs' = 'project') {
  const root = document.createElement('div');
  const changed = vi.fn();
  const app = createApp({ render: () => h(ScmConnection, { scope, onChange: changed }) });
  app.mount(root);
  return { root, changed, close: () => app.unmount() };
}
beforeEach(() => {
  vi.resetAllMocks();
  env.desktop = true;
  vi.mocked(api.scmStatus).mockResolvedValue({ ...status, connected: false });
  vi.mocked(api.scmLogin).mockResolvedValue(status);
});
it('恢复有效会话后仅显示地址、用户名及状态操作，不显示登录表单', async () => {
  vi.mocked(api.scmStatus).mockResolvedValueOnce(status);
  const panel = mount();
  try {
    await flush();
    expect(panel.root.querySelector('form')).toBeNull();
    expect(panel.root.querySelector('input')).toBeNull();
    expect(panel.root.querySelector('.connection-summary')?.textContent).toContain(status.baseUrl);
    expect(panel.root.querySelector('.connection-summary')?.textContent).toContain(status.username);
    expect(
      [...panel.root.querySelectorAll('header button')].map((button) => button.textContent?.trim()),
    ).toEqual(['刷新状态', '退出登录']);
    expect(api.scmLogin).not.toHaveBeenCalled();
  } finally {
    panel.close();
  }
});
it('检查初始会话期间不闪现登录表单', async () => {
  let finish!: (value: typeof status) => void;
  vi.mocked(api.scmStatus).mockReturnValueOnce(
    new Promise((resolve) => {
      finish = resolve;
    }),
  );
  const panel = mount();
  try {
    await nextTick();
    expect(panel.root.textContent).toContain('正在检查登录状态');
    expect(panel.root.querySelector('form')).toBeNull();
    finish(status);
    await flush();
    expect(panel.root.querySelector('.connection-summary')).not.toBeNull();
  } finally {
    panel.close();
  }
});
it('退出登录后恢复登录表单，保留地址和用户名但不保留密码', async () => {
  vi.mocked(api.scmStatus).mockResolvedValueOnce(status);
  vi.mocked(api.scmLogout).mockResolvedValueOnce({ ...status, connected: false });
  const panel = mount();
  try {
    await flush();
    [...panel.root.querySelectorAll('button')]
      .find((button) => button.textContent?.trim() === '退出登录')!
      .click();
    await flush();
    expect(api.scmLogout).toHaveBeenCalledOnce();
    expect(panel.root.querySelector('.connection-summary')).toBeNull();
    expect(panel.root.querySelector<HTMLInputElement>('[name="baseUrl"]')?.value).toBe(
      status.baseUrl,
    );
    expect(panel.root.querySelector<HTMLInputElement>('[name="username"]')?.value).toBe(
      status.username,
    );
    expect(panel.root.querySelector<HTMLInputElement>('[name="password"]')?.value).toBe('');
    expect(panel.root.querySelector('button[type="submit"]')?.textContent?.trim()).toBe('登录');
    expect(api.scmLogin).not.toHaveBeenCalled();
  } finally {
    panel.close();
  }
});
it('本机私有存储失败的安全提示可见，刷新发现过期后清除已连接状态', async () => {
  vi.mocked(api.scmStatus).mockResolvedValueOnce({
    ...status,
    message: '本机私有存储不可用，当前仅内存登录',
  });
  const panel = mount();
  try {
    await flush();
    expect(panel.root.textContent).toContain('本机私有存储不可用');
    vi.mocked(api.scmStatus).mockRejectedValueOnce('SessionExpired: SCM 会话已过期');
    [...panel.root.querySelectorAll('button')]
      .find((button) => button.textContent?.trim() === '刷新状态')!
      .click();
    await flush();
    expect(panel.root.textContent).toContain('已过期');
    expect(panel.root.textContent).toContain('会话已过期');
    expect(panel.changed).toHaveBeenLastCalledWith(expect.objectContaining({ connected: false }));
    expect(panel.root.querySelector('.connection-summary')).toBeNull();
    expect(panel.root.querySelector('[name="password"]')).not.toBeNull();
    expect(panel.root.querySelector<HTMLInputElement>('form [type=checkbox]')?.checked).toBe(true);
  } finally {
    panel.close();
  }
});
it('登录默认记住密码，登录成功后清除密码且只发送安全状态', async () => {
  const panel = mount();
  await flush();
  expect(panel.root.querySelector<HTMLInputElement>('form [type=checkbox]')?.checked).toBe(true);
  for (const [name, value] of [
    ['baseUrl', 'https://example.invalid'],
    ['username', 'example'],
    ['password', 'secret'],
  ]) {
    const input = panel.root.querySelector(`[name="${name}"]`) as HTMLInputElement;
    input.value = value;
    input.dispatchEvent(new Event('input'));
  }
  panel.root.querySelector('form')!.dispatchEvent(new Event('submit', { cancelable: true }));
  await flush();
  expect(api.scmLogin).toHaveBeenCalledWith('https://example.invalid', 'example', 'secret', true);
  expect((panel.root.querySelector('[name="password"]') as HTMLInputElement)?.value ?? '').toBe('');
  expect(JSON.stringify(panel.changed.mock.calls)).not.toContain('secret');
  panel.close();
});
it('浏览器预览不调用 native，卸载后忽略迟到状态', async () => {
  env.desktop = false;
  const preview = mount();
  await flush();
  expect(api.scmStatus).not.toHaveBeenCalled();
  preview.close();
  env.desktop = true;
  let finish!: (value: typeof status) => void;
  vi.mocked(api.scmStatus).mockReturnValue(
    new Promise((resolve) => {
      finish = resolve;
    }),
  );
  const panel = mount();
  panel.close();
  finish(status);
  await flush();
  expect(panel.changed).not.toHaveBeenCalled();
});
it('同名的项目和生产日志 SCM 只向各自来源发送凭据与记住选项', async () => {
  const legacy = { ...status, remembered: true };
  const logs = { ...status, baseUrl: 'https://logs.example.invalid' };
  vi.mocked(api.scmStatus).mockResolvedValueOnce({ ...legacy, connected: false });
  vi.mocked(api.scmLogin).mockResolvedValueOnce({ ...legacy, passwordRemembered: true });
  vi.mocked(api.scmLogout).mockResolvedValueOnce({ ...legacy, connected: false });
  vi.mocked(api.logScmStatus).mockResolvedValueOnce({ ...logs, connected: false });
  vi.mocked(api.logScmLogin).mockResolvedValueOnce(logs);
  const project = mount();
  const log = mount('logs');
  try {
    await flush();
    for (const panel of [project, log]) {
      const checkbox = panel.root.querySelector<HTMLInputElement>('form [type=checkbox]')!;
      expect(checkbox.checked).toBe(true);
      expect(checkbox.closest('label')?.textContent?.trim()).toBe('在此设备记住密码');
      const form = panel.root.querySelector('form')!;
      if (panel === log) {
        checkbox.checked = false;
        checkbox.dispatchEvent(new Event('change'));
      }
      const password = form.querySelector<HTMLInputElement>('[type=password]')!;
      password.value = 'test-only';
      password.dispatchEvent(new Event('input'));
      form.dispatchEvent(new Event('submit', { cancelable: true }));
    }
    await flush();
    expect(api.scmLogin).toHaveBeenCalledExactlyOnceWith(
      status.baseUrl,
      status.username,
      'test-only',
      true,
    );
    expect(api.logScmLogin).toHaveBeenCalledExactlyOnceWith(
      logs.baseUrl,
      logs.username,
      'test-only',
      false,
    );
    expect(project.root.textContent).toContain('已在此设备记住密码');
    expect(log.root.textContent).not.toContain('已在此设备记住密码');
    project.root.querySelector<HTMLButtonElement>('header button.negative')!.click();
    await flush();
    expect(api.scmLogout).toHaveBeenCalledOnce();
    expect(api.logScmLogout).not.toHaveBeenCalled();
    expect(project.root.querySelector<HTMLInputElement>('form [type=checkbox]')?.checked).toBe(
      true,
    );
    expect(log.root.querySelector('.connection-summary')?.textContent).toContain(logs.baseUrl);
  } finally {
    project.close();
    log.close();
  }
});

it.each(['project', 'logs'] as const)(
  '会话未连接时，%s 默认勾选且不会填入密码或自动登录',
  async (scope) => {
    const offline = { ...status, connected: false, passwordRemembered: true };
    vi.mocked(scope === 'project' ? api.scmStatus : api.logScmStatus).mockResolvedValueOnce(
      offline,
    );
    const panel = mount(scope);
    try {
      await flush();
      expect(panel.root.querySelector<HTMLInputElement>('form [type=checkbox]')?.checked).toBe(
        true,
      );
      expect(panel.root.querySelector<HTMLInputElement>('[name="baseUrl"]')?.value).toBe(
        offline.baseUrl,
      );
      expect(panel.root.querySelector<HTMLInputElement>('[name="username"]')?.value).toBe(
        offline.username,
      );
      expect(panel.root.querySelector<HTMLInputElement>('[name="password"]')?.value).toBe('');
      expect(api.scmLogin).not.toHaveBeenCalled();
      expect(api.logScmLogin).not.toHaveBeenCalled();
    } finally {
      panel.close();
    }
  },
);

it('会话过期只提示重新登录，不自动发送凭据', async () => {
  vi.mocked(api.scmStatus).mockResolvedValueOnce({
    ...status,
    connected: false,
    message: 'sessionExpired',
  });
  const panel = mount();
  await flush();
  expect(panel.root.textContent).toContain('会话已过期，请重新登录');
  expect(api.scmLogin).not.toHaveBeenCalled();
  panel.close();
});
it('登录失败不展示密码且阻止重复登录', async () => {
  let fail!: (value: Error) => void;
  vi.mocked(api.scmLogin).mockReturnValue(
    new Promise((_, reject) => {
      fail = reject;
    }),
  );
  const panel = mount();
  await flush();
  for (const [name, value] of [
    ['baseUrl', 'https://example.invalid'],
    ['username', 'example'],
    ['password', 'secret'],
  ]) {
    const input = panel.root.querySelector(`[name="${name}"]`) as HTMLInputElement;
    input.value = value;
    input.dispatchEvent(new Event('input'));
  }
  const form = panel.root.querySelector('form')!;
  const checkbox = form.querySelector<HTMLInputElement>('[type=checkbox]')!;
  checkbox.checked = false;
  checkbox.dispatchEvent(new Event('change'));
  form.dispatchEvent(new Event('submit', { cancelable: true }));
  form.dispatchEvent(new Event('submit', { cancelable: true }));
  expect(api.scmLogin).toHaveBeenCalledExactlyOnceWith(
    status.baseUrl,
    status.username,
    'secret',
    false,
  );
  fail(new Error('secret'));
  await flush();
  expect(panel.root.textContent).not.toContain('secret');
  expect(checkbox.checked).toBe(false);
  panel.close();
});
