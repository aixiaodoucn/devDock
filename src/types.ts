import { isWindows, pathKey } from './platform';

export type ProjectType = 'uniapp' | 'nodejs' | 'backend';
export type Platform = 'app' | 'web' | 'miniapp';
export type BuildMode = 'apk' | 'wgt-android' | 'wgt-ios';
export interface Action {
  id: string;
  name: string;
  platform: string;
  kind: 'menu' | 'shell';
  menuPath: string[];
  command: string;
  envVars: string;
}
export interface BackendRepository {
  id: string;
  name: string;
  path: string;
  remote: string;
  scmGitId: string;
  scmModuleName: string;
  developmentBranch: string;
  testBranch: string;
}
export interface BackendCandidate {
  id: string;
  name: string;
  path: string;
  isGit: boolean;
  currentBranch: string;
  error: string;
}
export interface BackendRepositoryStatus {
  id: string;
  currentBranch: string;
  head: string;
  dirty: boolean;
  merging: boolean;
  rebasing: boolean;
  remoteUrl: string;
  branches: string[];
  root: string;
  error: string;
}
export interface BackendGitPlanRepository {
  repository: BackendRepository;
  root: string;
  commonDir: string;
  currentBranch: string;
  sourceSha: string;
  targetBranch: string;
  targetSha: string;
  createTracking: boolean;
  syncTestBranch?: boolean;
  existingWorktreePath?: string;
  remoteSha: string;
  // 可选以兼容旧的合并计划；新计划记录开发分支远端快照与快进需求。
  developmentRemoteSha?: string;
  developmentRemoteOnly?: boolean;
  syncDevelopmentBranch?: boolean;
}
export interface BackendGitPlan {
  planId: string;
  projectId: string;
  operation:
    | 'switch'
    | 'switch-test'
    | 'switch-master'
    | 'pull-current'
    | 'push-current'
    | 'push-dev'
    | 'push-test'
    | 'merge';
  push: boolean;
  keepTestPom?: boolean;
  repositories: BackendGitPlanRepository[];
}
export interface PomBlockChoice {
  path: string;
  line: number;
  side: 'test' | 'development';
}
export interface BackendGitOperation {
  planId: string;
  taskId: string;
  status: 'prepared' | 'running' | 'success' | 'paused' | 'cancelled' | 'aborting';
  repositories: {
    repoId: string;
    status: 'pending' | 'running' | 'success' | 'error' | 'cancelled' | 'aborted';
    message: string;
    worktreePath: string;
    pomBlocksResolution?: { push: boolean; manualRemaining: boolean } | null;
    pomConflictFiles?: {
      path: string;
      blocks: { line: number; testContent: string; developmentContent: string; context?: string }[];
      branchDiff?: string;
      diffContexts?: Record<string, string>;
    }[];
    pomConflict?: {
      path: string;
      testContent: string;
      developmentContent: string;
      testBranch: string;
      developmentBranch: string;
      push?: boolean;
    } | null;
  }[];
}
export type McpClient = 'claude' | 'codex';
export interface McpClientStatus {
  state: 'missing' | 'available' | 'configured' | 'conflict' | 'unsupported';
  message: string;
}

export interface McpCatalogTool {
  name: string;
  title: string;
  description: string;
  source: string;
  environment: string;
  example: string;
  inputSchema: {
    type: 'object';
    required: string[];
    properties: Record<
      string,
      {
        type: string;
        description?: string;
        properties?: Record<string, unknown>;
        default?: unknown;
        minimum?: number;
        maximum?: number;
        enum?: unknown[];
      }
    >;
  };
}

export interface JumpEnvironment {
  name: string;
  asset: string;
  systemUser: string;
}

export interface JumpConfig {
  host: string;
  port: number;
  username: string;
  legacyRsa: boolean;
  environments: JumpEnvironment[];
  restrictLogRoot: boolean;
}

export interface JumpStatus {
  config: JumpConfig;
  passwordRemembered: boolean;
}

export interface JumpTestResult {
  assets: string[];
}

export type JumpLogKind = 'info' | 'wf' | 'startup' | 'file';

export interface JumpLogQuery {
  environment: string;
  service: string;
  kind: JumpLogKind;
  hours: string[];
  keyword: string;
  filePath?: string;
}

export interface JumpLogResult {
  matchedLines: number;
  durationMs: number;
  lines: string[];
  truncated: boolean;
}

export type JumpHistorySource = 'mcp' | 'manual' | 'unknown';

export interface JumpHistoryRecord {
  id: string;
  source?: JumpHistorySource;
  timestamp: number;
  environment: string;
  service: string;
  kind: string;
  hours: string[];
  durationMs: number;
  status: 'success' | 'failed';
  matchedLines?: number;
  keyword?: string;
}

export type JumpHistoryDetail = Pick<JumpLogResult, 'lines' | 'truncated'>;

export type ScmHistoryKind = 'log' | 'project';
export interface ScmHistorySummary {
  operation: 'search' | 'scan' | 'create' | 'update' | 'removeModule';
  source: 'mcp' | 'desktop';
  status: 'success' | 'failure' | 'partial' | 'unknown';
  projectId?: string;
  projectName?: string;
  moduleId?: string;
  moduleName?: string;
  keyword?: string;
}
export interface ScmHistoryRecord {
  id: string;
  timestamp: number;
  summary: ScmHistorySummary;
}
export interface ScmHistoryDetail extends ScmHistorySummary {
  changes?: Array<{ field: string; before: string; after: string }>;
  logId?: 'info' | 'wf';
  archiveHour?: string;
  scope?: 'single' | 'first' | 'all';
  targetIps?: string[];
  failedTargetIps?: string[];
  targetIds?: string[];
  failedTargetIds?: string[];
  returnedLines?: number;
  logLines?: string[];
  historyTruncated?: boolean;
  countOnly?: boolean;
  submittedFields?: string[];
  moduleCount?: number;
  addModuleCount?: number;
  removeModuleCount?: number;
  totalMatches?: number;
  targetCount?: number;
  successCount?: number;
  failureCount?: number;
  truncated?: boolean;
  removedCount?: number;
}

export interface SqlpadExecutionSummary {
  id: string;
  canRerun?: boolean;
  startedAt: number;
  tool: string;
  connection: string;
  hasResult: boolean;
}
export interface SqlpadExecutionDetail {
  sql: string;
  result: unknown;
  error: string | null;
}

export type MysqlDirectTlsMode = 'verifyIdentity' | 'required' | 'disabled';

export interface MysqlDirectInput {
  id?: string;
  name: string;
  host: string;
  port: number;
  username: string;
  databases: string[];
  enabled: boolean;
  tlsMode: MysqlDirectTlsMode;
  /** 空字符串明确表示使用空密码；勾选记住密码时省略可复用匹配的会话密码。 */
  password?: string;
  /** 保存时为 false，只保存配置并清除该连接的本机密码及会话密码。 */
  rememberPassword?: boolean;
}
export interface MysqlDirectConnection extends Omit<
  MysqlDirectInput,
  'password' | 'rememberPassword' | 'tlsMode' | 'databases'
> {
  id: string;
  databases?: string[];
  database?: string;
  tlsMode?: MysqlDirectTlsMode;
  /** 运行会话已提供凭据，包含明确使用空密码。 */
  sessionReady: boolean;
  /** 凭据已持久保存于本机。旧版响应可能不含此字段。 */
  passwordRemembered?: boolean;
  /** 当前会话持有非空密码。 */
  hasPassword: boolean;
}
export interface MysqlDirectTestResult {
  databases: string[];
}
export interface MysqlDirectStatus {
  connections: MysqlDirectConnection[];
}

export interface SqlpadStatus {
  connected: boolean;
  username: string | null;
  /** 旧版 Cookie 会话。 */
  remembered: boolean;
  /** 密码已持久保存于本机。旧版响应可能不含此字段。 */
  passwordRemembered?: boolean;
  warning: string | null;
  baseUrl: string;
  connections: { id: string; name: string; driver: string }[];
  allowedIds: string[];
  selectedId: string | null;
}

export interface LogMcpStatus {
  enabled: boolean;
  endpoint: string;
}

export interface ScmStatus {
  connected: boolean;
  baseUrl: string | null;
  username: string | null;
  /** 旧版 Cookie 会话。 */
  remembered: boolean;
  /** 密码已持久保存于本机。旧版响应可能不含此字段。 */
  passwordRemembered?: boolean;
  message: string | null;
}
export interface ScmProject {
  id: string;
  name: string;
  status: string | null;
}
// 仅由主窗口在内存中持有，不持久化 Git 状态、凭据和操作计划。
export interface BackendPageSnapshot {
  session: string;
  projects: ScmProject[];
  mapping?: {
    signature: string;
    devId: string;
    testId?: string;
    dev: ScmModule[];
    test: ScmModule[];
    selected: string[];
  };
}
interface ScmOption {
  value: string;
  label: string;
}
export interface ScmCreateProjectOptions {
  users: ScmOption[];
  modules: ScmOption[];
  types: ScmOption[];
  defaultUser: string;
}
export interface ScmCreateProjectInput {
  name: string;
  branchSuffix: string;
  projectType: string;
  user: string;
  details: string;
  modules: string[];
}
export interface ScmEditProjectOptions {
  options: ScmCreateProjectOptions;
  input: ScmCreateProjectInput;
  existingModules: string[];
  authors: string[];
  revision: string;
}
export interface ScmModule {
  gitId: string | null;
  moduleName: string;
  gitRemoteUrl: string | null;
  branch: string;
}
export type NodeManager = 'system' | 'nvm' | 'fnm';
export const NODE_MANAGER_LABELS: Record<NodeManager, string> = {
  system: '终端默认',
  nvm: 'nvm',
  fnm: 'fnm',
};
export interface Project {
  id: string;
  name: string;
  type: ProjectType;
  path: string;
  platforms: string[];
  manifestPath: string;
  androidAppId: string;
  iosAppId: string;
  androidProjectPath: string;
  androidModule: string;
  jdkPath: string;
  gradleTask: string;
  outputDir: string;
  syncMainVersion: boolean;
  terminal: string;
  nodeVersion: string;
  nvmDir: string;
  nodeManager?: NodeManager | '' | 'inherit';
  fnmDir?: string;
  envVars: string;
  aiToolId: string;
  commands: Action[];
  subProjects: BackendRepository[];
  scmDevelopmentProjectId: string;
  scmTestProjectId: string;
}
export function projectNodeManager(
  project: Pick<Project, 'nodeManager' | 'nodeVersion'>,
  settings?: Pick<Settings, 'nodeManager'>,
): NodeManager {
  if (!project.nodeVersion) return 'system';
  if (settings?.nodeManager) return settings.nodeManager;
  if (project.nodeManager === 'inherit') return 'system';
  return project.nodeManager || (project.nodeVersion ? 'nvm' : 'system');
}
export interface NodeVersion {
  version: string;
  path: string;
  nvmDir: string;
  manager?: 'nvm' | 'fnm';
  fnmDir?: string;
}
export const THEME_OPTIONS = [
  {
    id: 'lavender',
    name: '雾霭紫',
    english: 'IRIS',
    description: '雾灰底色与柔和鸢尾紫，安静而清晰。',
    color: '#6257a6',
  },
  {
    id: 'blue',
    name: '深海蓝',
    english: 'OCEAN',
    description: '明亮钴蓝搭配深海侧栏，干净利落。',
    color: '#2563eb',
  },
  {
    id: 'cyan',
    name: '云杉绿',
    english: 'SPRUCE',
    description: '灰白底色与深云杉绿，自然而沉静。',
    color: '#287366',
  },
  {
    id: 'rose',
    name: '烟玫瑰',
    english: 'DUSTY ROSE',
    description: '柔白底色与烟玫瑰点缀，温柔而克制。',
    color: '#9b5366',
  },
  {
    id: 'amber',
    name: '暖砂棕',
    english: 'SANDSTONE',
    description: '暖纸白与砂岩棕，柔和而有质感。',
    color: '#97633b',
  },
  {
    id: 'slate',
    name: '石墨灰',
    english: 'GRAPHITE',
    description: '冷灰层次与石墨侧栏，简洁而专注。',
    color: '#475569',
  },
] as const;
export type ThemeName = (typeof THEME_OPTIONS)[number]['id'];
export interface AiTool {
  id: string;
  name: string;
  command: string;
  enabled: boolean;
}
export const DEFAULT_GLOBAL_SHORTCUT = 'Super+Control+D';
export interface Settings {
  globalShortcut: string;
  hbuilderxPath: string;
  terminal: string;
  jdkPath: string;
  theme: ThemeName;
  openOutputAfterBuild: boolean;
  taskNotifications: 'all' | 'failure' | 'off';
  aiTools: AiTool[];
  defaultAiToolId: string;
  nodeManager?: NodeManager | '';
  nvmDir?: string;
  fnmDir?: string;
}
export interface AppConfig {
  schemaVersion: 1;
  projects: Project[];
  settings: Settings;
}
export type BackupMode = 'merge' | 'replace';
export interface BackupDocument extends AppConfig {
  connections?: Record<string, unknown> | null;
}
export interface UniappScript {
  id: string;
  title: string;
  uniPlatform: string;
  platform: string;
  runMenuPath: string[];
  publishMenuPath: string[];
}
export interface ManifestInfo {
  versionName: string;
  versionCode: string;
  appid: string;
}
export interface Tool {
  name: string;
  path: string;
}
export interface Tools {
  hbuilderxPath: string;
  terminals: Tool[];
  jdks: Tool[];
}
export type TaskStatus = 'running' | 'success' | 'error' | 'cancelled' | 'triggered';
export interface TaskEvent {
  taskId: string;
  projectId: string;
  kind: 'log' | 'status' | 'artifact' | 'notice';
  message: string;
  status?: TaskStatus;
  path?: string;
}
export interface EnvironmentCheckItem {
  id: string;
  label: string;
  status: 'pass' | 'warning' | 'error' | 'skipped';
  detail: string;
  action: 'request-accessibility' | 'settings' | null;
}
export interface EnvironmentReport {
  projectId: string;
  checkedAt: number;
  items: EnvironmentCheckItem[];
}
export interface BuildHistorySettings {
  retentionLimit: number;
}
export interface BuildHistorySettingsUpdate extends BuildHistorySettings {
  removedCount: number;
}
export interface BuildRecord {
  id: string;
  projectId: string;
  projectName: string;
  projectPath: string;
  mode: BuildMode;
  versionName: string;
  versionCode: string;
  branch: string | null;
  startedAt: number;
  finishedAt: number | null;
  durationMs: number | null;
  status: 'running' | 'success' | 'error' | 'cancelled' | 'interrupted';
  summary: string;
  artifacts: { path: string; exists: boolean }[];
}
export interface Task {
  id: string;
  projectId: string;
  title: string;
  status: TaskStatus;
  logs: { time: string; message: string; kind: string }[];
  artifacts: string[];
}
export const PLATFORM_LABELS: Record<string, string> = {
  app: 'App 构建',
  web: 'Web',
  miniapp: '小程序',
};
export const TYPE_LABELS: Record<ProjectType, string> = {
  uniapp: 'uni-app',
  nodejs: 'Node.js',
  backend: '后端项目',
};
export function defaultConfig(): AppConfig {
  return {
    schemaVersion: 1,
    projects: [],
    settings: {
      globalShortcut: DEFAULT_GLOBAL_SHORTCUT,
      hbuilderxPath: isWindows ? '' : '/Applications/HBuilderX.app',
      terminal: isWindows ? 'PowerShell' : '/Applications/Ghostty.app',
      jdkPath: '',
      theme: 'lavender',
      openOutputAfterBuild: true,
      taskNotifications: 'all',
      aiTools: [],
      defaultAiToolId: '',
      nodeManager: '',
      nvmDir: '',
      fnmDir: '',
    },
  };
}
export function newProject(): Project {
  return {
    id: crypto.randomUUID(),
    name: '',
    type: 'uniapp',
    path: '',
    platforms: ['app'],
    manifestPath: '',
    androidAppId: '',
    iosAppId: '',
    androidProjectPath: '',
    androidModule: 'simpleDemo',
    jdkPath: '',
    gradleTask: ':simpleDemo:assembleRelease',
    outputDir: '',
    syncMainVersion: false,
    terminal: '',
    nodeVersion: '',
    nvmDir: '',
    nodeManager: '',
    fnmDir: '',
    envVars: '',
    aiToolId: '',
    commands: [],
    subProjects: [],
    scmDevelopmentProjectId: '',
    scmTestProjectId: '',
  };
}

export function normalizePlatform(platform: string): string {
  if (platform === 'pc') return 'web';
  if (platform === 'weixin' || platform === 'dingtalk') return 'miniapp';
  return platform;
}
export function normalizeProjectPlatforms(project: Project): Project {
  // 仅合并用途分类，具体菜单、命令和操作 ID 均保留。
  return {
    ...project,
    nodeManager: project.nodeManager ?? '',
    fnmDir: project.fnmDir ?? '',
    subProjects: (project.subProjects ?? []).map((repository) => ({
      id: repository.id,
      name: repository.name,
      path: repository.path,
      remote: repository.remote ?? 'origin',
      scmGitId: repository.scmGitId ?? '',
      scmModuleName: repository.scmModuleName ?? '',
      developmentBranch: repository.developmentBranch ?? '',
      testBranch: repository.testBranch ?? '',
    })),
    scmDevelopmentProjectId: project.scmDevelopmentProjectId ?? '',
    scmTestProjectId: project.scmTestProjectId ?? '',
    platforms: [...new Set(project.platforms.map(normalizePlatform))],
    commands: project.commands.map((action) => ({
      ...action,
      platform: normalizePlatform(action.platform),
      menuPath: [...action.menuPath],
      // 旧预览或备份缺少命令级环境变量时补空值。
      envVars: action.envVars || '',
    })),
  };
}

// 合并按 ID 和标准化路径去重，保留当前设备设置，避免导入覆盖本机工具路径。
export function mergeConfig(current: AppConfig, incoming: AppConfig): AppConfig {
  const canonicalPath = pathKey;
  const projects = structuredClone(current.projects).map(normalizeProjectPlatforms);
  for (const project of incoming.projects.map(normalizeProjectPlatforms)) {
    const idIndex = projects.findIndex((item) => item.id === project.id);
    const pathIndex = projects.findIndex(
      (item) => canonicalPath(item.path) === canonicalPath(project.path),
    );
    if (idIndex >= 0 && pathIndex >= 0 && idIndex !== pathIndex) {
      throw new Error(
        `项目「${project.name}」的 ID 与目录分别对应不同的现有项目，请先调整配置再合并。`,
      );
    }
    const index = idIndex >= 0 ? idIndex : pathIndex;
    if (index >= 0) projects[index] = { ...structuredClone(project), id: projects[index].id };
    else projects.push(structuredClone(project));
  }
  return { schemaVersion: 1, projects, settings: structuredClone(current.settings) };
}
