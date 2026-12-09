<script setup lang="ts">
import { computed, nextTick, onMounted, onUnmounted, ref, watch } from 'vue';
import { listen, type UnlistenFn } from '@tauri-apps/api/event';
import {
  ArrowUpRight,
  Search,
  RefreshCw,
  Terminal,
  Layers,
  Play,
  FolderGit2,
  AlertCircle,
  Square,
} from 'lucide-vue-next';
import { api, desktop, type QuickPanelStatuses } from './api';
import QuickProjectBranch from './components/QuickProjectBranch.vue';
import { applyTheme } from './theme';
import { stopMenuAction } from './actions';
import { resolveAiTool } from './ai';
import { isWindows } from './platform';
import {
  defaultConfig,
  TYPE_LABELS,
  PLATFORM_LABELS,
  projectNodeManager,
  NODE_MANAGER_LABELS,
  type Project,
  type Action,
  type TaskEvent,
} from './types';

const config = ref(defaultConfig());
function nodeSummary(project: Project): string {
  if (project.type !== 'nodejs' || !project.nodeVersion) return '';
  if (project.nodeManager === 'inherit' && !config.value.settings.nodeManager)
    return ` · ${project.nodeVersion}（公共环境待配置）`;
  const manager = projectNodeManager(project, config.value.settings);
  return manager === 'system' ? '' : ` · ${NODE_MANAGER_LABELS[manager]} ${project.nodeVersion}`;
}
const query = ref('');
const loading = ref(true);
const loadError = ref('');
const expanded = ref<string[]>([]);
const launching = ref(false);
const eventsReady = ref(!desktop);
const status = ref('');
const statusError = ref(false);
const searchInput = ref<HTMLInputElement>();
const activeProjectId = ref('');
let activeTaskId = '';
let initialized = false;
let requestId = 0;
let disposed = false;
const STATUS_SOURCES = [
  ['mcp', '本机 MCP', '已启用', '未启用'],
  ['projectScm', '项目 SCM', '已登录', '未登录'],
  ['logScm', '日志 SCM', '已登录', '未登录'],
  ['sqlpad', 'SQLPad', '已登录', '未登录'],
  ['mysqlDirect', 'MySQL 直连', '已启用', '未启用'],
  ['jump', 'Jump 日志', '已就绪', '未就绪'],
] as const;
const services = ref<QuickPanelStatuses | null>(null);
const statusDots = computed(() =>
  STATUS_SOURCES.map(([key, name, online, offline]) => {
    const value = services.value?.[key];
    const state = value == null ? '状态未知' : value ? online : offline;
    return { key, name, label: `${name}：${state}`, value };
  }),
);
const changingMcp = ref(false);
const readingServices = ref(false);
const mcpError = ref('');
const mcpButtonLabel = computed(() => {
  if (changingMcp.value) return '处理中…';
  if (readingServices.value) return '读取中…';
  if (services.value?.mcp == null) return '刷新状态';
  return services.value.mcp ? '停用 MCP' : '启用 MCP';
});
let statusRequest = 0;
async function refreshServices() {
  // 托盘窗口通常处于隐藏状态，只在展开时取快照，旧请求不得覆盖新状态。
  if (changingMcp.value) return;
  const request = ++statusRequest;
  readingServices.value = true;
  services.value = null;
  const result = await api.quickPanelStatuses().catch(() => null);
  if (!disposed && request === statusRequest) {
    services.value = result;
    readingServices.value = false;
  }
}
async function changeMcp() {
  if (!desktop || changingMcp.value || readingServices.value) return;
  mcpError.value = '';
  if (services.value?.mcp == null) return refreshServices();
  const enabled = !services.value.mcp;
  changingMcp.value = true;
  try {
    // 后端确认后只更新本机 MCP 的状态灯。
    const confirmed = await api.quickPanelSetMcpEnabled(enabled);
    if (!disposed) services.value.mcp = confirmed;
  } catch {
    if (!disposed) {
      mcpError.value = `${enabled ? '启用' : '停用'} MCP 失败，请在设置中检查服务状态。`;
      services.value.mcp = null;
    }
  } finally {
    changingMcp.value = false;
  }
}
const unlisteners: UnlistenFn[] = [];
const taskStates = new Map<string, TaskEvent>();
const taskNotices = new Map<string, string>();
const needle = computed(() => query.value.trim().toLowerCase());
function matchesAction(action: Action) {
  return `${action.name} ${action.command} ${action.menuPath.join(' ')}`
    .toLowerCase()
    .includes(needle.value);
}
const projects = computed(() =>
  config.value.projects.filter(
    (project) =>
      !needle.value ||
      project.name.toLowerCase().includes(needle.value) ||
      project.commands.some(matchesAction),
  ),
);
function projectActions(project: Project) {
  return !needle.value || project.name.toLowerCase().includes(needle.value)
    ? project.commands
    : project.commands.filter(matchesAction);
}
function toggleProject(id: string) {
  expanded.value = expanded.value.includes(id)
    ? expanded.value.filter((item) => item !== id)
    : [...expanded.value, id];
}
function isExpanded(id: string) {
  return !!needle.value || expanded.value.includes(id);
}
function actionText(action: Action) {
  return action.kind === 'shell' ? action.command : action.menuPath.join(' → ');
}
function message(error: unknown) {
  return error instanceof Error ? error.message : String(error);
}
async function refresh(focus = false) {
  const request = ++requestId;
  loading.value = true;
  try {
    const next = await api.load();
    if (disposed || request !== requestId) return;
    config.value = next;
    loadError.value = '';
    initialized = true;
    expanded.value = expanded.value.filter((id) =>
      next.projects.some((project) => project.id === id),
    );
  } catch (error) {
    if (!disposed && request === requestId) loadError.value = message(error);
  } finally {
    if (!disposed && request === requestId) {
      loading.value = false;
      if (focus) {
        await nextTick();
        searchInput.value?.focus();
      }
    }
  }
}
async function openMain(projectId?: string) {
  try {
    await api.showMain(projectId);
  } catch (error) {
    status.value = message(error);
    statusError.value = true;
  }
}
async function hide() {
  if (desktop) {
    try {
      await api.hideQuickPanel();
    } catch (error) {
      status.value = message(error);
      statusError.value = true;
    }
  }
}
function applyTask(event: TaskEvent) {
  if (!event.status) return;
  launching.value = event.status === 'running';
  statusError.value = event.status === 'error';
  status.value =
    event.status === 'triggered'
      ? taskNotices.get(event.taskId) || '已触发，请在对应工具查看运行日志。'
      : event.status === 'running'
        ? '正在启动…'
        : event.status === 'success'
          ? '任务已完成。'
          : event.message;
}
function handleTask(event: TaskEvent) {
  if (event.kind === 'notice') {
    taskNotices.set(event.taskId, event.message);
    if (event.taskId === activeTaskId) {
      status.value = event.message;
      statusError.value = false;
    }
    return;
  }
  if (event.kind !== 'status') return;
  // 任务事件可能先于 invoke 返回，先缓存状态，避免漏掉快速失败。
  taskStates.set(event.taskId, event);
  if (taskStates.size > 50) {
    const oldest = taskStates.keys().next().value!;
    taskStates.delete(oldest);
    taskNotices.delete(oldest);
  }
  if (event.taskId === activeTaskId) applyTask(event);
}
async function launchTask(project: Project, title: string, start: () => Promise<string>) {
  if (launching.value || loading.value || !eventsReady.value) return;
  launching.value = true;
  statusError.value = false;
  status.value = `正在启动「${title}」…`;
  activeProjectId.value = project.id;
  activeTaskId = '';
  try {
    activeTaskId = await start();
    const event = taskStates.get(activeTaskId);
    if (event) applyTask(event);
  } catch (error) {
    launching.value = false;
    status.value = message(error);
    statusError.value = true;
  }
}
async function run(project: Project, action: Action) {
  await launchTask(project, action.name, () =>
    api.runAction(
      JSON.parse(JSON.stringify(project)),
      JSON.parse(JSON.stringify(action)),
      JSON.parse(JSON.stringify(config.value.settings)),
    ),
  );
}
function commandTitle(project: Project) {
  const settings = config.value.settings;
  const command = resolveAiTool(settings.aiTools, project.aiToolId, settings.defaultAiToolId);
  return command
    ? `进入目录并执行：${command.name} · ${command.command}`
    : '仅打开项目目录（未选择可用命令）';
}
async function openTerminal(project: Project, withCommand: boolean) {
  await launchTask(project, withCommand ? commandTitle(project) : '项目终端', () => {
    const snapshot = JSON.parse(JSON.stringify(project));
    return withCommand ? api.openProjectCommand(snapshot) : api.openProjectTerminal(snapshot);
  });
}
async function runStop(project: Project, action: Action) {
  const stop = stopMenuAction(action);
  if (stop) await run(project, stop);
}
watch(() => config.value.settings.theme, applyTheme, { immediate: true, flush: 'sync' });
onMounted(async () => {
  try {
    if (desktop) {
      for (const [event, handler] of [
        [
          'quick-panel-opened',
          () => {
            query.value = '';
            expanded.value = [];
            mcpError.value = '';
            void refreshServices();
            refresh(true);
          },
        ],
        ['config-updated', () => refresh()],
      ] as const) {
        const stop = await listen(event, handler);
        if (disposed) stop();
        else unlisteners.push(stop);
      }
      const stop = await listen<TaskEvent>('task-event', (event) => handleTask(event.payload));
      if (disposed) stop();
      else unlisteners.push(stop);
      if (!disposed) eventsReady.value = true;
    }
  } catch (error) {
    status.value = `快捷状态监听失败，请在工作台执行：${message(error)}`;
    statusError.value = true;
  }
  // 隐藏预创建的弹框不主动请求输入焦点，仅收到显示事件后再聚焦搜索。
  if (!disposed) await refresh();
});
onUnmounted(() => {
  disposed = true;
  requestId++;
  unlisteners.forEach((stop) => stop());
});
</script>

<template>
  <div class="quick-panel" @keydown.esc.prevent="hide">
    <header class="quick-header">
      <div class="quick-brand">
        <img src="/devdock-icon.svg" alt="" />
        <div>
          <strong>DevDock<span>.</span></strong
          ><small>项目快捷入口</small>
        </div>
      </div>
      <button class="button small" :disabled="!desktop" @click="openMain()">
        打开 DevDock <ArrowUpRight :size="13" />
      </button>
    </header>
    <div class="quick-toolbar">
      <label class="quick-search"
        ><Search :size="14" /><input
          ref="searchInput"
          v-model="query"
          placeholder="搜索项目或命令"
          aria-label="搜索项目或命令"
        /><kbd>Esc</kbd></label
      >
      <div class="quick-section-label">
        <span
          >我的项目 <small>{{ config.projects.length }}</small></span
        ><button class="icon-button" :disabled="loading" aria-label="刷新项目" @click="refresh()">
          <RefreshCw :size="13" :class="{ spinning: loading }" />
        </button>
      </div>
    </div>
    <main class="quick-projects" aria-label="快捷项目列表">
      <div v-if="loadError" class="quick-empty error">
        <AlertCircle :size="26" />
        <h2>无法读取项目</h2>
        <p>{{ loadError }}</p>
        <button class="button small" @click="refresh()">重新读取</button>
      </div>
      <div v-else-if="loading && !initialized" class="quick-empty">
        <RefreshCw :size="23" class="spinning" />
        <p>正在读取项目…</p>
      </div>
      <div v-else-if="!projects.length" class="quick-empty">
        <FolderGit2 :size="28" />
        <h2>{{ needle ? '没有匹配的项目或命令' : '还没有配置项目' }}</h2>
        <p>
          {{ needle ? '试试项目名称或脚本名称。' : '在工作台添加项目后，即可从这里快速启动。' }}
        </p>
        <button v-if="!needle" class="button small" :disabled="!desktop" @click="openMain()">
          打开 DevDock 添加项目
        </button>
      </div>
      <section v-for="project in loadError ? [] : projects" :key="project.id" class="quick-project">
        <div class="quick-project-header">
          <button
            class="quick-project-toggle"
            :aria-expanded="isExpanded(project.id)"
            @click="toggleProject(project.id)"
          >
            <span class="quick-project-icon"
              ><Terminal v-if="project.type === 'nodejs'" :size="15" /><Layers v-else :size="15"
            /></span>
            <span class="quick-project-title"
              ><strong>{{ project.name }}</strong
              ><small>{{ TYPE_LABELS[project.type] }}{{ nodeSummary(project) }}</small></span
            >
          </button>
          <button
            class="icon-button quick-open-terminal"
            :disabled="launching || loading || !desktop || !eventsReady"
            :aria-label="`仅打开目录 ${project.name}`"
            title="在终端中仅打开项目目录"
            @click="openTerminal(project, false)"
          >
            <Terminal :size="14" />
          </button>
          <button
            class="icon-button quick-run-command"
            :disabled="launching || loading || !desktop || !eventsReady"
            :aria-label="`打开并执行命令 ${project.name}`"
            :title="commandTitle(project)"
            @click="openTerminal(project, true)"
          >
            <Play :size="14" />
          </button>
          <button
            class="icon-button quick-open-project"
            :disabled="!desktop"
            :aria-label="`打开项目 ${project.name}`"
            title="在工作台打开项目"
            @click="openMain(project.id)"
          >
            <ArrowUpRight :size="14" />
          </button>
        </div>
        <div v-if="isExpanded(project.id)" class="quick-actions">
          <QuickProjectBranch :project="project" />
          <div v-for="action in projectActions(project)" :key="action.id" class="quick-action-line">
            <button
              class="quick-action"
              :disabled="
                launching ||
                loading ||
                !desktop ||
                !eventsReady ||
                (isWindows && action.kind === 'menu')
              "
              :title="actionText(action)"
              :aria-label="`执行 ${project.name}：${action.name}`"
              @click="run(project, action)"
            >
              <span class="quick-action-copy"
                ><strong>{{ action.name }}</strong
                ><code>{{ actionText(action) }}</code></span
              ><span class="quick-platform">{{
                PLATFORM_LABELS[action.platform] || action.platform
              }}</span
              ><Play :size="12" />
            </button>
            <button
              v-if="stopMenuAction(action)"
              class="icon-button quick-stop"
              :disabled="launching || loading || !desktop || !eventsReady || isWindows"
              :aria-label="`停止 ${project.name}：${action.name}`"
              title="停止当前项目的运行任务"
              @click="runStop(project, action)"
            >
              <Square :size="12" />
            </button>
          </div>
          <div v-if="!projectActions(project).length" class="quick-no-actions">
            <span>{{ project.type === 'backend' ? '后端操作待后续支持' : '暂无快捷命令' }}</span
            ><button class="text-button" :disabled="!desktop" @click="openMain(project.id)">
              前往项目操作区 <ArrowUpRight :size="12" />
            </button>
          </div>
        </div>
      </section>
    </main>
    <footer class="quick-footer">
      <div v-if="status" :class="['quick-status', { error: statusError }]" role="status">
        <span>{{ status }}</span
        ><button
          v-if="activeProjectId"
          class="text-button"
          :disabled="!desktop"
          @click="openMain(activeProjectId)"
        >
          查看任务 <ArrowUpRight :size="11" />
        </button>
      </div>
      <p v-if="mcpError" class="quick-status error" role="alert">{{ mcpError }}</p>
      <div v-if="desktop" class="quick-footer-services">
        <div class="quick-services" role="group" aria-label="服务连接状态">
          <span
            v-for="dot in statusDots"
            :key="dot.key"
            class="quick-service-dot"
            :class="{ online: dot.value === true, offline: dot.value === false }"
            role="img"
            :title="dot.label"
            :aria-label="dot.label"
            >{{ dot.name }}</span
          >
        </div>
        <button
          type="button"
          class="button small quick-mcp-toggle"
          :disabled="changingMcp || readingServices"
          @click="changeMcp"
        >
          {{ mcpButtonLabel }}
        </button>
      </div>
      <small v-else>浏览器预览 · 本地执行不可用</small>
    </footer>
  </div>
</template>
