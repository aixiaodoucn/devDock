<script setup lang="ts">
import { computed, onMounted, ref, watch } from 'vue';
import { api, desktop } from '../api';
import type {
  MysqlDirectConnection,
  MysqlDirectInput,
  MysqlDirectStatus,
  MysqlDirectTlsMode,
} from '../types';
import SourceLoginHeader from './SourceLoginHeader.vue';

const TLS_MODES: { value: MysqlDirectTlsMode; label: string }[] = [
  { value: 'verifyIdentity', label: '严格校验' },
  { value: 'required', label: '仅加密' },
  { value: 'disabled', label: '禁用 TLS' },
];
const CONNECTION_TEST_ERRORS = new Set([
  'MySQL 服务器不支持 TLS',
  'MySQL TLS 握手失败，请检查服务器 TLS 配置、证书和主机名',
  'MySQL 认证失败，请检查用户名和密码',
  'MySQL 数据库不存在，请检查数据库名称',
  'MySQL 连接失败，请检查服务器地址、端口和网络',
  'MySQL 连接超时',
]);

const DATABASE_BATCH_SIZE = 100;
const status = ref<MysqlDirectStatus>();
const draft = ref<MysqlDirectInput>();
const original = ref<MysqlDirectConnection>();
const discoveredDatabases = ref<string[]>();
const databaseSearch = ref('');
const databaseChoices = ref<HTMLElement>();
const databaseLimit = ref(DATABASE_BATCH_SIZE);
const useEmptyPassword = ref(false);
const deleting = ref<string>();
const busy = ref(false);
const error = ref('');
const notice = ref('');
const availableCount = computed(
  () => status.value?.connections.filter((item) => item.enabled && item.sessionReady).length ?? 0,
);
const statusLabel = computed(() => {
  if (status.value) return `${availableCount.value} / ${status.value.connections.length} 可用`;
  return busy.value ? '读取中' : '状态未知';
});
const endpointChanged = computed(() => {
  const saved = original.value;
  const input = draft.value;
  return (
    saved &&
    input &&
    (input.host !== saved.host || input.port !== saved.port || input.username !== saved.username)
  );
});
const canReuseSession = computed(
  () =>
    !!draft.value?.rememberPassword &&
    !!original.value?.sessionReady &&
    !endpointChanged.value &&
    draft.value?.tlsMode === (original.value.tlsMode ?? 'verifyIdentity'),
);
const hasCredential = computed(
  () => canReuseSession.value || !!draft.value?.password || useEmptyPassword.value,
);
const connectionSettings = computed(() => {
  if (!draft.value) return;
  const { host, port, username, password, tlsMode } = draft.value;
  return { host, port, username, password, tlsMode, useEmptyPassword: useEmptyPassword.value };
});
const savedDatabases = computed(() =>
  original.value && !endpointChanged.value ? profileDatabases(original.value) : [],
);
const databaseOptions = computed(() => [
  ...new Set([...savedDatabases.value, ...(discoveredDatabases.value ?? [])]),
]);
const databaseMatches = computed(() => {
  const search = databaseSearch.value.trim().toLowerCase();
  return search
    ? databaseOptions.value.filter((database) => database.toLowerCase().includes(search))
    : databaseOptions.value;
});
// 搜索覆盖全部候选，仅分批渲染；选择独立保存在草稿里。
const visibleDatabases = computed(() => databaseMatches.value.slice(0, databaseLimit.value));
watch([databaseSearch, databaseOptions], () => {
  databaseLimit.value = DATABASE_BATCH_SIZE;
  if (databaseChoices.value) databaseChoices.value.scrollTop = 0;
});
watch(
  connectionSettings,
  (settings, previous) => {
    discoveredDatabases.value = undefined;
    if (!draft.value || !settings || !previous) return;
    const changedEndpoint =
      settings.host !== previous.host ||
      settings.port !== previous.port ||
      settings.username !== previous.username;
    // 已保存的库只属于原端点。发现的库须用当前连接参数重新测试。
    draft.value.databases = changedEndpoint
      ? [...savedDatabases.value]
      : draft.value.databases.filter((database) => savedDatabases.value.includes(database));
  },
  { flush: 'sync' },
);
const validConfig = computed(() => {
  const input = draft.value;
  if (!input?.name || !input.host || !input.username) return false;
  return Number.isInteger(input.port) && input.port >= 1 && input.port <= 65535;
});
const canTest = computed(() => validConfig.value && hasCredential.value);
const canSave = computed(() => validConfig.value && !!draft.value?.databases.length);
const tlsWarningId = computed(() => {
  if (draft.value?.tlsMode === 'disabled') return 'mysql-direct-tls-plaintext';
  if (draft.value?.tlsMode === 'required') return 'mysql-direct-tls-identity';
});

function profileDatabases(item: MysqlDirectConnection) {
  return item.databases ?? (item.database ? [item.database] : []);
}
function databaseSummary(item: MysqlDirectConnection) {
  const databases = profileDatabases(item);
  const names = databases.slice(0, 3).join('、');
  return databases.length > 3 ? `${names} 等 ${databases.length} 个库` : names;
}
function clearFeedback() {
  error.value = '';
  notice.value = '';
}
function closeEditor() {
  draft.value = undefined;
  original.value = undefined;
  useEmptyPassword.value = false;
  databaseSearch.value = '';
  clearFeedback();
}
function edit(item?: MysqlDirectConnection) {
  clearFeedback();
  original.value = item;
  draft.value = item
    ? {
        id: item.id,
        name: item.name,
        host: item.host,
        port: item.port,
        databases: [...profileDatabases(item)],
        username: item.username,
        enabled: item.enabled,
        rememberPassword: item.passwordRemembered === true,
        // 兼容未记录 TLS 模式的旧连接状态。
        tlsMode: item.tlsMode ?? 'verifyIdentity',
      }
    : {
        name: '',
        host: '',
        port: 3306,
        databases: [],
        username: '',
        enabled: false,
        rememberPassword: true,
        tlsMode: 'verifyIdentity',
      };
}
async function run(operation: () => Promise<void>, fallback: string, showTestError = false) {
  if (!desktop || busy.value) return;
  busy.value = true;
  clearFeedback();
  try {
    await operation();
  } catch (reason) {
    // 驱动错误可能包含连接参数。只显示后端明确约定的错误分类。
    error.value =
      showTestError && typeof reason === 'string' && CONNECTION_TEST_ERRORS.has(reason)
        ? reason
        : fallback;
  } finally {
    busy.value = false;
  }
}
function refresh() {
  return run(async () => {
    status.value = undefined;
    deleting.value = undefined;
    status.value = await api.mysqlDirectStatus();
  }, '读取 MySQL 连接失败，请刷新重试。');
}
function apply(testOnly: boolean) {
  const input = draft.value;
  if (!input || !(testOnly ? canTest.value : canSave.value)) return;
  const { password, ...config } = input;
  const connection: MysqlDirectInput = {
    ...config,
    databases: [...input.databases],
    rememberPassword: input.rememberPassword === true,
  };
  const settings = connectionSettings.value;
  // 仅测试或记住密码时发送凭据；空字符串只用于显式选择空密码。
  if (testOnly || connection.rememberPassword) {
    if (useEmptyPassword.value) connection.password = '';
    else if (password) connection.password = password;
  }
  if (testOnly) {
    return run(
      async () => {
        const result = await api.mysqlDirectTest(connection);
        if (connectionSettings.value !== settings) return;
        discoveredDatabases.value = result.databases;
        input.databases = input.databases.filter((database) =>
          databaseOptions.value.includes(database),
        );
        notice.value = result.databases.length
          ? '测试连接成功。草稿仍待保存。'
          : '测试连接成功。当前账号未发现可选数据库。';
      },
      '连接测试失败，请核对地址、凭据、数据库和 TLS 配置。',
      true,
    );
  }
  return run(async () => {
    const previousIds = status.value?.connections.map(({ id }) => id) ?? [];
    const result = await api.mysqlDirectSave(connection);
    // 新增连接由后端分配 ID；以回读状态为准，不把勾选视为保存成功。
    const saved = result.connections.find(({ id }) =>
      connection.id ? id === connection.id : !previousIds.includes(id),
    );
    status.value = result;
    closeEditor();
    notice.value =
      connection.rememberPassword && saved?.passwordRemembered !== true
        ? '已保存连接配置，但未确认密码已保存到此设备。重启后可能需重新输入密码。'
        : '已保存连接。';
  }, '保存失败，请核对连接配置和本机文件权限后重试。');
}
function confirmRemove(id: string) {
  if (deleting.value !== id) return;
  return run(async () => {
    status.value = await api.mysqlDirectRemove(id);
    deleting.value = undefined;
    notice.value = '已删除连接。';
  }, '删除失败，请刷新后核对连接状态。');
}
onMounted(refresh);
</script>

<template>
  <section v-if="desktop" class="source-login" aria-label="MySQL 直连">
    <SourceLoginHeader
      title="MySQL 直连"
      environment="直接读写"
      :connected="availableCount > 0"
      :state="statusLabel"
      :disabled="busy || !!draft"
      hide-logout
      refresh-label="刷新 MySQL 直连状态"
      @refresh="refresh"
    >
      <template #after-refresh>
        <button
          v-if="status && !draft"
          type="button"
          class="button small primary"
          :disabled="busy || !!deleting"
          @click="edit()"
        >
          新增连接
        </button>
      </template>
    </SourceLoginHeader>
    <p class="hint">
      启用且凭据可用的连接允许 MCP 客户端以此账号的权限直接读写 MySQL。SQLPad 的只读审批仅适用于
      SQLPad 连接。请使用仅具备所需权限的账号。
    </p>
    <template v-if="status">
      <div v-if="status.connections.length" class="source-options">
        <div v-for="item in status.connections" :key="item.id" class="mysql-row">
          <div>
            <strong>{{ item.name }}</strong>
            <small>{{ item.enabled ? '已启用' : '未启用' }}</small>
            <small v-if="item.passwordRemembered">已在此设备记住密码</small>
            <small v-if="!item.sessionReady">需重新输入密码</small>
            <small v-if="item.tlsMode === 'disabled'" class="plaintext-label">TLS 已禁用</small>
            <p>
              {{ item.username }}@{{ item.host }}:{{ item.port }} /
              {{ databaseSummary(item) }}
            </p>
          </div>
          <div v-if="deleting === item.id" class="row-actions">
            <span>删除此连接？</span>
            <button
              type="button"
              class="button small danger"
              :disabled="busy"
              @click="confirmRemove(item.id)"
            >
              确认删除
            </button>
            <button
              type="button"
              class="button small"
              :disabled="busy"
              @click="
                deleting = undefined;
                clearFeedback();
              "
            >
              取消
            </button>
          </div>
          <div v-else class="row-actions">
            <button
              type="button"
              class="button small"
              :disabled="busy || !!draft || !!deleting"
              @click="edit(item)"
            >
              编辑
            </button>
            <button
              type="button"
              class="button small danger"
              :disabled="busy || !!draft || !!deleting"
              @click="
                clearFeedback();
                deleting = item.id;
              "
            >
              删除
            </button>
          </div>
        </div>
      </div>
      <p v-else class="hint">尚未配置 MySQL 直连。</p>
      <form
        v-if="draft"
        class="connection-editor"
        @submit.prevent="apply(false)"
        @input="clearFeedback"
      >
        <fieldset class="editor-fields" :disabled="busy">
          <legend class="source-option-label">{{ draft.id ? '编辑连接' : '新增连接' }}</legend>
          <label>连接名称<input v-model.trim="draft.name" name="name" required /></label>
          <label class="editor-host"
            >主机<input v-model.trim="draft.host" name="host" required
          /></label>
          <label class="editor-port">
            端口<input
              v-model.number="draft.port"
              name="port"
              type="number"
              min="1"
              max="65535"
              required
            />
          </label>
          <label>用户名<input v-model.trim="draft.username" name="username" required /></label>
          <label class="editor-password">
            密码<input
              v-model="draft.password"
              name="password"
              type="password"
              autocomplete="new-password"
              :disabled="useEmptyPassword"
              :placeholder="
                canReuseSession
                  ? original?.hasPassword
                    ? '留空沿用当前会话密码'
                    : '留空沿用当前空密码'
                  : '请输入密码'
              "
            />
          </label>
          <label class="confirm editor-empty-password">
            <input
              v-model="useEmptyPassword"
              name="useEmptyPassword"
              type="checkbox"
              @change="draft.password = undefined"
            />
            使用空密码
          </label>
          <label class="confirm editor-remember-password">
            <input v-model="draft.rememberPassword" name="rememberPassword" type="checkbox" />
            在此设备记住密码
          </label>
          <p class="hint credential-hint">
            不勾选时，测试仍可使用当次输入；保存只保留配置，并清除当前连接已保存的密码。
            <template v-if="!hasCredential">须输入密码或勾选“使用空密码”才能测试。</template>
          </p>
          <div
            class="tls-options"
            role="radiogroup"
            aria-labelledby="mysql-direct-tls-label"
            :aria-describedby="tlsWarningId"
          >
            <span id="mysql-direct-tls-label">TLS 模式</span>
            <label v-for="mode in TLS_MODES" :key="mode.value" class="confirm">
              <input v-model="draft.tlsMode" type="radio" name="tlsMode" :value="mode.value" />
              {{ mode.label }}
            </label>
            <p v-if="draft.tlsMode === 'verifyIdentity'" class="hint">
              要求 TLS 并验证服务端证书和主机名。握手或校验失败时终止连接。
            </p>
            <p v-else-if="draft.tlsMode === 'required'" id="mysql-direct-tls-identity" class="hint">
              TLS 加密但跳过证书和主机名验证，存在中间人攻击风险。
            </p>
            <p v-else id="mysql-direct-tls-plaintext" class="plaintext-warning" role="status">
              <strong>明文传输风险。</strong>此连接的认证数据、SQL
              和查询结果可能被窃听或篡改，公网也会使用明文连接。
            </p>
          </div>
          <div class="database-options" role="group" aria-labelledby="mysql-direct-databases-label">
            <div class="database-toolbar">
              <span id="mysql-direct-databases-label" class="source-option-label">数据库</span>
              <p v-if="databaseOptions.length" class="hint" aria-live="polite">
                已选 {{ draft.databases.length }} / {{ databaseOptions.length }}
              </p>
              <input
                v-if="databaseOptions.length"
                v-model="databaseSearch"
                name="databaseSearch"
                type="search"
                aria-label="搜索数据库"
                placeholder="按库名搜索"
              />
            </div>
            <p v-if="discoveredDatabases === undefined" class="hint">
              测试连接以获取数据库列表。至少勾选一库；勾选多个时需指定目标库。
            </p>
            <p v-else class="hint">至少勾选一库；勾选多个时需指定目标库。</p>
            <template v-if="databaseOptions.length">
              <div ref="databaseChoices" class="database-choices">
                <label v-for="database in visibleDatabases" :key="database" class="confirm">
                  <input
                    v-model="draft.databases"
                    type="checkbox"
                    name="databases"
                    :value="database"
                  />
                  {{ database }}
                </label>
                <p v-if="!databaseMatches.length" class="hint">没有匹配的数据库</p>
              </div>
              <div v-if="visibleDatabases.length < databaseMatches.length" class="actions">
                <button
                  type="button"
                  class="button small"
                  @click="databaseLimit += DATABASE_BATCH_SIZE"
                >
                  显示更多数据库
                </button>
                <small class="hint"
                  >已显示 {{ visibleDatabases.length }} / {{ databaseMatches.length }}</small
                >
              </div>
            </template>
          </div>
          <div class="editor-actions">
            <label class="confirm">
              <input v-model="draft.enabled" name="enabled" type="checkbox" />启用此连接，允许 MCP
              直接读写
            </label>
            <div class="actions">
              <button type="submit" class="button primary small" :disabled="!canSave">
                保存连接
              </button>
              <button type="button" class="button small" :disabled="!canTest" @click="apply(true)">
                测试连接
              </button>
              <button type="button" class="button small" @click="closeEditor">取消</button>
            </div>
          </div>
        </fieldset>
      </form>
    </template>
    <p v-if="error" role="alert">{{ error }}</p>
    <p v-if="notice" role="status">{{ notice }}</p>
  </section>
</template>

<style scoped>
.mysql-row,
.row-actions {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 8px;
}
.mysql-row {
  justify-content: space-between;
  font-size: 13px;
  overflow-wrap: anywhere;
}
.mysql-row + .mysql-row {
  border-top: 1px solid var(--line);
  padding-top: 12px;
}
.mysql-row small {
  margin-inline-start: 6px;
  color: var(--muted);
}
.mysql-row .plaintext-label {
  color: var(--danger-text);
  font-weight: 650;
}
.editor-fields {
  grid-template-columns: minmax(8rem, 1fr) minmax(0, 2fr) 7.25rem;
  gap: 8px 10px;
}
.editor-fields > legend {
  margin-bottom: 6px;
}
.connection-editor input:not([type='checkbox']):not([type='radio']) {
  min-height: 32px;
  height: 32px;
  padding-block: 0;
}
.editor-fields > label {
  gap: 3px;
}
.editor-fields > .editor-empty-password {
  grid-column: auto;
  align-self: end;
  min-height: 32px;
}
.editor-fields > .editor-remember-password,
.database-options,
.credential-hint,
.tls-options,
.editor-actions {
  grid-column: 1 / -1;
}
.database-options {
  display: grid;
  gap: 5px;
  min-width: 0;
}
.database-toolbar,
.editor-actions {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 6px 10px;
}
.database-toolbar input[type='search'] {
  flex: 1 1 9rem;
  width: auto;
  max-width: 15rem;
  margin-inline-start: auto;
}
.editor-actions {
  justify-content: space-between;
}
.editor-actions > .actions {
  margin-inline-start: auto;
}
.database-choices {
  display: grid;
  grid-template-columns: repeat(auto-fit, minmax(min(10rem, 100%), 1fr));
  align-content: start;
  gap: 3px 8px;
  max-height: 8rem;
  overflow-y: auto;
  overscroll-behavior: contain;
  padding: 5px 8px;
  border: 1px solid var(--line);
  border-radius: 6px;
}
.database-choices > .confirm {
  grid-column: auto;
}
.tls-options {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 5px 12px;
}
.tls-options input[type='radio'] {
  width: 15px;
}
.tls-options p {
  flex-basis: 100%;
}
.database-options label {
  overflow-wrap: anywhere;
}
.tls-options .plaintext-warning {
  padding: 5px 8px;
  border: 1px solid var(--danger-border);
  border-radius: 6px;
  background: var(--danger-soft);
  color: var(--danger-text);
}
@container (max-width: 480px) {
  .editor-fields {
    grid-template-columns: repeat(4, minmax(0, 1fr));
  }
  .editor-fields > label {
    grid-column: span 2;
  }
  .editor-fields > label:first-of-type,
  .editor-fields > .editor-empty-password {
    grid-column: 1 / -1;
  }
  .editor-fields > .editor-host {
    grid-column: span 3;
  }
  .editor-fields > .editor-port {
    grid-column: span 1;
  }
  .editor-fields > .editor-empty-password {
    min-height: 22px;
  }
  .database-toolbar input[type='search'] {
    margin-inline-start: 0;
  }
}
</style>
