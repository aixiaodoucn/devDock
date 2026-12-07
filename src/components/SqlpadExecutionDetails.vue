<script setup lang="ts">
import { computed, ref, shallowRef } from 'vue';
import { api } from '../api';
import type { SqlpadExecutionDetail, SqlpadExecutionSummary } from '../types';

const props = defineProps<{ record: SqlpadExecutionSummary; source: 'sqlpad' | 'mysql' }>();
const detail = shallowRef<SqlpadExecutionDetail>();
const loading = ref(false);
const failed = ref(false);

const mysqlResult = computed(() => {
  const result = detail.value?.result;
  if (props.source !== 'mysql' || !result || typeof result !== 'object') return;
  if ('affectedRows' in result && typeof result.affectedRows === 'number') {
    return {
      kind: 'write' as const,
      affectedRows: result.affectedRows,
      lastInsertId:
        'lastInsertId' in result && typeof result.lastInsertId === 'string'
          ? result.lastInsertId
          : undefined,
    };
  }
  if (!('columns' in result) || !('rows' in result)) return;
  const { columns, rows } = result;
  if (
    !Array.isArray(columns) ||
    !columns.length ||
    !columns.every((column) => typeof column?.name === 'string') ||
    !Array.isArray(rows) ||
    !rows.every((row) => Array.isArray(row) && row.length === columns.length)
  )
    return;
  return {
    kind: 'table' as const,
    columns: columns as { name: string; type?: string }[],
    rows: rows as unknown[][],
    truncated: 'truncated' in result && result.truncated === true,
  };
});

function formatCell(value: unknown) {
  if (value === null) return 'NULL';
  return typeof value === 'string' ? value : JSON.stringify(value);
}

async function loadDetail() {
  if (loading.value || detail.value) return;
  loading.value = true;
  failed.value = false;
  try {
    const request = props.source === 'mysql' ? api.mysqlExecutionDetail : api.sqlpadExecutionDetail;
    detail.value = await request(props.record.id);
  } catch {
    failed.value = true;
  } finally {
    loading.value = false;
  }
}
function onToggle(event: Event) {
  if ((event.currentTarget as HTMLDetailsElement).open) void loadDetail();
}
</script>

<template>
  <details @toggle="onToggle">
    <summary>
      <strong>{{ record.connection }}</strong>
      <span class="record-status" :class="{ returned: record.hasResult }">{{
        record.hasResult ? '已返回结果' : '未取得结果'
      }}</span>
      <code>{{ record.tool }}</code>
      <time :datetime="new Date(record.startedAt).toISOString()">{{
        new Date(record.startedAt).toLocaleString('zh-CN', { hour12: false })
      }}</time>
    </summary>
    <p v-if="loading" role="status">正在读取详情…</p>
    <div v-else-if="failed" role="alert">
      读取详情失败。<button type="button" class="button small" @click="loadDetail">重试</button>
    </div>
    <div v-else-if="detail" class="record-body">
      <h4>{{ source === 'mysql' && record.tool !== 'mysql_execute' ? '操作说明' : '执行 SQL' }}</h4>
      <pre><code>{{ detail.sql }}</code></pre>
      <template v-if="detail.error !== null"
        ><h4>错误信息</h4>
        <pre>{{ detail.error }}</pre>
      </template>
      <template v-else-if="mysqlResult?.kind === 'write'">
        <h4>写入结果</h4>
        <div class="write-result">
          <span>影响行数：{{ mysqlResult.affectedRows }}</span>
          <span v-if="mysqlResult.lastInsertId && mysqlResult.lastInsertId !== '0'">
            最后插入 ID：{{ mysqlResult.lastInsertId }}
          </span>
        </div>
      </template>
      <template v-else-if="mysqlResult?.kind === 'table'">
        <h4>查询结果</h4>
        <div class="result-table" role="region" aria-label="查询结果表" tabindex="0">
          <table>
            <thead>
              <tr>
                <th
                  v-for="(column, index) in mysqlResult.columns"
                  :key="index"
                  :title="column.type"
                  scope="col"
                >
                  {{ column.name }}
                </th>
              </tr>
            </thead>
            <tbody>
              <!-- 列名可能重复；MySQL 数据行按列位置返回。 -->
              <tr v-for="(row, rowIndex) in mysqlResult.rows" :key="rowIndex">
                <td v-for="(value, columnIndex) in row" :key="columnIndex">
                  {{ formatCell(value) }}
                </td>
              </tr>
            </tbody>
          </table>
        </div>
        <p v-if="!mysqlResult.rows.length">没有返回数据行。</p>
        <p v-if="mysqlResult.truncated">结果已截断，仅显示已保存的数据行。</p>
      </template>
      <template v-else
        ><h4>查询结果</h4>
        <pre>{{
          detail.result === null
            ? '无结果'
            : typeof detail.result === 'string'
              ? detail.result
              : JSON.stringify(detail.result, null, 2)
        }}</pre>
      </template>
    </div>
  </details>
</template>

<style scoped>
details {
  min-width: 0;
}
summary {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 6px 12px;
  padding: 6px 0;
  color: var(--muted);
  font-size: 12px;
  cursor: pointer;
  overflow-wrap: anywhere;
  list-style: none;
}
summary::-webkit-details-marker {
  display: none;
}
summary::before {
  content: '';
  width: 6px;
  height: 6px;
  border: solid var(--muted);
  border-width: 0 1.5px 1.5px 0;
  transform: rotate(-45deg);
}
details[open] summary::before {
  transform: rotate(45deg);
}
summary strong {
  color: var(--ink);
  font-size: 14px;
}
time {
  margin-inline-start: auto;
  font-variant-numeric: tabular-nums;
}
.record-status {
  font-size: 12px;
  border-radius: 4px;
  padding: 2px 6px;
  background: var(--surface-subtle);
  color: var(--text-secondary);
}
.record-status.returned {
  background: var(--success-soft);
  color: var(--success-text);
}
.record-body {
  margin-top: 12px;
}
.record-body h4 {
  margin: 12px 0 5px;
  font-size: 12px;
  color: var(--text-secondary);
}
.result-table {
  max-height: 24rem;
  overflow: auto;
  border: 1px solid var(--line);
  border-radius: 6px;
}
.result-table table {
  width: 100%;
  border-collapse: collapse;
  font-size: 12px;
}
.result-table th,
.result-table td {
  padding: 6px 10px;
  border-bottom: 1px solid var(--line);
  text-align: start;
  white-space: pre-wrap;
  overflow-wrap: anywhere;
}
.result-table th {
  position: sticky;
  top: 0;
  background: var(--surface-subtle);
}
.write-result {
  display: flex;
  flex-wrap: wrap;
  gap: 6px 12px;
  padding: 10px 12px;
  border: 1px solid var(--line);
  border-radius: 6px;
  background: var(--surface-subtle);
  font-variant-numeric: tabular-nums;
}
pre {
  margin: 0;
  padding: 10px 12px;
  border: 1px solid var(--line);
  border-radius: 6px;
  background: var(--surface-subtle);
  max-height: 24rem;
  overflow: auto;
  white-space: pre-wrap;
  overflow-wrap: anywhere;
}
</style>
