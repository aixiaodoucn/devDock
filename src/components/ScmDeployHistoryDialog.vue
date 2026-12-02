<script setup lang="ts">
import { invoke } from '@tauri-apps/api/core';
import { computed, onMounted, ref } from 'vue';
import type { ScmProject } from '../types';

interface DeploymentRecord {
  taskId: string;
  projectId: string;
  startedAt: number;
  endedAt?: number | null;
  status: string;
  items: { moduleName: string; action: string; stage: string; status: string }[];
}

const props = defineProps<{ projects: ScmProject[] }>();
const emit = defineEmits<{ close: [] }>();
const dialog = ref<HTMLDialogElement>();
const records = ref<DeploymentRecord[]>([]);
const expandedTaskId = ref<string | null>(null);
const entries = computed(() =>
  records.value.map((record) => {
    const counts = new Map<string, number>();
    for (const { status } of record.items) counts.set(status, (counts.get(status) ?? 0) + 1);
    return { ...record, counts };
  }),
);
const loading = ref(false);
const error = ref('');
const projectNames = computed(() => new Map(props.projects.map(({ id, name }) => [id, name])));
const TIME_FORMAT = new Intl.DateTimeFormat('zh-CN', {
  year: 'numeric',
  month: '2-digit',
  day: '2-digit',
  hour: '2-digit',
  minute: '2-digit',
  second: '2-digit',
  hourCycle: 'h23',
});
const LABELS: Readonly<Record<string, string>> = {
  pending: '未执行',
  running: '执行中',
  success: '成功',
  failed: '失败',
  blocked: '已暂停',
  unverified: '待核实',
  cancelled: '已取消',
  interrupted: '已中断',
  skipped: '已跳过',
  compile: '编译',
  release: '部署',
  'compile-release': '编译并部署',
  maven: 'Maven 发布',
};
function label(value: string) {
  return LABELS[value] ?? value;
}
async function reload() {
  loading.value = true;
  error.value = '';
  try {
    records.value = await invoke<DeploymentRecord[]>('scm_deploy_history');
    if (!records.value.some(({ taskId }) => taskId === expandedTaskId.value)) {
      expandedTaskId.value = null;
    }
  } catch (reason) {
    error.value = `无法读取编译部署记录：${String(reason)}`;
  } finally {
    loading.value = false;
  }
}
onMounted(() => {
  dialog.value?.showModal();
  void reload();
});
</script>

<template>
  <dialog
    ref="dialog"
    class="history-dialog"
    aria-labelledby="deploy-history-title"
    @cancel.prevent="emit('close')"
  >
    <header>
      <div>
        <small>测试 SCM · 本机记录</small>
        <h2 id="deploy-history-title">编译部署记录</h2>
      </div>
      <button type="button" class="button small" :disabled="loading" @click="reload">
        刷新记录
      </button>
    </header>
    <div class="history-content" :aria-busy="loading">
      <p v-if="error" class="error" role="alert">{{ error }}</p>
      <p v-if="loading && !records.length" class="empty" role="status">正在读取记录…</p>
      <p v-else-if="!records.length && !error" class="empty">暂无编译部署记录</p>
      <ol v-if="entries.length" class="history-list" aria-label="历史部署任务">
        <li v-for="record in entries" :key="record.taskId" class="history-record">
          <div class="record-overview">
            <div class="project">
              <strong>{{
                projectNames.get(record.projectId) || `项目 ${record.projectId}`
              }}</strong>
              <small v-if="projectNames.get(record.projectId)" class="project-id">
                项目 {{ record.projectId }}
              </small>
            </div>
            <dl class="record-times">
              <div>
                <dt>开始时间</dt>
                <dd>
                  <time :datetime="new Date(record.startedAt).toISOString()">
                    {{ TIME_FORMAT.format(record.startedAt) }}
                  </time>
                </dd>
              </div>
              <div>
                <dt>结束时间</dt>
                <dd>
                  <time
                    v-if="record.endedAt != null"
                    :datetime="new Date(record.endedAt).toISOString()"
                  >
                    {{ TIME_FORMAT.format(record.endedAt) }}
                  </time>
                  <span v-else class="muted">未记录</span>
                </dd>
              </div>
            </dl>
            <span class="status" :data-status="record.status">{{ label(record.status) }}</span>
          </div>
          <div class="record-modules">
            <div class="module-summary">
              <strong class="module-count">{{ record.items.length }} 个模块</strong>
              <span
                v-for="[status, count] in record.counts"
                :key="status"
                class="status"
                :data-status="status"
              >
                {{ label(status) }} {{ count }}
              </span>
            </div>
            <button
              v-if="record.items.length"
              type="button"
              class="button small record-toggle"
              :aria-expanded="expandedTaskId === record.taskId"
              :aria-controls="`scm-modules-${record.taskId}`"
              @click="expandedTaskId = expandedTaskId === record.taskId ? null : record.taskId"
            >
              {{ expandedTaskId === record.taskId ? '收起模块' : '展开模块' }}
            </button>
          </div>
          <div :id="`scm-modules-${record.taskId}`" :hidden="expandedTaskId !== record.taskId">
            <ul v-if="expandedTaskId === record.taskId" class="modules" aria-label="模块明细">
              <li v-for="item in record.items" :key="item.moduleName">
                <div>
                  <strong>{{ item.moduleName }}</strong>
                  <small>{{ label(item.stage || item.action) }}</small>
                </div>
                <span class="status" :data-status="item.status">{{ label(item.status) }}</span>
              </li>
            </ul>
          </div>
        </li>
      </ol>
    </div>
    <footer>
      <small>本机仅保留最新 20 条记录</small>
      <button type="button" class="button" @click="emit('close')">关闭</button>
    </footer>
  </dialog>
</template>

<style scoped>
.history-dialog {
  box-sizing: border-box;
  width: min(660px, calc(100vw - 24px));
  height: fit-content;
  max-height: 78vh;
  max-height: 78dvh;
  margin: auto;
  padding: 0;
  overflow: hidden;
  border: 1px solid var(--line);
  border-radius: 10px;
  background: var(--paper);
  color: var(--ink);
  font-size: 13px;
  line-height: 1.4;
}
.history-dialog[open] {
  display: flex;
  flex-direction: column;
}
.history-dialog::backdrop {
  background: #0006;
}
header,
footer {
  display: flex;
  align-items: center;
  justify-content: space-between;
  flex: none;
  gap: 8px;
  padding: 8px 12px;
}
.history-dialog .button {
  min-height: 28px;
  padding: 3px 8px;
  border-radius: 5px;
  font-size: 12px;
}
header {
  border-bottom: 1px solid var(--line);
}
h2 {
  margin: 1px 0 0;
  font-size: 16px;
}
footer {
  border-top: 1px solid var(--line);
}
.history-content {
  flex: 0 1 auto;
  min-height: 0;
  overflow: auto;
  overscroll-behavior: contain;
}
.empty,
.error {
  margin: 0;
  padding: 12px;
}
small,
.muted,
.empty,
dt {
  color: var(--muted);
}
.history-list,
.modules {
  display: grid;
  margin: 0;
  list-style: none;
}
.history-list {
  gap: 6px;
  padding: 8px 12px;
}
.history-record {
  border: 1px solid var(--line);
  border-radius: 8px;
}
.record-overview {
  display: grid;
  grid-template-columns: minmax(0, 1fr) auto auto;
  align-items: center;
  gap: 4px 10px;
  padding: 6px 8px;
}
.project,
.modules li > div {
  overflow-wrap: anywhere;
}
.record-times {
  display: flex;
  flex-wrap: wrap;
  gap: 2px 10px;
  margin: 0;
  font-size: 11px;
}
.record-times > div {
  display: flex;
  align-items: baseline;
  flex-wrap: wrap;
  gap: 0 4px;
}
dd {
  margin: 0;
}
time,
.project-id {
  font-family: ui-monospace, monospace;
  font-variant-numeric: tabular-nums;
}
time,
.status {
  white-space: nowrap;
}
.project-id,
.modules small {
  display: block;
  margin-top: 2px;
}
.record-modules,
.module-summary {
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  gap: 4px;
}
.record-modules {
  justify-content: space-between;
  padding: 3px 8px;
  border-top: 1px solid var(--line);
}
.module-count {
  margin-right: 4px;
  font-size: 0.85em;
}
.modules {
  grid-template-columns: repeat(auto-fit, minmax(min(100%, 200px), 1fr));
  gap: 4px;
  max-height: min(30vh, 220px);
  padding: 4px 8px;
  border-top: 1px solid var(--line);
  overflow: auto;
}
.modules li {
  display: flex;
  align-items: start;
  justify-content: space-between;
  gap: 6px;
  padding: 4px 6px;
  border: 1px solid var(--line);
  border-radius: 5px;
}
@media (max-width: 560px) {
  .record-overview {
    grid-template-columns: minmax(0, 1fr) auto;
  }
  .record-times {
    grid-row: 2;
    grid-column: 1 / -1;
  }
}
.status {
  display: inline-block;
  padding: 0 5px;
  border: 1px solid var(--line);
  border-radius: 4px;
  font-size: 11px;
  line-height: 1.5;
}
.status[data-status='success'] {
  color: var(--success-text);
  background: var(--success-soft);
}
.status[data-status='running'] {
  color: var(--accent-text);
  background: var(--accent-soft);
}
.status[data-status='failed'] {
  color: var(--danger-text);
  background: var(--danger-soft);
}
.status:is([data-status='unverified'], [data-status='blocked']) {
  color: var(--warning-text);
  background: var(--warning-soft);
}
</style>
