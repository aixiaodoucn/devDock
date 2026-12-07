// @vitest-environment happy-dom
import { reactive, isProxy } from 'vue';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { invoke } from '@tauri-apps/api/core';
import { api } from './api';
import type { BackendRepository } from './types';

vi.mock('@tauri-apps/api/core', () => ({ isTauri: () => true, invoke: vi.fn() }));
const repository: BackendRepository = {
  id: 'repo',
  name: '示例仓库',
  path: '/example/repo',
  remote: 'origin',
  scmGitId: '',
  scmModuleName: '',
  developmentBranch: 'feature/demo',
  testBranch: 'testing',
};

describe('后端 Git 与 SCM 桌面接口', () => {
  beforeEach(() => vi.resetAllMocks());
  it.each(['log', 'project'] as const)('按 %s 类别读取 SCM 执行记录', async (kind) => {
    vi.mocked(invoke).mockResolvedValueOnce([]);
    await expect(api.scmExecutionHistory(kind)).resolves.toEqual([]);
    expect(invoke).toHaveBeenCalledWith('scm_execution_history', { kind });
  });
  it.each(['log', 'project'] as const)(
    '按 %s 类别获取详情、管理保留上限和删除记录',
    async (kind) => {
      const id = 'record-1';
      const detail = { operation: 'scan', source: 'mcp', status: 'success' };
      vi.mocked(invoke).mockResolvedValueOnce(detail);
      await expect(api.scmExecutionDetail(kind, id)).resolves.toBe(detail);
      expect(invoke).toHaveBeenLastCalledWith('scm_execution_detail', { kind, id });
      vi.mocked(invoke).mockResolvedValueOnce(37);
      await expect(api.scmHistoryLimit(kind)).resolves.toBe(37);
      expect(invoke).toHaveBeenLastCalledWith('scm_history_limit', { kind });
      vi.mocked(invoke).mockResolvedValueOnce(12);
      await expect(api.scmSetHistoryLimit(kind, 12)).resolves.toBe(12);
      expect(invoke).toHaveBeenLastCalledWith('scm_set_history_limit', { kind, limit: 12 });
      await api.scmDeleteExecution(kind, id);
      expect(invoke).toHaveBeenLastCalledWith('scm_delete_execution', { kind, id });
      await api.scmClearHistory(kind);
      expect(invoke).toHaveBeenLastCalledWith('scm_clear_history', { kind });
    },
  );
  it('创建 SCM 项目通过桌面命令加载选项并传递表单快照', async () => {
    await api.scmCreateProjectOptions();
    expect(invoke).toHaveBeenLastCalledWith('scm_create_project_options', undefined);
    const input = reactive({
      name: '支付',
      branchSuffix: 'pay',
      user: 'dev',
      projectType: 'feature',
      details: '',
      modules: ['42'],
    });
    vi.mocked(invoke).mockResolvedValueOnce('123');
    await expect(api.scmCreateProject(input)).resolves.toBe('123');
    input.modules.push('99');
    expect(invoke).toHaveBeenLastCalledWith('scm_create_project', {
      input: { ...input, modules: ['42'] },
    });
    const authors = reactive([input.user, 'reviewer']);
    await api.scmCreateProject(input, authors);
    authors.pop();
    expect(invoke).toHaveBeenLastCalledWith('scm_create_project', {
      input: { ...input, modules: ['42', '99'] },
      authors: [input.user, 'reviewer'],
    });
  });
  it('解除指定模块时传递编辑版本并返回预期的新版本', async () => {
    vi.mocked(invoke).mockResolvedValueOnce('rev-2');
    await expect(api.scmRemoveProjectModule('123', '42', 'rev-1')).resolves.toBe('rev-2');
    expect(invoke).toHaveBeenLastCalledWith('scm_remove_project_module', {
      projectId: '123',
      moduleId: '42',
      revision: 'rev-1',
    });
  });
  it('通过项目 ID 加载 SCM 编辑选项', async () => {
    const result = {
      options: { users: [], modules: [], types: [], defaultUser: 'dev' },
      input: {
        name: '支付',
        branchSuffix: 'pay',
        projectType: 'feature',
        user: 'dev',
        details: '',
        modules: ['42'],
      },
      existingModules: ['42'],
      authors: ['dev', 'reviewer'],
      revision: 'rev-1',
    };
    vi.mocked(invoke).mockResolvedValueOnce(result);
    await expect(api.scmEditProjectOptions('123')).resolves.toBe(result);
    expect(invoke).toHaveBeenLastCalledWith('scm_edit_project_options', { projectId: '123' });
  });
  it('更新 SCM 项目时发送表单和作者快照，并保留原始版本', async () => {
    const input = reactive({
      name: '支付',
      branchSuffix: 'pay',
      projectType: 'feature',
      user: 'dev',
      details: '',
      modules: ['42'],
    });
    const authors = reactive(['dev', 'reviewer']);
    await api.scmUpdateProject('123', input, authors, 'rev-1');
    input.modules.push('99');
    authors.pop();
    expect(invoke).toHaveBeenLastCalledWith('scm_update_project', {
      projectId: '123',
      input: { ...input, modules: ['42'] },
      authors: ['dev', 'reviewer'],
      revision: 'rev-1',
    });
  });
  it('扫描使用显式父目录，预检发送仓库快照且默认不推送', async () => {
    vi.mocked(invoke).mockResolvedValue([]);
    await api.scanBackendChildren('/example/backend');
    expect(invoke).toHaveBeenLastCalledWith('scan_backend_children', {
      parentPath: '/example/backend',
    });
    const repositories = reactive([{ ...repository }]);
    await api.prepareBackendGit('group', repositories, 'merge');
    const [, args] = vi.mocked(invoke).mock.calls.at(-1)!;
    const payload = args as {
      repositories: BackendRepository[];
      push: boolean;
      keepTestPom: boolean;
    };
    expect(payload.push).toBe(false);
    expect(payload.keepTestPom).toBe(false);
    expect(isProxy(payload.repositories)).toBe(false);
    expect(isProxy(payload.repositories[0])).toBe(false);
    repositories[0].testBranch = 'changed';
    expect(payload.repositories[0].testBranch).toBe('testing');
  });
  it('SQLPad 历史摘要、详情、上限和删除使用各自的桌面命令', async () => {
    await api.sqlpadExecutionHistory();
    await api.sqlpadExecutionDetail('record-id');
    await api.sqlpadHistoryLimit();
    await api.sqlpadSetHistoryLimit(10000);
    await api.sqlpadDeleteExecution('record-id');
    await api.sqlpadClearHistory();
    expect(vi.mocked(invoke).mock.calls).toEqual([
      ['sqlpad_execution_history', undefined],
      ['sqlpad_execution_detail', { id: 'record-id' }],
      ['sqlpad_history_limit', undefined],
      ['sqlpad_set_history_limit', { limit: 10000 }],
      ['sqlpad_delete_execution', { id: 'record-id' }],
      ['sqlpad_clear_history', undefined],
    ]);
  });
  it('MySQL 直连执行记录使用独立桌面命令', async () => {
    await api.mysqlExecutionHistory();
    await api.mysqlExecutionDetail('mysql-id');
    await api.mysqlHistoryLimit();
    await api.mysqlSetHistoryLimit(10);
    await api.mysqlDeleteExecution('mysql-id');
    await api.mysqlClearHistory();
    expect(vi.mocked(invoke).mock.calls).toEqual([
      ['mysql_execution_history', undefined],
      ['mysql_execution_detail', { id: 'mysql-id' }],
      ['mysql_history_limit', undefined],
      ['mysql_set_history_limit', { limit: 10 }],
      ['mysql_delete_execution', { id: 'mysql-id' }],
      ['mysql_clear_history', undefined],
    ]);
  });
  it('SQLPad 重新执行只向桌面端传递原记录 ID', async () => {
    await api.sqlpadRerunExecution('record-id');
    expect(invoke).toHaveBeenCalledWith('sqlpad_rerun_execution', { id: 'record-id' });
  });
  it('日志 MCP 状态、启停和令牌使用独立桌面命令', async () => {
    for (const [request, command] of [
      [api.mcpToolCatalog, 'mcp_tool_catalog'],
      [api.logMcpStatus, 'log_mcp_status'],
      [api.logMcpEnable, 'log_mcp_enable'],
      [api.logMcpDisable, 'log_mcp_disable'],
      [api.logMcpToken, 'log_mcp_token'],
    ] as const) {
      await request();
      expect(invoke).toHaveBeenLastCalledWith(command, undefined);
    }
  });
  it('匹配行数上限通过桌面命令读取并保存', async () => {
    vi.mocked(invoke).mockResolvedValueOnce(500).mockResolvedValueOnce(42);
    await expect(api.logMcpMatchLimit()).resolves.toBe(500);
    expect(invoke).toHaveBeenLastCalledWith('log_mcp_match_limit', undefined);
    await expect(api.logMcpSetMatchLimit(42)).resolves.toBe(42);
    expect(invoke).toHaveBeenLastCalledWith('log_mcp_set_match_limit', { limit: 42 });
  });
  it('客户端命令传入客户端标识，通用模板无参并原样返回', async () => {
    const result = { state: 'available', message: '可注册' };
    vi.mocked(invoke).mockResolvedValue(result);
    for (const client of ['claude', 'codex'] as const) {
      for (const [call, command] of [
        [api.mcpClientStatus, 'mcp_client_status'],
        [api.mcpClientConnect, 'mcp_client_connect'],
        [api.mcpClientDisconnect, 'mcp_client_disconnect'],
      ] as const) {
        await expect(call(client)).resolves.toEqual(result);
        expect(invoke).toHaveBeenLastCalledWith(command, { client });
      }
    }
    vi.mocked(invoke).mockResolvedValue('{}');
    await expect(api.mcpClientTemplate()).resolves.toBe('{}');
    expect(invoke).toHaveBeenLastCalledWith('mcp_client_template', undefined);
  });
  it('远端地址查询发送仓库快照并返回按仓库 ID 索引的 URL', async () => {
    const urls = { repo: 'git@example.invalid:team/service.git' };
    vi.mocked(invoke).mockResolvedValue(urls);
    const repositories = reactive([{ ...repository }]);
    await expect(api.backendRepositoryRemoteUrls(repositories)).resolves.toEqual(urls);
    expect(invoke).toHaveBeenCalledExactlyOnceWith('backend_repository_remote_urls', {
      repositories: [repository],
    });
    const [, args] = vi.mocked(invoke).mock.calls[0];
    const payload = args as { repositories: BackendRepository[] };
    expect(isProxy(payload.repositories[0])).toBe(false);
    repositories[0].remote = 'upstream';
    expect(payload.repositories[0].remote).toBe('origin');
  });
  it('预检与执行分离，只有明确请求推送才传 true', async () => {
    vi.mocked(invoke).mockResolvedValue('task');
    await api.prepareBackendGit('group', [repository], 'merge', true);
    expect(invoke).toHaveBeenLastCalledWith(
      'prepare_backend_git',
      expect.objectContaining({ push: true }),
    );
    expect(invoke).not.toHaveBeenCalledWith('execute_backend_git', expect.anything());
    await api.executeBackendGit('opaque-plan');
    expect(invoke).toHaveBeenLastCalledWith('execute_backend_git', { planId: 'opaque-plan' });
  });
  it.each(['switch-test', 'switch-master'] as const)(
    '分支切换 %s 不改写开发映射且不直接执行',
    async (operation) => {
      vi.mocked(invoke).mockResolvedValue({});
      await api.prepareBackendGit('group', [repository], operation);
      expect(invoke).toHaveBeenCalledExactlyOnceWith('prepare_backend_git', {
        projectId: 'group',
        repositories: [repository],
        operation,
        push: false,
        keepTestPom: false,
      });
      expect(repository.developmentBranch).toBe('feature/demo');
    },
  );
  it('开发分支推送显式标识远端写入，预检不会直接执行', async () => {
    vi.mocked(invoke).mockResolvedValue({});
    await api.prepareBackendGit('group', [repository], 'push-dev', true, false);
    expect(invoke).toHaveBeenCalledExactlyOnceWith('prepare_backend_git', {
      projectId: 'group',
      repositories: [repository],
      operation: 'push-dev',
      push: true,
      keepTestPom: false,
    });
    expect(invoke).not.toHaveBeenCalledWith('execute_backend_git', expect.anything());
  });
  it('pom 测试版本策略仅在用户显式选择后传入预检', async () => {
    vi.mocked(invoke).mockResolvedValue({});
    await api.prepareBackendGit('group', [repository], 'merge', false, true);
    expect(invoke).toHaveBeenLastCalledWith(
      'prepare_backend_git',
      expect.objectContaining({ keepTestPom: true, push: false }),
    );
    expect(invoke).not.toHaveBeenCalledWith('execute_backend_git', expect.anything());
  });
  it('继续只发送原计划标识并返回新预检计划', async () => {
    const plan = { planId: 'remaining' };
    vi.mocked(invoke).mockResolvedValue(plan);
    await expect(api.prepareRemainingBackendGit('paused')).resolves.toEqual(plan);
    expect(invoke).toHaveBeenCalledExactlyOnceWith('prepare_remaining_backend_git', {
      planId: 'paused',
    });
  });
  it('选择 POM 仅发送计划、仓库标识和分支侧', async () => {
    await api.resolveBackendPomConflict('plan', 'repo', 'development');
    expect(invoke).toHaveBeenCalledExactlyOnceWith('resolve_backend_pom_conflict', {
      planId: 'plan',
      repoId: 'repo',
      side: 'development',
    });
  });
  it('逐块应用 POM 只发送文件、行号和选中的分支', async () => {
    const choices = [{ path: 'api/pom.xml', line: 12, side: 'test' }] as const;
    await api.resolveBackendPomBlocks('plan', 'repo', [...choices]);
    expect(invoke).toHaveBeenCalledExactlyOnceWith('resolve_backend_pom_blocks', {
      planId: 'plan',
      repoId: 'repo',
      choices,
    });
  });
  it('在 IDEA 中打开只发送计划与仓库标识，不传文件路径', async () => {
    await api.openBackendWorktreeInIdea('plan', 'repo');
    expect(invoke).toHaveBeenCalledExactlyOnceWith('open_backend_worktree_in_idea', {
      planId: 'plan',
      repoId: 'repo',
    });
  });
  it('在 WebStorm 中打开只发送计划与仓库标识，不传文件路径', async () => {
    await api.openBackendWorktreeInWebStorm('plan', 'repo');
    expect(invoke).toHaveBeenCalledExactlyOnceWith('open_backend_worktree_in_webstorm', {
      planId: 'plan',
      repoId: 'repo',
    });
  });
  it('中止和手工完成仅发送计划与子仓库标识', async () => {
    vi.mocked(invoke).mockResolvedValue(undefined);
    await api.abortBackendGit('plan', 'repo');
    expect(invoke).toHaveBeenLastCalledWith('abort_backend_git', {
      planId: 'plan',
      repoId: 'repo',
    });
    await api.completeBackendGit('plan', 'repo');
    expect(invoke).toHaveBeenLastCalledWith('complete_backend_git', {
      planId: 'plan',
      repoId: 'repo',
    });
    await api.backendGitOperations('group');
    expect(invoke).toHaveBeenLastCalledWith('backend_git_operations', { projectId: 'group' });
  });
  it('清除 Git 记录只发送当前项目标识，返回实际删除的计划标识', async () => {
    vi.mocked(invoke).mockResolvedValue(['finished-plan']);
    await expect(api.backendClearGitOperations('group')).resolves.toEqual(['finished-plan']);
    expect(invoke).toHaveBeenCalledExactlyOnceWith('clear_backend_git_operations', {
      projectId: 'group',
    });
  });
  it('清除 Git 记录传入选中的计划标识，返回实际删除的计划标识', async () => {
    vi.mocked(invoke).mockResolvedValue(['finished-plan', 'paused-plan']);
    await expect(api.backendClearGitOperations('group', 'paused-plan')).resolves.toEqual([
      'finished-plan',
      'paused-plan',
    ]);
    expect(invoke).toHaveBeenCalledExactlyOnceWith('clear_backend_git_operations', {
      projectId: 'group',
      selectedPlanId: 'paused-plan',
    });
  });
  it('日志 SCM 仅调用专用状态、登录和退出命令', async () => {
    const status = { connected: true };
    vi.mocked(invoke).mockResolvedValue(status);
    await expect(api.logScmStatus()).resolves.toBe(status);
    expect(invoke).toHaveBeenLastCalledWith('log_scm_status', undefined);
    await expect(api.logScmLogin('https://example.invalid', 'logs', 'fixture', true)).resolves.toBe(
      status,
    );
    expect(invoke).toHaveBeenLastCalledWith('log_scm_login', {
      baseUrl: 'https://example.invalid',
      username: 'logs',
      password: 'fixture',
      remember: true,
    });
    await expect(api.logScmLogout()).resolves.toBe(status);
    expect(invoke).toHaveBeenLastCalledWith('log_scm_logout', undefined);
  });
  it('登录凭据只传入登录专用接口，不保存项目配置', async () => {
    vi.mocked(invoke).mockResolvedValue({ connected: true });
    await api.scmLogin('https://example.invalid', 'example-user', 'synthetic-password', false);
    expect(invoke).toHaveBeenCalledExactlyOnceWith('scm_login', {
      baseUrl: 'https://example.invalid',
      username: 'example-user',
      password: 'synthetic-password',
      remember: false,
    });
  });
  it('按需向桌面命令传递开发模块筛选条件', async () => {
    const moduleFilter = [{ moduleName: 'service', gitId: '42' }, { moduleName: 'extra' }];
    await api.scmProjectModules('456', moduleFilter);
    expect(invoke).toHaveBeenLastCalledWith('scm_project_modules', {
      projectId: '456',
      moduleFilter,
    });
    await api.scmProjectModules('123');
    expect(invoke).toHaveBeenLastCalledWith('scm_project_modules', { projectId: '123' });
  });
});
