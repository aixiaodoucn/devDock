<script setup lang="ts">
import { computed, onMounted, ref } from 'vue';
import SourceLoginHeader from './SourceLoginHeader.vue';
import { api, desktop } from '../api';
import type { SqlpadStatus } from '../types';

const status = ref<SqlpadStatus | null>(null);
const baseUrl = ref('');
const email = ref('');
const password = ref('');
const remember = ref(false);
const rememberPassword = ref(false);
const pickerOpen = ref(false);
const search = ref('');
const matches = computed(() => {
  const term = search.value.trim().toLowerCase();
  return (
    status.value?.connections.filter(
      ({ id, name }) => id.toLowerCase().includes(term) || name.toLowerCase().includes(term),
    ) ?? []
  );
});
const allowedIds = ref<string[]>([]);
const defaultId = ref<string | null>(null);
const confirmed = ref(false);
const busy = ref(false);
const message = ref('');
const selected = computed(() =>
  status.value?.connections.find((item) => item.id === status.value?.selectedId),
);
// 旧版本仅返回默认连接；新版明确返回空数组时应保留空授权。
const savedIds = computed(
  () => status.value?.allowedIds ?? (selected.value ? [selected.value.id] : []),
);
const choices = computed(
  () => status.value?.connections.filter((item) => allowedIds.value.includes(item.id)) ?? [],
);
const selectionChanged = computed(
  () =>
    allowedIds.value.length !== savedIds.value.length ||
    allowedIds.value.some((id) => !savedIds.value.includes(id)),
);
const changed = computed(
  () => selectionChanged.value || defaultId.value !== (status.value?.selectedId ?? null),
);
const canSave = computed(
  () =>
    !busy.value &&
    changed.value &&
    confirmed.value &&
    (allowedIds.value.length === 0 ||
      (defaultId.value !== null && allowedIds.value.includes(defaultId.value))),
);
const canSetApproval = computed(
  () => !changed.value && !!selected.value && savedIds.value.includes(selected.value.id),
);

async function update(load: () => Promise<SqlpadStatus>, error: string) {
  if (!desktop || busy.value) return;
  busy.value = true;
  message.value = '';
  confirmed.value = false;
  try {
    const result = await load();
    pickerOpen.value = false;
    search.value = '';
    status.value = result;
    baseUrl.value = result.baseUrl || baseUrl.value;
    allowedIds.value = [...savedIds.value];
    defaultId.value = result.selectedId;
  } catch {
    // IPC 错误可能包含请求参数，只展示固定提示，并要求重新获取可信状态。
    status.value = null;
    allowedIds.value = [];
    defaultId.value = null;
    message.value = error;
  } finally {
    busy.value = false;
  }
}
function refresh() {
  return update(api.sqlpadStatus, '读取 SQLPad 状态失败，请重试。');
}
function login() {
  if (busy.value || !email.value.trim() || !password.value) return;
  let origin: string;
  try {
    const address = baseUrl.value.trim();
    if (!/^https:\/\/[^/?#@\\\s]+\/?$/i.test(address)) throw new Error();
    origin = new URL(address).origin;
  } catch {
    message.value = '请输入 HTTPS 根地址，仅包含主机和可选端口。';
    return;
  }
  // 命令发出后立即清空输入，即使请求失败也不保留登录凭据。
  void update(
    () =>
      api.sqlpadLogin(
        origin,
        email.value.trim(),
        password.value,
        remember.value,
        rememberPassword.value,
      ),
    '登录失败，请刷新状态后重新登录。',
  );
  email.value = '';
  password.value = '';
  remember.value = false;
  rememberPassword.value = false;
}
function changeAllowed(event: Event) {
  confirmed.value = false;
  const checkbox = event.target as HTMLInputElement;
  // 首次勾选可直接设为默认；移除默认库时由用户明确选择替代库。
  if (checkbox.checked && allowedIds.value.length === 1) {
    defaultId.value = checkbox.value;
  } else if (defaultId.value !== null && !allowedIds.value.includes(defaultId.value)) {
    defaultId.value = null;
  }
}
function chooseDefault(id: string) {
  if (busy.value || defaultId.value === id) return;
  if (!selectionChanged.value && savedIds.value.includes(id)) {
    // 仅切换已授权库的默认值，不能隐式保存任何授权变更。
    void update(() => api.sqlpadSetDefaultConnection(id), '切换默认库失败，请刷新状态后重试。');
    return;
  }
  defaultId.value = id;
  confirmed.value = false;
}
function saveConnections() {
  if (!status.value?.connected || !canSave.value) return;
  void update(
    () => api.sqlpadSetConnections(allowedIds.value, defaultId.value),
    '未能确认所选连接，会话可能已失效。请刷新状态。',
  );
}
function toggleApproval(event: Event) {
  const connection = selected.value;
  if (!connection || !canSetApproval.value) return;
  const enabled = (event.target as HTMLInputElement).checked;
  void update(
    () => api.sqlpadSetAutoApprove(connection.id, [...savedIds.value], enabled),
    '未能更新免审批设置，请刷新状态。',
  );
}
onMounted(refresh);
</script>

<template>
  <section v-if="desktop" class="source-login" aria-label="生产 SQLPad 数据库">
    <SourceLoginHeader
      title="SQLPad 登录"
      :connected="!!status?.connected"
      :state="status?.connected ? '已登录' : busy ? '检查中' : status ? '未登录' : '状态未知'"
      :disabled="busy"
      refresh-label="刷新 SQLPad 状态"
      @refresh="refresh"
      @logout="update(api.sqlpadLogout, '退出状态未知，请刷新状态。')"
    />
    <p class="hint">
      仅支持 MySQL / PostgreSQL
      只读连接。表结构与数据查询默认在主窗口逐次确认，结果将返回给发起请求的 AI 客户端。
    </p>
    <p v-if="message" role="alert" class="error">{{ message }}</p>
    <p v-if="status?.warning" role="status" class="hint">{{ status.warning }}</p>
    <p v-if="!status" role="status">{{ busy ? '正在确认 SQLPad 状态…' : 'SQLPad 状态未知' }}</p>
    <template v-else-if="status.connected">
      <div class="connection-summary">
        <dl>
          <div>
            <dt>SQLPad URL</dt>
            <dd>{{ status.baseUrl }}</dd>
          </div>
          <div>
            <dt>登录用户</dt>
            <dd>{{ status.username ?? '未知' }}</dd>
          </div>
          <div>
            <dt>默认库</dt>
            <dd>{{ selected?.name ?? '未选择' }}</dd>
          </div>
        </dl>
      </div>
      <p role="status" class="hint">
        {{
          status.passwordRemembered
            ? '已记住密码。会话失效时会自动重新登录；退出登录将清除已保存的密码。'
            : status.remembered
              ? '已记住登录。下次启动时会恢复选中的连接，免审批需重新开启。'
              : '仅本次会话。'
        }}
      </p>
      <div class="source-options">
        <div v-if="status.connections.length" class="source-option connection-picker-row">
          <button
            type="button"
            class="button small"
            :disabled="busy"
            :aria-expanded="pickerOpen"
            aria-controls="sqlpad-picker"
            @click="
              pickerOpen = !pickerOpen;
              search = '';
            "
          >
            {{ pickerOpen ? '收起连接列表' : '选择只读连接' }} · 已选 {{ allowedIds.length }} /
            {{ status.connections.length }}
          </button>
          <div class="selected-connections" role="group" aria-label="已选库，点击设为默认库">
            <button
              v-for="item in choices"
              :key="item.id"
              type="button"
              :value="item.id"
              :disabled="busy"
              :aria-pressed="item.id === defaultId"
              :title="`设为默认库：${item.name}（${item.id}）`"
              @click="chooseDefault(item.id)"
            >
              {{ item.name }}{{ item.id === defaultId ? '（默认）' : '' }}
            </button>
            <small v-if="choices.length && !defaultId">请点击标签选择默认库</small>
            <small v-if="!choices.length">尚未选择数据库</small>
            <small v-if="changed">尚未保存</small>
          </div>
          <fieldset v-if="pickerOpen" id="sqlpad-picker" :disabled="busy">
            <legend class="source-option-label">允许访问的只读连接</legend>
            <input
              v-model="search"
              type="search"
              aria-label="搜索数据库连接"
              placeholder="按库名或连接 ID 搜索"
            />
            <div class="sqlpad-choices">
              <label v-for="item in matches" :key="item.id" class="confirm">
                <input
                  v-model="allowedIds"
                  type="checkbox"
                  :value="item.id"
                  @change="changeAllowed"
                />
                {{ item.name }}（{{ item.driver }}）
              </label>
              <p v-if="!matches.length" class="hint">没有匹配的连接</p>
            </div>
          </fieldset>
        </div>
        <p v-else>当前账号没有可选连接。</p>
        <div v-if="changed" class="source-option">
          <span class="source-option-label">只读权限确认</span>
          <label class="confirm"
            ><input id="sqlpad-confirm" v-model="confirmed" type="checkbox" :disabled="busy" />{{
              allowedIds.length
                ? '我已确认所有勾选的连接在数据库端仅有只读权限。'
                : '我确认清空所有只读连接授权。'
            }}</label
          >
        </div>
        <div v-if="canSetApproval && selected" class="source-option">
          <label class="source-option-label" for="sqlpad-auto-approve">已选库免审批</label>
          <label class="confirm">
            <input
              type="checkbox"
              id="sqlpad-auto-approve"
              aria-label="已选库免审批"
              aria-describedby="sqlpad-approval-hint"
              :checked="status.autoApprove"
              :disabled="busy"
              @change="toggleApproval"
            />
            <span id="sqlpad-approval-hint">
              勾选后，本次会话查询已保存的
              {{ savedIds.length }}
              个只读库均不再逐次审批。更改已选库或默认库、退出登录后需重新勾选。
            </span>
          </label>
        </div>
      </div>
      <div v-if="status.connections.length" class="actions">
        <button class="button primary" type="button" :disabled="!canSave" @click="saveConnections">
          保存只读连接
        </button>
      </div>
    </template>
    <form v-else autocomplete="off" @submit.prevent="login">
      <fieldset :disabled="busy">
        <label
          >SQLPad HTTPS 根地址<input
            v-model="baseUrl"
            required
            type="url"
            placeholder="https://sqlpad.example.com"
            :disabled="busy"
        /></label>
        <label
          >邮箱<input v-model="email" type="email" autocomplete="off" required :disabled="busy"
        /></label>
        <label
          >密码<input
            v-model="password"
            type="password"
            autocomplete="off"
            required
            :disabled="busy"
        /></label>
        <label class="confirm"
          ><input
            v-model="remember"
            @change="!remember && (rememberPassword = false)"
            type="checkbox"
          />在此设备上记住登录（恢复选中的连接，免审批需重新开启）</label
        >
        <label class="confirm"
          ><input
            v-model="rememberPassword"
            type="checkbox"
            @change="rememberPassword && (remember = true)"
          />记住密码，会话失效时自动重新登录</label
        >
        <div class="actions">
          <button type="submit" class="button small primary" :disabled="busy">登录 SQLPad</button>
        </div>
      </fieldset>
    </form>
  </section>
</template>

<style scoped>
.source-login .connection-picker-row {
  grid-template-columns: auto minmax(0, 1fr);
}
.connection-picker-row > .button {
  padding-inline: 16px;
}

/* 搜索框和结果列表分行，避免沿用登录表单网格后被同一行的长列表撑高。 */
#sqlpad-picker {
  grid-column: 1 / -1;
  grid-template-columns: minmax(0, 1fr);
  align-items: start;
}
#sqlpad-picker input[type='search'] {
  box-sizing: border-box;
  height: var(--control-height-small);
  padding-block: 0;
}
.selected-connections {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 4px 6px;
}
.selected-connections button {
  padding: 2px 7px;
  background: var(--surface-subtle);
  border: 1px solid var(--line);
  border-radius: 6px;
  overflow-wrap: anywhere;
}
.selected-connections button[aria-pressed='true'] {
  color: var(--accent);
  border-color: var(--accent);
  background: var(--accent-soft);
}
.sqlpad-choices {
  max-height: 11rem;
  overflow-y: auto;
  overscroll-behavior: contain;
}
</style>
