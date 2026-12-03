<script setup lang="ts">
import { ref } from 'vue';
import { api } from '../api';
import type { ScmHistoryKind, ScmHistoryRecord, ScmHistoryDetail } from '../types';

const props = defineProps<{ kind: ScmHistoryKind; record: ScmHistoryRecord }>();
const detail = ref<ScmHistoryDetail | null>(null);
const loading = ref(false);
const failed = ref(false);

// 每行独立缓存详情。父组件刷新列表时卸载旧行，迟到的响应只会更新旧实例。
async function loadDetail() {
  if (loading.value || detail.value) return;
  loading.value = true;
  failed.value = false;
  try {
    detail.value = await api.scmExecutionDetail(props.kind, props.record.id);
  } catch {
    failed.value = true;
  } finally {
    loading.value = false;
  }
}
function toggle(event: Event) {
  if ((event.currentTarget as HTMLDetailsElement).open) void loadDetail();
}
const OPERATIONS = {
  search: '搜索日志',
  scan: '扫描日志',
  create: '创建项目',
  update: '更新项目',
  removeModule: '解除模块关联',
};
const FIELD_LABELS: Record<string, string> = {
  name: '名称',
  details: '说明',
  branchSuffix: '分支后缀',
  projectType: '项目类型',
  user: '主负责人',
  authors: '负责人',
  modules: '关联模块',
  addModuleIds: '新增关联模块',
  removeModuleIds: '解除关联模块',
};
const STATUSES = { success: '成功', failure: '失败', partial: '部分成功', unknown: '结果未知' };
const SOURCES = { mcp: 'MCP', desktop: '桌面端' };
const SCOPES = { single: '指定实例', first: '首个实例', all: '全部实例' };

// 只呈现约定的摘要字段，不展开底层响应或错误详情。
function details(s: ScmHistoryDetail) {
  const parts: string[] = [];
  const count = (label: string, value?: number) => {
    if (value != null) parts.push(`${label} ${value}`);
  };
  if (props.kind === 'log') {
    if (s.status !== 'failure') count('累计匹配', s.totalMatches);
    count('目标', s.targetCount);
    count('成功', s.successCount);
    count('失败', s.failureCount);
    if (s.logId) parts.push(`${s.logId} · ${s.archiveHour ?? '当前文件'}`);
    if (s.scope) parts.push(SCOPES[s.scope]);
    if (s.operation === 'scan' && s.status === 'partial') parts.push('匹配数仅统计成功实例');
    if (s.truncated) parts.push('查询结果已截断');
  } else {
    // 旧记录仅保存提交字段，只有成功更新的空差异列表能确认无变更。
    if (s.operation === 'update' && s.status === 'success' && s.changes) {
      if (!s.changes.length) parts.push('未发生变更');
    } else {
      const fields = s.submittedFields?.map((key) => FIELD_LABELS[key]).filter(Boolean);
      if (fields?.length) parts.push(`提交字段 ${fields.join('、')}`);
      count('模块数', s.moduleCount);
      count('请求新增', s.addModuleCount);
      count('请求解除关联', s.removeModuleCount);
    }
    count('已移除', s.removedCount);
    if (s.operation === 'removeModule' && s.moduleName?.trim()) {
      parts.push(`模块 ${s.moduleName}`);
    } else if (s.moduleId) {
      parts.push(`模块 ID ${s.moduleId}`);
    }
  }
  if (
    props.kind === 'project' &&
    !parts.length &&
    !(s.operation === 'update' && s.status !== 'failure' && s.changes?.length)
  ) {
    parts.push('此记录未保存更多详情。');
  }
  return parts;
}
</script>
<template>
  <details @toggle="toggle">
    <summary class="record-meta">
      <strong>{{ OPERATIONS[record.summary.operation] }}</strong>
      <span class="status" :data-status="record.summary.status">{{
        STATUSES[record.summary.status]
      }}</span>
      <span>{{ SOURCES[record.summary.source] }}</span>
      <span v-if="record.summary.projectId">项目 ID {{ record.summary.projectId }}</span>
      <span v-if="record.summary.projectName?.trim()"
        >项目名称 {{ record.summary.projectName }}</span
      >
      <template v-if="kind === 'log'">
        <span v-if="record.summary.keyword" class="summary-keyword" :title="record.summary.keyword">
          关键词 {{ record.summary.keyword }}
        </span>
        <span v-if="record.summary.moduleId">模块 ID {{ record.summary.moduleId }}</span>
        <span v-if="record.summary.moduleName?.trim()"
          >模块名称 {{ record.summary.moduleName }}</span
        >
      </template>
      <time :datetime="new Date(record.timestamp).toISOString()">{{
        new Date(record.timestamp).toLocaleString('zh-CN', { hour12: false })
      }}</time>
    </summary>
    <p v-if="loading" role="status">正在读取详情…</p>
    <p v-else-if="failed" role="alert">
      读取详情失败。<button type="button" class="button small" @click="loadDetail">重试</button>
    </p>
    <template v-else-if="detail">
      <section v-if="kind === 'log'" class="log-sample" aria-label="查询关键词与日志样本">
        <p v-if="detail.keyword ?? record.summary.keyword" class="detail-keyword">
          关键词 {{ detail.keyword ?? record.summary.keyword }}
        </p>
        <p>
          <span v-if="detail.returnedLines != null">查询返回 {{ detail.returnedLines }} 行 · </span
          >本机已保存 {{ detail.logLines?.length ?? 0 }} 行
        </p>
        <p v-if="detail.historyTruncated">本机日志样本已截断，仅展示保存的内容。</p>
        <pre v-if="detail.logLines?.length">{{ detail.logLines.join('\n') }}</pre>
        <p v-else-if="detail.status === 'failure'">查询失败，未保存日志正文。</p>
        <p v-else-if="detail.countOnly">本次只查询匹配数，未请求日志正文。</p>
        <p v-else-if="detail.logLines && detail.totalMatches === 0">
          本次成功查询的实例中没有匹配行。
        </p>
        <p v-else>此记录未保存日志正文。仅计数的查询和旧记录可能只有统计信息。</p>
      </section>
      <p
        v-if="
          detail.operation === 'update' &&
          (detail.status === 'partial' || detail.status === 'unknown') &&
          detail.changes?.length
        "
        class="confirmed-note"
      >
        已确认的变更，其余以 SCM 为准
      </p>
      <dl
        v-if="
          detail.operation === 'update' && detail.status !== 'failure' && detail.changes?.length
        "
        class="record-changes"
      >
        <div v-for="(change, index) in detail.changes" :key="index">
          <dt>{{ FIELD_LABELS[change.field] ?? change.field }}</dt>
          <dd>
            <span>变更前</span><span>{{ change.before.trim() ? change.before : '（空）' }}</span>
          </dd>
          <dd>
            <span>变更后</span><span>{{ change.after.trim() ? change.after : '（空）' }}</span>
          </dd>
        </div>
      </dl>
      <div class="record-details">
        <span v-for="part in details(detail)" :key="part">{{ part }}</span>
      </div>
      <details
        v-if="
          kind === 'log' &&
          (detail.targetIps?.length ||
            detail.failedTargetIps?.length ||
            detail.targetIds?.length ||
            detail.failedTargetIds?.length)
        "
        class="instance-list"
      >
        <summary>查看实例清单</summary>
        <p v-if="detail.targetIps?.length">实例 IP {{ detail.targetIps.join('、') }}</p>
        <p v-else-if="detail.targetIds?.length">
          实例 ID {{ detail.targetIds.join('、') }}（未记录 IP）
        </p>
        <p v-if="detail.failedTargetIps?.length">
          失败实例 IP {{ detail.failedTargetIps.join('、') }}
        </p>
        <p v-else-if="detail.failedTargetIds?.length">
          失败实例 ID {{ detail.failedTargetIds.join('、') }}（未记录 IP）
        </p>
      </details>
    </template>
  </details>
</template>
<style scoped>
details {
  min-width: 0;
}
.record-meta,
.record-details {
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  gap: 6px 12px;
  color: var(--muted);
  font-size: 12px;
}
.record-meta {
  cursor: pointer;
  padding: 6px 0;
}
.record-meta::-webkit-details-marker {
  display: none;
}
.record-meta::before {
  content: '';
  width: 6px;
  height: 6px;
  border: solid currentColor;
  border-width: 0 1.5px 1.5px 0;
  transform: rotate(-45deg);
}
details[open] > summary::before {
  transform: rotate(45deg);
}
.record-meta:focus-visible {
  outline: 2px solid var(--accent);
  outline-offset: 2px;
}
p {
  font-size: 12px;
}
strong {
  color: var(--ink);
  font-size: 14px;
}
time {
  margin-inline-start: auto;
  font-variant-numeric: tabular-nums;
}
.summary-keyword {
  max-width: min(32ch, 100%);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}
.log-sample p,
.instance-list p {
  margin: 6px 0;
}
.log-sample pre,
.detail-keyword {
  white-space: pre-wrap;
  overflow-wrap: anywhere;
}
.log-sample pre {
  max-height: 22rem;
  overflow: auto;
  margin: 6px 0;
  padding: 8px;
  background: var(--surface-subtle);
  font-size: 12px;
}
.instance-list {
  margin-top: 6px;
  font-size: 12px;
}
.instance-list summary {
  cursor: pointer;
}
.confirmed-note {
  margin-top: 8px;
}
.record-changes {
  display: grid;
  gap: 8px;
  margin: 8px 0 0;
  font-size: 12px;
}
.record-changes dt {
  font-weight: 600;
}
.record-changes dd {
  display: grid;
  grid-template-columns: auto minmax(0, 1fr);
  gap: 8px;
  margin: 2px 0 0;
  white-space: pre-wrap;
}
.record-changes dd span:first-child {
  color: var(--muted);
}
.record-details:not(:empty) {
  margin-top: 6px;
}
.status {
  padding: 2px 7px;
  border-radius: 4px;
  background: var(--surface-subtle);
}
.status[data-status='success'] {
  background: var(--success-soft);
  color: var(--success-text);
}
.status[data-status='partial'],
.status[data-status='failure'] {
  background: var(--danger-soft);
  color: var(--danger-text);
}
[role='alert'] {
  color: var(--danger-text);
}
</style>
