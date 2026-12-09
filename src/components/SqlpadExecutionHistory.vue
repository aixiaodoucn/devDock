<script setup lang="ts">
import { computed, onMounted, ref } from 'vue';
import { api } from '../api';
import ExecutionDeleteDialog from './ExecutionDeleteDialog.vue';
import SqlpadExecutionDetails from './SqlpadExecutionDetails.vue';
import type { SqlpadExecutionSummary } from '../types';

const props = withDefaults(defineProps<{ source?: 'sqlpad' | 'mysql' }>(), { source: 'sqlpad' });
const HISTORY_SOURCES = {
  sqlpad: {
    title: 'SQLPad 执行记录',
    list: api.sqlpadExecutionHistory,
    getLimit: api.sqlpadHistoryLimit,
    setLimit: api.sqlpadSetHistoryLimit,
    remove: api.sqlpadDeleteExecution,
    clear: api.sqlpadClearHistory,
  },
  mysql: {
    title: 'MySQL 直连执行记录',
    list: api.mysqlExecutionHistory,
    getLimit: api.mysqlHistoryLimit,
    setLimit: api.mysqlSetHistoryLimit,
    remove: api.mysqlDeleteExecution,
    clear: api.mysqlClearHistory,
  },
};
const historySource = computed(() => HISTORY_SOURCES[props.source]);

const records = ref<SqlpadExecutionSummary[]>([]);
const mysqlDetailsRevision = ref(0);
const loading = ref(false);
const failed = ref(false);
const rerunningId = ref<string | null>(null);

const limit = ref<number | null>(null);
const draft = ref<number | string>('');
const limitLoading = ref(false);
const limitError = ref(false);
const actionError = ref('');
const pending = ref<{ kind: 'delete'; id: string } | { kind: 'clear' } | null>(null);
const deleteDialog = ref<InstanceType<typeof ExecutionDeleteDialog> | null>(null);
const clearDialog = ref<InstanceType<typeof ExecutionDeleteDialog> | null>(null);
const refreshButton = ref<HTMLButtonElement | null>(null);
const saving = ref(false);
const busy = computed(() => loading.value || saving.value || rerunningId.value !== null);
const validLimit = computed(
  () =>
    typeof draft.value === 'number' &&
    Number.isInteger(draft.value) &&
    draft.value >= 1 &&
    draft.value <= 10000,
);

async function loadLimit() {
  limitLoading.value = true;
  limitError.value = false;
  try {
    limit.value = draft.value = await historySource.value.getLimit();
  } catch {
    limitError.value = true;
  } finally {
    limitLoading.value = false;
  }
}

async function saveLimit() {
  if (busy.value || limit.value === null || !validLimit.value || draft.value === limit.value)
    return;
  saving.value = true;
  pending.value = null;
  actionError.value = '';
  try {
    limit.value = draft.value = await historySource.value.setLimit(Number(draft.value));
    await refresh();
  } catch {
    actionError.value = '保存保留上限失败，请重试。';
  } finally {
    saving.value = false;
  }
}

function requestDelete(id: string, event: MouseEvent) {
  pending.value = { kind: 'delete', id };
  deleteDialog.value?.open(event.currentTarget as HTMLButtonElement);
}

function requestClear(event: MouseEvent) {
  if (busy.value || !records.value.length) return;
  pending.value = { kind: 'clear' };
  clearDialog.value?.open(event.currentTarget as HTMLButtonElement);
}

async function confirmRemoval() {
  const action = pending.value;
  if (busy.value || !action) return;
  saving.value = true;
  actionError.value = '';
  try {
    if (action.kind === 'delete') await historySource.value.remove(action.id);
    else await historySource.value.clear();
    await refresh();
  } catch {
    actionError.value =
      action.kind === 'delete' ? '删除执行记录失败，请重试。' : '清空执行记录失败，请重试。';
  } finally {
    pending.value = null;
    saving.value = false;
  }
}

async function rerun(record: SqlpadExecutionSummary) {
  // MySQL 记录可能是写入操作，不允许从历史恢复执行。
  if (props.source !== 'sqlpad' || record.canRerun !== true || busy.value) return;
  pending.value = null;
  actionError.value = '';
  rerunningId.value = record.id;
  try {
    await api.sqlpadRerunExecution(record.id);
  } catch {
    actionError.value = `「${record.connection}」重新执行失败，请查看执行记录后重试。`;
  } finally {
    // 执行失败也可能留下记录，列表顺序以桌面端返回的数据为准。
    await refresh();
    rerunningId.value = null;
  }
}

async function refresh() {
  if (loading.value) return;
  pending.value = null;
  loading.value = true;
  failed.value = false;
  try {
    const history = await historySource.value.list();
    // SQLPad 保存「来源 · 库名 [连接 ID]」，列表和重跑提示只展示库名。
    records.value =
      props.source === 'sqlpad'
        ? history.map((record) => ({
            ...record,
            connection: record.connection.replace(/^https?:\/\/\S+ · (.*) \[[^\]]+\]$/u, '$1'),
          }))
        : history;
    // 待定的 MySQL 写入可能已结束，刷新后重新展开才能读取最新结果。
    if (props.source === 'mysql') mysqlDetailsRevision.value++;
  } catch {
    // 读取失败时不显示旧连接的数据，也不泄露底层错误详情。
    records.value = [];
    failed.value = true;
  } finally {
    loading.value = false;
  }
}
onMounted(() => {
  void refresh();
  void loadLimit();
});
</script>

<template>
  <section class="panel sqlpad-history" :aria-label="historySource.title" :aria-busy="loading">
    <header>
      <div>
        <h3>{{ historySource.title }}</h3>
        <p class="history-note">
          {{
            source === 'mysql'
              ? '本机保存执行的实际 SQL 和返回的业务数据。'
              : '本机保存查询的实际 SQL 和返回的业务数据。'
          }}
        </p>
      </div>
      <button
        ref="refreshButton"
        class="button small status-refresh"
        type="button"
        :disabled="busy"
        @click="refresh"
      >
        刷新记录
      </button>
    </header>
    <div class="history-actions retention">
      <label
        >最多保留
        <input
          v-model.number="draft"
          type="number"
          min="1"
          max="10000"
          step="1"
          aria-label="历史保留上限"
          :aria-describedby="`${source}-limit-note`"
          :disabled="busy || limit === null"
        />
        条</label
      >
      <button
        type="button"
        class="button small primary"
        :disabled="busy || limit === null || !validLimit || draft === limit"
        @click="saveLimit"
      >
        保存上限
      </button>
      <button
        type="button"
        class="button small danger"
        :disabled="busy || !records.length"
        aria-haspopup="dialog"
        @click="requestClear"
      >
        清空记录
      </button>
    </div>
    <p :id="`${source}-limit-note`" class="history-note retention-note">
      可保留 1–10000 条，默认 100 条。降低上限并保存后会立即清理超出的最旧记录。
    </p>
    <p v-if="limitError" role="alert">
      读取保留上限失败。<button
        class="button small"
        type="button"
        :disabled="limitLoading"
        @click="loadLimit"
      >
        重试
      </button>
    </p>
    <p v-if="limit !== null && !validLimit" role="alert">请输入 1 到 10000 之间的整数。</p>
    <p v-if="actionError" role="alert">{{ actionError }}</p>
    <p v-if="failed" role="alert">读取执行记录失败，请刷新重试。</p>
    <p v-else-if="loading" role="status">正在读取执行记录…</p>
    <p v-else-if="!records.length" role="status">暂无执行记录。</p>
    <div v-for="record in records" :key="record.id" class="history-row">
      <SqlpadExecutionDetails :key="mysqlDetailsRevision" :record="record" :source="source" />
      <div class="history-actions">
        <button
          v-if="source === 'sqlpad'"
          class="button small primary"
          type="button"
          :disabled="record.canRerun !== true || busy"
          :aria-describedby="record.canRerun !== true ? `rerun-reason-${record.id}` : undefined"
          @click="rerun(record)"
        >
          {{ rerunningId === record.id ? '重新执行中…' : '重新执行' }}
        </button>
        <button
          class="button small danger"
          type="button"
          :disabled="busy"
          @click="requestDelete(record.id, $event)"
        >
          删除
        </button>
      </div>
      <small
        v-if="source === 'sqlpad' && record.canRerun !== true"
        :id="`rerun-reason-${record.id}`"
        >此记录缺少安全重新执行所需的信息。</small
      >
    </div>
    <ExecutionDeleteDialog
      ref="deleteDialog"
      :confirm="confirmRemoval"
      :fallback="refreshButton"
      @cancel="pending = null"
    />
    <ExecutionDeleteDialog
      ref="clearDialog"
      title="确认清空记录"
      description="清空全部执行记录后无法恢复。"
      confirm-label="确认清空"
      :confirm="confirmRemoval"
      :fallback="refreshButton"
      @cancel="pending = null"
    />
  </section>
</template>

<style scoped>
.sqlpad-history header {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 12px;
}
.history-note,
.history-row small {
  color: var(--muted);
  font-size: 12px;
}
.sqlpad-history header h3 {
  margin: 0;
}
.history-note {
  margin: 4px 0 0;
}
.sqlpad-history button {
  white-space: nowrap;
}
.history-row {
  display: grid;
  grid-template-columns: minmax(0, 1fr) auto;
  align-items: start;
  gap: 6px 12px;
  padding: 12px 0;
  border-top: 1px solid var(--line);
}
.history-row small {
  grid-column: 1 / -1;
}
.history-actions {
  display: flex;
  gap: 8px;
  align-items: center;
  flex-wrap: wrap;
}
.retention {
  margin-top: 12px;
}
.retention label {
  display: inline-flex;
  flex-direction: row;
  white-space: nowrap;
  align-items: center;
  gap: 6px;
}
.retention input {
  width: 6em;
  height: var(--control-height-small);
  padding-block: 0;
}
.retention-note {
  margin-bottom: 12px;
}
</style>
