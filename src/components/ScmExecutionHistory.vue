<script lang="ts">
import type { ScmHistoryKind } from '../types';

// 切走再返回时，先等该页签上一次写入完成，再读取列表和上限。
const pendingWrites = new Map<ScmHistoryKind, Promise<unknown>>();
</script>
<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted, ref } from 'vue';
import { api } from '../api';
import ExecutionDeleteDialog from './ExecutionDeleteDialog.vue';
import ScmExecutionDetails from './ScmExecutionDetails.vue';
import type { ScmHistoryRecord } from '../types';

const props = defineProps<{ kind: ScmHistoryKind; label: string }>();
const records = ref<ScmHistoryRecord[]>([]);
const loading = ref(false);
const failed = ref(false);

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
const busy = computed(() => loading.value || saving.value);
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
    limit.value = draft.value = await api.scmHistoryLimit(props.kind);
  } catch {
    limitError.value = true;
  } finally {
    limitLoading.value = false;
  }
}

let mounted = true;
onBeforeUnmount(() => {
  mounted = false;
});

async function trackWrite<T>(write: Promise<T>) {
  const kind = props.kind;
  pendingWrites.set(kind, write);
  try {
    return await write;
  } finally {
    pendingWrites.delete(kind);
  }
}

async function saveLimit() {
  if (busy.value || limit.value === null || !validLimit.value || draft.value === limit.value)
    return;
  saving.value = true;
  pending.value = null;
  actionError.value = '';
  try {
    limit.value = draft.value = await trackWrite(
      api.scmSetHistoryLimit(props.kind, Number(draft.value)),
    );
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
    await trackWrite(
      action.kind === 'delete'
        ? api.scmDeleteExecution(props.kind, action.id)
        : api.scmClearHistory(props.kind),
    );
    await refresh();
  } catch {
    actionError.value =
      action.kind === 'delete' ? '删除执行记录失败，请重试。' : '清空执行记录失败，请重试。';
  } finally {
    pending.value = null;
    saving.value = false;
  }
}

async function refresh() {
  if (!mounted || loading.value) return;
  actionError.value = '';
  pending.value = null;
  loading.value = true;
  failed.value = false;
  try {
    records.value = await api.scmExecutionHistory(props.kind);
  } catch {
    // 读取失败时不显示旧记录，也不泄露底层错误详情。
    records.value = [];
    failed.value = true;
  } finally {
    loading.value = false;
  }
}
onMounted(async () => {
  const write = pendingWrites.get(props.kind);
  if (write) {
    loading.value = true;
    await Promise.allSettled([write]);
    if (!mounted) return;
    loading.value = false;
  }
  void refresh();
  void loadLimit();
});
</script>

<template>
  <section class="panel scm-history" :aria-label="label" :aria-busy="loading">
    <header>
      <div>
        <h3>{{ label }}</h3>
        <p class="history-note">
          {{
            kind === 'log'
              ? '关键词和日志样本保存在本机，可能含有业务数据。'
              : '本机记录的项目操作、提交字段与变更结果。'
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
          :aria-describedby="`scm-${kind}-limit-note`"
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
    <p :id="`scm-${kind}-limit-note`" class="history-note">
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
    <p v-if="failed" role="alert">读取记录失败，请刷新重试。</p>
    <p v-else-if="loading" role="status">正在读取执行记录…</p>
    <p v-else-if="!records.length" role="status">暂无 {{ label }}记录。</p>
    <ol v-else>
      <li v-for="record in records" :key="record.id" class="history-row">
        <ScmExecutionDetails :kind="kind" :record="record" />
        <button
          class="button small danger"
          type="button"
          :disabled="busy"
          @click="requestDelete(record.id, $event)"
        >
          删除
        </button>
      </li>
    </ol>
    <ExecutionDeleteDialog
      ref="deleteDialog"
      :confirm="confirmRemoval"
      :fallback="refreshButton"
      @cancel="pending = null"
    />
    <ExecutionDeleteDialog
      ref="clearDialog"
      title="确认清空记录"
      :description="`清空全部${label}记录后无法恢复。`"
      confirm-label="确认清空"
      :confirm="confirmRemoval"
      :fallback="refreshButton"
      @cancel="pending = null"
    />
  </section>
</template>
<style scoped>
.scm-history header {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 12px;
}
.history-note {
  color: var(--muted);
  font-size: 12px;
}
.scm-history header h3 {
  margin: 0;
}
.history-note {
  margin: 4px 0 12px;
}
.scm-history button {
  white-space: nowrap;
}
.history-row {
  display: grid;
  grid-template-columns: minmax(0, 1fr) auto;
  align-items: start;
  gap: 6px 12px;
  padding: 12px 0;
  border-top: 1px solid var(--line);
  overflow-wrap: anywhere;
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
ol {
  margin: 0;
  padding: 0;
  list-style: none;
}
[role='alert'] {
  color: var(--danger-text);
}
</style>
