<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted, ref } from 'vue';
import { ArrowUp, ArrowDown, Trash2 } from 'lucide-vue-next';
import { invoke } from '@tauri-apps/api/core';

import { api } from '../api';
import type { ScmModule } from '../types';
const props = defineProps<{
  projectId: string;
  developmentId?: string;
  developmentModules?: ScmModule[];
}>();
const developmentIds = ref(new Set<string>());
const showAll = ref(false);
const latestId = ref('');
const emit = defineEmits<{ close: [] }>();
type Action = 'compile' | 'release' | 'compile-release' | 'maven';
type Module = {
  moduleName: string;
  gitId: string;
  branch: string;
  environment: string;
  canCompile: boolean;
  canRelease: boolean;
  canMaven: boolean;
};
type Step = { moduleName: string; action: Action };
type Item = Step & {
  stage: string;
  status: string;
  message: string;
  startFailed?: boolean;
  logUrl?: string;
  projectUrl?: string;
};
type Task = { status: string; items: Item[] };
const names: Record<string, string> = {
  compile: '编译代码',
  release: '部署环境',
  'compile-release': '编译并部署',
  maven: 'deploy',
  pending: '等待中',
  running: '执行中',
  success: '成功',
  failed: '失败',
  skipped: '未执行',
  unverified: '待人工核实',
  cancelled: '已取消',
  blocked: '等待处理失败模块',
};
const label = (v: string) => names[v] || v;
const isActiveTask = (status: string) => ['running', 'unverified', 'blocked'].includes(status);

function jobStages(item: Item) {
  if (item.action !== 'compile-release') {
    return [{ stage: item.stage || item.action, status: item.status }];
  }
  // 进入部署阶段意味着编译及其完成标记已成功；编译失败时不会启动部署。
  if (item.stage === 'release' || item.status === 'success') {
    return [
      { stage: 'compile', status: 'success' },
      { stage: 'release', status: item.status },
    ];
  }
  const releaseStatus = ['pending', 'running'].includes(item.status) ? 'pending' : 'skipped';
  return [
    { stage: 'compile', status: item.status },
    { stage: 'release', status: releaseStatus },
  ];
}
const dialog = ref<HTMLDialogElement>();
const modules = ref<Module[]>([]),
  search = ref(''),
  batches = ref<Step[][]>([]),
  taskId = ref('');
const task = ref<Task>(),
  error = ref(''),
  message = ref(''),
  busy = ref(false),
  fallback = ref('');
const filtered = computed(() =>
  modules.value.filter(
    (m) =>
      (!props.developmentId || showAll.value || developmentIds.value.has(m.gitId)) &&
      m.moduleName.toLowerCase().includes(search.value.trim().toLowerCase()),
  ),
);
const byName = computed(() => new Map(modules.value.map((m) => [m.moduleName, m])));
const selected = computed(() => new Set(batches.value.flat().map((s) => s.moduleName)));
const selectable = computed(() => filtered.value.filter((m) => actions(m).length));
const selectedInView = computed(
  () => selectable.value.filter((m) => selected.value.has(m.moduleName)).length,
);
// 批量勾选只追加当前可见的新模块，不重排用户已经安排的批次。
function setVisibleSelection(checked: boolean) {
  if (checked) {
    const added = selectable.value.filter((m) => !selected.value.has(m.moduleName));
    batches.value.push(...added.map((m) => [{ moduleName: m.moduleName, action: actions(m)[0] }]));
  } else {
    const visible = new Set(selectable.value.map((m) => m.moduleName));
    batches.value = batches.value
      .map((batch) => batch.filter((step) => !visible.has(step.moduleName)))
      .filter((batch) => batch.length);
  }
}
const canCancel = computed(() => !!task.value && isActiveTask(task.value.status));
const canResolve = computed(() => ['blocked', 'unverified'].includes(task.value?.status ?? ''));
const confirmingCancel = ref(false);
const refreshingLogs = ref(false);
let disposed = false;
let timer: ReturnType<typeof setTimeout> | undefined;
let refreshVersion = 0;
function actions(m?: Module): Action[] {
  if (!m) return [];
  const result: Action[] = [];
  if (m.canMaven && m.moduleName.endsWith('-api')) result.push('maven');
  if (m.canCompile && m.canRelease) result.push('compile-release');
  if (m.canCompile) result.push('compile');
  if (m.canRelease) result.push('release');
  return result;
}
function removeModule(moduleName: string) {
  batches.value = batches.value
    .map((batch) => batch.filter((step) => step.moduleName !== moduleName))
    .filter((batch) => batch.length);
}
function toggle(m: Module) {
  if (selected.value.has(m.moduleName)) removeModule(m.moduleName);
  else if (actions(m).length)
    batches.value.push([{ moduleName: m.moduleName, action: actions(m)[0] }]);
}
// 批内只调整显示顺序；越过首尾时仅移动当前模块，并遵守目标批次的并发上限。
function destination(index: number, row: number, offset: -1 | 1) {
  const next = row + offset;
  if (next >= 0 && next < batches.value[index].length) return { index, row: next };
  const adjacent = batches.value[index + offset];
  if (!adjacent || adjacent.length >= MAX_BATCH_SIZE) return;
  return { index: index + offset, row: offset < 0 ? adjacent.length : 0 };
}
function moveModule(index: number, row: number, offset: -1 | 1) {
  const target = destination(index, row, offset);
  if (!target) return;
  const source = batches.value[index];
  const [step] = source.splice(row, 1);
  batches.value[target.index].splice(target.row, 0, step);
  if (!source.length) batches.value.splice(index, 1);
}
function join(index: number) {
  batches.value[index - 1].push(...batches.value.splice(index, 1)[0]);
}
function split(index: number, row: number) {
  const step = batches.value[index].splice(row, 1);
  batches.value.splice(index + 1, 0, step);
}
async function run(fn: () => Promise<void>) {
  if (busy.value) return;
  busy.value = true;
  error.value = '';
  message.value = '';
  fallback.value = '';
  try {
    await fn();
  } catch (reason) {
    error.value = String(reason);
  } finally {
    busy.value = false;
  }
}
// 与 SCM 调度器的同批并发上限一致；API 批次全部排在普通服务之前。
const MAX_BATCH_SIZE = 4;
function defaultBatches(candidates: Module[]): Step[][] {
  const apiSteps: Step[] = [],
    serviceSteps: Step[] = [];
  for (const m of candidates) {
    const action = actions(m)[0];
    if (!developmentIds.value.has(m.gitId) || !action) continue;
    (/api$/i.test(m.moduleName) ? apiSteps : serviceSteps).push({
      moduleName: m.moduleName,
      action,
    });
  }
  const result: Step[][] = [];
  for (const group of [apiSteps, serviceSteps]) {
    for (let i = 0; i < group.length; i += MAX_BATCH_SIZE)
      result.push(group.slice(i, i + MAX_BATCH_SIZE));
  }
  return result;
}
async function loadModules() {
  modules.value = await invoke<Module[]>('scm_deploy_modules', { projectId: props.projectId });
  if (props.developmentId) {
    // 开发项目只限定默认候选范围；实际分支、IP 和动作始终来自测试项目。
    const dev = props.developmentModules ?? (await api.scmProjectModules(props.developmentId));
    developmentIds.value = new Set(dev.flatMap((m) => (m.gitId ? [m.gitId] : [])));
  }
  batches.value = defaultBatches(modules.value);
}
async function refreshTask() {
  clearTimeout(timer);
  const id = taskId.value;
  if (!id || disposed) return;
  // 忽略旧的状态响应，避免它覆盖取消后的终态。
  const version = ++refreshVersion;
  const isCurrent = () => !disposed && taskId.value === id && version === refreshVersion;
  try {
    const result = await invoke<Task>('scm_deploy_status', { taskId: id });
    if (!isCurrent()) return;
    task.value = result;
    if (isActiveTask(result.status)) timer = setTimeout(refreshTask, 1500);
    else confirmingCancel.value = false;
  } catch (reason) {
    if (isCurrent()) error.value = `读取任务状态失败：${String(reason)}`;
  }
}
async function refreshLogs() {
  const id = taskId.value;
  if (!id || disposed || busy.value || refreshingLogs.value) return;
  refreshingLogs.value = true;
  error.value = '';
  try {
    await invoke('scm_deploy_refresh_logs', { taskId: id });
    if (!disposed && taskId.value === id && task.value?.status !== 'cancelled') {
      await refreshTask();
    }
  } catch (reason) {
    if (!disposed && taskId.value === id && task.value?.status !== 'cancelled') {
      error.value = `请求重读部署日志失败：${String(reason)}`;
    }
  } finally {
    refreshingLogs.value = false;
  }
}
async function cancelTask() {
  await run(async () => {
    const result = await invoke<Task>('scm_deploy_cancel', { taskId: taskId.value });
    clearTimeout(timer);
    refreshVersion++;
    task.value = result;
    confirmingCancel.value = false;
  });
}
async function start() {
  if (!batches.value.length) return;
  await run(async () => {
    // 直接提交仍使用后台预检生成的计划，不用列表中的分支与环境直接发起操作。
    const { planId } = await invoke<{ planId: string }>('scm_deploy_prepare', {
      projectId: props.projectId,
      batches: batches.value,
    });
    if (disposed) return;
    taskId.value = await invoke<string>('scm_deploy_execute', { planId });
    latestId.value = taskId.value;
    await refreshTask();
  });
}
async function newPlan() {
  await run(async () => {
    await loadModules();
    taskId.value = '';
    task.value = undefined;
  });
}
function argsFor(item: Item) {
  return { taskId: taskId.value, moduleName: item.moduleName, stage: item.stage };
}
function itemUrl(item: Item) {
  return item.projectUrl || item.logUrl || '';
}
async function analyze(item: Item) {
  await run(async () => {
    const args = argsFor(item);
    const { filePath } = await invoke<{ filePath: string }>('scm_export_task_log', args);
    fallback.value = `${item.moduleName} ${label(item.stage)}${item.status === 'unverified' ? '结果待核实' : '失败'}。请读取本地日志 ${filePath}，分析一下错误原因。`;
    await copyText(fallback.value);
  });
}
async function copyText(value: string) {
  try {
    await navigator.clipboard.writeText(value);
    message.value = '已复制。';
  } catch {
    error.value = '无法访问剪贴板，请选中文字手动复制。';
  }
}
async function retryItem(item: Item) {
  await run(async () => {
    await invoke('scm_deploy_retry', { taskId: taskId.value, moduleName: item.moduleName });
    await refreshTask();
  });
}
async function confirmItem(item: Item, success: boolean) {
  await run(async () => {
    await invoke('scm_deploy_confirm', {
      taskId: taskId.value,
      moduleName: item.moduleName,
      success,
    });
    await refreshTask();
  });
}
onMounted(() => {
  dialog.value?.showModal();
  void run(async () => {
    // 先恢复最新任务，SCM 临时离线也不影响查看已保存的失败信息。
    taskId.value =
      (await invoke<string | null>('scm_deploy_latest', { projectId: props.projectId })) || '';
    latestId.value = taskId.value;
    if (taskId.value) {
      await refreshTask();
      if (!task.value || isActiveTask(task.value.status)) return;
      taskId.value = '';
      task.value = undefined;
    }
    await loadModules();
  });
});
onBeforeUnmount(() => {
  disposed = true;
  clearTimeout(timer);
});
</script>
<template>
  <dialog
    ref="dialog"
    class="deploy-dialog"
    aria-labelledby="scm-deploy-title"
    @cancel.prevent="!busy && emit('close')"
  >
    <header>
      <div>
        <small>测试 SCM 项目 {{ projectId }}</small>
        <h2 id="scm-deploy-title">编译部署</h2>
      </div>
    </header>
    <div class="deploy-content">
      <p v-if="error" class="error" role="alert">{{ error }}</p>
      <p v-if="message" role="status">{{ message }}</p>
      <div v-if="fallback">
        <p>请先审阅日志和提示，确认后自行粘贴到 Claude Code。不会自动发送。</p>
        <textarea readonly aria-label="分析文字" :value="fallback" /><button
          class="button small"
          @click="copyText(fallback)"
        >
          复制分析文字
        </button>
      </div>
      <template v-if="taskId"
        ><p>
          任务 {{ taskId }} ·
          <strong class="task-status" :data-status="task?.status">
            {{ task ? label(task.status) : '读取中' }}
            <span v-if="task?.status === 'running'" class="status-spinner" aria-hidden="true" />
          </strong>
        </p>
        <p v-if="canResolve">
          重试前请确认 SCM
          没有仍在运行的同一操作；仅在核实该模块的计划操作全部完成后，才使用人工确认。
        </p>
        <section v-for="item in task?.items" :key="item.moduleName" class="job">
          <strong>{{ item.moduleName }}</strong>
          <dl class="job-stages">
            <div v-for="step in jobStages(item)" :key="step.stage" class="job-stage">
              <dt>{{ label(step.stage) }}</dt>
              <dd :data-status="step.status">
                {{ label(step.status) }}
                <span v-if="step.status === 'running'" class="status-spinner" aria-hidden="true" />
              </dd>
            </div>
          </dl>
          <p
            v-if="item.message && item.status !== 'running'"
            class="job-message"
            :data-status="item.status"
          >
            <strong v-if="item.status === 'failed'">失败原因：</strong>{{ item.message }}
          </p>
          <template v-if="!item.startFailed && ['failed', 'unverified'].includes(item.status)"
            ><div v-if="itemUrl(item)" class="log">
              <code>{{ itemUrl(item) }}</code
              ><button
                class="button small"
                :disabled="busy"
                @click="
                  run(async () => {
                    await invoke('scm_deploy_open_log', argsFor(item));
                  })
                "
              >
                {{ item.projectUrl ? '打开 SCM 项目页' : '打开日志' }}</button
              ><button class="button small" @click="copyText(itemUrl(item))">复制地址</button>
            </div>
            <p v-else>没有可直接打开的 SCM 日志地址。</p>
            <button class="button small" :disabled="busy" @click="analyze(item)">
              导出并复制分析提示
            </button></template
          >
          <p
            v-if="
              item.status === 'unverified' &&
              item.action === 'compile-release' &&
              item.stage === 'compile'
            "
            class="job-message"
          >
            此批次尚未发起该模块的部署。只有在 SCM 核实编译和部署均已完成后，才能确认已完成。
          </p>
          <div v-if="canResolve && ['failed', 'unverified'].includes(item.status)" class="controls">
            <button
              v-if="item.status === 'failed'"
              class="button small"
              :disabled="busy"
              @click="retryItem(item)"
            >
              重试
            </button>
            <button class="button small" :disabled="busy" @click="confirmItem(item, true)">
              人工确认已完成
            </button>
            <button
              v-if="item.status === 'unverified'"
              class="button small"
              :disabled="busy"
              @click="confirmItem(item, false)"
            >
              确认失败
            </button>
          </div>
        </section>
      </template>
      <template v-else>
        <div class="scope-controls">
          <div class="scope-summary" aria-live="polite">
            <strong>候选范围</strong>
            <span>{{
              developmentId && !showAll
                ? `开发 SCM ${developmentId} 涉及的模块`
                : `测试 SCM ${projectId} 的全部模块`
            }}</span>
          </div>
          <label v-if="developmentId"
            ><input type="checkbox" v-model="showAll" />显示全部测试模块</label
          >
          <button
            v-if="latestId"
            class="button small"
            :disabled="busy"
            @click="
              taskId = latestId;
              refreshTask();
            "
          >
            查看最近任务
          </button>
        </div>
        <div class="selection-bar">
          <h3>选择模块</h3>
          <small aria-live="polite"
            >当前可选 {{ selectable.length }} · 已选 {{ selectedInView }}</small
          >
          <div class="selection-actions">
            <button
              class="button small"
              :disabled="busy || selectedInView === selectable.length"
              title="选择当前结果中的所有可操作模块"
              @click="setVisibleSelection(true)"
            >
              全选
            </button>
            <button
              class="button small"
              :disabled="busy || !selectedInView"
              title="取消选择当前结果中的模块"
              @click="setVisibleSelection(false)"
            >
              取消全选
            </button>
          </div>
        </div>
        <input
          v-model="search"
          type="search"
          aria-label="搜索当前范围的模块"
          placeholder="搜索当前范围的模块"
        />
        <div class="module-list">
          <label
            v-for="m in filtered"
            :key="m.gitId"
            :class="{ checked: selected.has(m.moduleName) }"
            ><input
              type="checkbox"
              :checked="selected.has(m.moduleName)"
              :disabled="busy || !actions(m).length"
              @change="toggle(m)"
            /><span>{{ m.moduleName }}</span> <small :title="m.branch">{{ m.branch }}</small></label
          >
          <p v-if="!filtered.length">{{ busy ? '正在加载…' : '无匹配模块' }}</p>
        </div>
        <div class="selection-bar">
          <h3>安排执行批次</h3>
          <small>{{ batches.length }} 批 · {{ selected.size }} 个模块</small>
        </div>
        <small>批次顺序执行，同批并行；遇到失败时暂停后续批次，处理完后再继续。</small>
        <section
          v-for="(batch, index) in batches"
          :key="batch[0].moduleName"
          class="job plan-batch"
        >
          <div class="controls">
            <strong>第 {{ index + 1 }} 批</strong><small>{{ batch.length }} 个模块</small>
            <button
              class="button small join-batch"
              :disabled="
                busy || !index || batches[index - 1].length + batch.length > MAX_BATCH_SIZE
              "
              @click="join(index)"
            >
              与上一批并行
            </button>
          </div>
          <div v-for="(step, row) in batch" :key="step.moduleName" class="step">
            <div class="step-main">
              <div class="step-info">
                <strong>{{ step.moduleName }}</strong>
                <small class="step-ip">{{ byName.get(step.moduleName)?.environment }}</small>
              </div>
              <div class="step-actions">
                <select
                  v-model="step.action"
                  :disabled="busy"
                  :aria-label="`${step.moduleName} 动作`"
                >
                  <option v-for="a in actions(byName.get(step.moduleName))" :key="a" :value="a">
                    {{ label(a) }}
                  </option>
                </select>
                <button
                  class="button small split-batch"
                  :disabled="busy || batch.length === 1"
                  @click="split(index, row)"
                >
                  {{ batch.length === 1 ? '已单独成批' : '单独成批' }}
                </button>
                <button
                  v-for="offset in [-1, 1] as const"
                  :key="offset"
                  class="button small order-icon"
                  :aria-label="`${offset < 0 ? '上移' : '下移'} ${step.moduleName}`"
                  :title="
                    offset < 0
                      ? row === 0
                        ? '移入上一批'
                        : '在本批上移'
                      : row === batch.length - 1
                        ? '移入下一批'
                        : '在本批下移'
                  "
                  :disabled="busy || !destination(index, row, offset)"
                  @click="moveModule(index, row, offset)"
                >
                  <component :is="offset < 0 ? ArrowUp : ArrowDown" :size="14" aria-hidden="true" />
                </button>
                <button
                  type="button"
                  class="button small order-icon remove-step"
                  :disabled="busy"
                  :aria-label="`从本次计划移除 ${step.moduleName}`"
                  title="从本次计划移除"
                  @click="removeModule(step.moduleName)"
                >
                  <Trash2 :size="14" aria-hidden="true" />
                </button>
              </div>
            </div>
            <small class="step-branch">测试分支：{{ byName.get(step.moduleName)?.branch }}</small>
          </div>
        </section>
      </template>
    </div>
    <footer>
      <template v-if="taskId">
        <button
          class="button footer-refresh"
          :disabled="busy || refreshingLogs"
          :aria-busy="refreshingLogs"
          @click="refreshLogs"
        >
          {{ refreshingLogs ? '刷新中…' : '刷新状态' }}
        </button>
        <template v-if="canCancel">
          <template v-if="confirmingCancel">
            <span role="status"
              >只停止本地队列；已发给 SCM 的操作可能仍在运行，请核对后再重跑。</span
            >
            <button class="button footer-cancel" :disabled="busy" @click="cancelTask">
              确认取消部署
            </button>
            <button class="button" :disabled="busy" @click="confirmingCancel = false">
              返回任务
            </button>
          </template>
          <button
            v-else
            class="button footer-cancel"
            :disabled="busy"
            @click="confirmingCancel = true"
          >
            取消部署
          </button>
        </template>
        <button
          v-if="task && !isActiveTask(task.status)"
          class="button"
          :disabled="busy"
          @click="newPlan"
        >
          新建计划
        </button>
      </template>
      <button v-else class="button primary" :disabled="busy || !batches.length" @click="start">
        开始编译部署
      </button>
      <button class="button footer-close" :disabled="busy" @click="emit('close')">关闭</button>
    </footer>
  </dialog>
</template>
<style scoped>
.deploy-dialog {
  width: min(760px, 92vw);
  max-height: 88vh;
  overflow: hidden;
  margin: auto;
  padding: 16px;
  border: 1px solid var(--line);
  border-radius: 12px;
  color: var(--ink);
  background: var(--paper);
}
.deploy-dialog[open] {
  display: grid;
  grid-template-rows: auto minmax(0, 1fr) auto;
}
.deploy-content {
  overflow: auto;
  overscroll-behavior: contain;
}
.deploy-dialog::backdrop {
  background: #0006;
}
.deploy-dialog header,
.controls,
.deploy-dialog footer,
.scope-controls,
.log {
  display: flex;
  align-items: center;
  gap: 8px;
  flex-wrap: wrap;
}
.deploy-dialog header {
  justify-content: space-between;
}
.deploy-dialog footer {
  justify-content: flex-end;
  padding-top: 10px;
  border-top: 1px solid var(--line);
}
.footer-refresh {
  background: var(--accent-soft);
  color: var(--accent-text);
  border-color: var(--accent-border);
}
.footer-cancel {
  background: var(--danger-soft);
  color: var(--danger);
  border-color: var(--danger-border);
}
.footer-close {
  background: color-mix(in srgb, var(--ink) 6%, var(--paper));
  color: var(--ink);
}
.deploy-dialog
  footer
  .button:is(.footer-refresh, .footer-cancel, .footer-close):hover:not(:disabled) {
  border-color: currentColor;
}
.module-list {
  max-height: 180px;
  overflow: auto;
  margin: 10px 0;
}
.module-list label {
  display: grid;
  grid-template-columns: 16px auto minmax(0, 1fr);
  align-items: center;
  gap: 8px;
  padding: 5px 8px;
  border-radius: 5px;
  cursor: pointer;
}
.module-list label.checked {
  background: color-mix(in srgb, var(--accent) 8%, transparent);
}
.module-list label:focus-within {
  outline: 1px solid var(--accent);
  outline-offset: -1px;
}
.module-list label small {
  overflow: hidden;
  white-space: nowrap;
  text-overflow: ellipsis;
  color: var(--muted);
}
.deploy-dialog input[type='checkbox'] {
  width: 16px;
  height: 16px;
  min-height: 0;
  padding: 0;
  margin: 0;
  flex: none;
  accent-color: var(--accent);
}
.job {
  border-top: 1px solid var(--line);
  padding: 6px 0;
}
.job-stages {
  display: flex;
  flex-wrap: wrap;
  gap: 6px;
  margin: 6px 0 0;
}
.job-stage {
  display: flex;
  align-items: baseline;
  gap: 8px;
  padding: 3px 8px;
  border: 1px solid var(--line);
  border-radius: 5px;
  background: var(--surface-subtle);
}
.job-stage dt {
  color: var(--muted);
}
.job-stage dd {
  margin: 0;
  font-weight: 600;
}
.task-status[data-status='success'],
.job-stage dd[data-status='success'] {
  color: var(--success-text);
}
.task-status:is([data-status='failed'], [data-status='blocked']),
.job-stage dd[data-status='failed'],
.job-message[data-status='failed'] {
  color: var(--danger);
}
.job-stage dd[data-status='running'] {
  color: var(--accent-text);
}
.task-status[data-status='unverified'],
.job-stage dd[data-status='unverified'] {
  color: var(--warning-text);
}
.status-spinner {
  display: inline-block;
  width: 0.8em;
  height: 0.8em;
  box-sizing: border-box;
  margin-inline-start: 0.25em;
  border: 2px solid currentColor;
  border-right-color: transparent;
  border-radius: 50%;
  color: var(--accent-text);
  vertical-align: -0.05em;
  animation: status-spin 0.8s linear infinite;
}
@keyframes status-spin {
  to {
    transform: rotate(1turn);
  }
}
@media (prefers-reduced-motion: reduce) {
  .status-spinner {
    animation: none;
  }
}
.job-message {
  margin: 6px 0;
  overflow-wrap: anywhere;
}
.step {
  margin-top: 6px;
  min-width: 0;
}
.step-main {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 4px 8px;
}
.step-main strong {
  overflow-wrap: anywhere;
}
.step-ip {
  font-variant-numeric: tabular-nums;
}
.step-main select {
  width: auto;
  flex: 0 0 auto;
  min-width: 0;
}
.step-branch {
  display: block;
  margin-top: 2px;
  color: var(--muted);
  overflow-wrap: anywhere;
}
.scope-controls {
  padding: 6px 0 10px;
}
.scope-summary {
  display: flex;
  flex-wrap: wrap;
  align-items: baseline;
  gap: 6px;
  margin-inline-end: auto;
  font-size: 12px;
}
.scope-summary strong {
  color: var(--muted);
}
.step-main .order-icon {
  display: inline-grid;
  place-items: center;
  width: var(--control-height-small);
  padding: 0;
}
.step-main select,
.step-main .button.small {
  box-sizing: border-box;
  height: var(--control-height-small);
  min-height: var(--control-height-small);
  padding-block: 0;
}
.scope-controls label {
  display: inline-flex;
  flex-direction: row;
  cursor: pointer;
  align-items: center;
  gap: 4px;
}
.deploy-dialog h2,
.deploy-dialog h3 {
  margin: 4px 0;
}
.log code,
small {
  overflow-wrap: anywhere;
}
.deploy-dialog textarea {
  width: 100%;
}

.selection-bar,
.selection-actions,
.step-info,
.step-actions {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 6px 8px;
}
.selection-bar {
  margin: 10px 0 6px;
}
.selection-bar small,
.plan-batch .controls small,
.step-ip {
  color: var(--muted);
}
.selection-actions,
.plan-batch .controls button {
  margin-inline-start: auto;
}
.plan-batch {
  margin: 8px 0;
  padding: 0;
  border: 1px solid var(--line);
  border-radius: 8px;
}
.plan-batch .controls {
  background: var(--surface-subtle);
  padding: 6px 10px;
  border-radius: 7px 7px 0 0;
}
.plan-batch .step {
  padding: 8px 10px;
  border-top: 1px solid var(--line);
}
.plan-batch .step-main {
  justify-content: space-between;
}
.step-info {
  flex: 1 1 180px;
  min-width: 0;
}
.step-actions {
  gap: 4px;
}
.plan-batch .join-batch {
  background: var(--success-soft);
  color: var(--success-text);
}
.plan-batch .split-batch {
  background: var(--warning-soft);
  color: var(--warning-text);
}
.plan-batch .order-icon {
  background: var(--accent-soft);
  color: var(--accent-text);
}
.plan-batch .remove-step {
  background: var(--danger-soft);
  color: var(--danger-text);
}
.plan-batch .button:disabled {
  background: var(--surface-subtle);
  color: var(--muted);
}
.plan-batch .button:hover:not(:disabled) {
  border-color: currentColor;
}
</style>
