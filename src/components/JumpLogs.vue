<script setup lang="ts">
import { computed, nextTick, ref, shallowRef, watch } from 'vue';
import { api } from '../api';
import type {
  JumpConfig,
  JumpEnvironment,
  JumpHistoryDetail,
  JumpHistoryRecord,
  JumpLogKind,
  JumpLogQuery,
  JumpLogResult,
  JumpStatus,
} from '../types';
import ExecutionDeleteDialog from './ExecutionDeleteDialog.vue';
import SourceLoginHeader from './SourceLoginHeader.vue';
import './source-login.css';

const props = defineProps<{ view: 'connection' | 'logs' }>();
const emit = defineEmits<{ 'open-connection': [] }>();

const HISTORY_TITLES = {
  mcp: 'MCP 查询记录',
  manual: '手动查询记录',
};
type LogView = keyof typeof HISTORY_TITLES;
const LOG_KINDS: Record<JumpLogKind, string> = {
  info: '普通 info',
  wf: '错误 wf',
  startup: '启动 startup',
  file: '指定文件',
};
// 仅用后端已经分类的错误选择固定文案，不回显 SSH 输出或请求内容。
const CONNECTION_TEST_ERRORS = new Map([
  ['JumpHostKey', 'SSH 主机密钥校验失败。请通过可信渠道核对主机指纹和本机 known_hosts。'],
  [
    'JumpLegacyRsa',
    '服务端只提供旧版 ssh-rsa 主机签名。核对主机指纹并确认允许使用旧算法后，可勾选兼容模式重试。',
  ],
  ['JumpAuthentication', 'SSH 密码认证未通过，请核对 Jump 账号、密码和 SSH 登录权限。'],
  ['JumpSftpUnavailable', '无法建立 SFTP 会话，请确认此 SSH 入口和账号允许使用 SFTP。'],
  ['JumpSftpAssets', '无法读取授权资产列表，请核对账号的 SFTP 资产权限。'],
  ['JumpNetwork', '无法连接 JumpServer SSH 端口，请检查主机名、端口和办公网络或 VPN。'],
  ['JumpTimeout', 'SSH / SFTP 连接测试超时，请检查网络或跳板机响应后重试。'],
  ['JumpHandshake', 'SSH / SFTP 会话在连接测试完成前中断，请确认可用的 SSH 入口和认证方式。'],
  [
    '请输入有效的 Jump 主机名、SSH 端口和用户名。',
    '请填写 SSH 主机名、端口和用户名，主机名不要填写网页 URL。',
  ],
  ['请输入 Jump 登录密码。', '请输入 Jump 登录密码，再测试连接。'],
  ['请输入有效的 Jump 登录密码。', '请输入有效的 Jump 登录密码。'],
  ['无法读取 Jump 本机凭据，请重新保存密码。', '无法读取已保存的 Jump 密码，请手动输入后重试。'],
]);
const DEFAULT_HISTORY_LIMIT = 200;
const MAX_HISTORY_LIMIT = 1000;
const DEFAULT_SYSTEM_USER = 'www';
const LOG_ROOT = '/data/logs';
const EXAMPLE_SERVICE = 'sample-service';
const SERVICE_NAME = /^[a-z0-9](?:[a-z0-9._-]{0,78}[a-z0-9])?$/i;
const MAX_ARCHIVE_HOURS = 24;
const ARCHIVE_HOUR = /^\d{4}-(0[1-9]|1[0-2])-(0[1-9]|[12]\d|3[01])-([01]\d|2[0-3])$/;
const dateFormat = new Intl.DateTimeFormat('zh-CN', { dateStyle: 'short', timeStyle: 'medium' });

const saved = ref<JumpStatus>();
const savedDraft = ref('');
const host = ref('');
const port = ref<number | ''>(22);
const username = ref('');
const password = ref('');
const rememberPassword = ref(false);
const legacyRsa = ref(false);
const environments = ref<(JumpEnvironment & { id: number })[]>([]);
const restrictLogRoot = ref(true);
let nextEnvironmentId = 0;
const assets = ref<string[] | null>(null);
const editing = ref(false);
const configAction = ref<'loading' | 'testing' | 'saving' | null>(null);
const statusReadFailed = ref(false);
const configError = ref('');
const configMessage = ref('');

const environment = ref('');
const service = ref('');
const kind = ref<JumpLogKind>('info');
const filePath = ref('');
const fileMode = ref<'current' | 'archive'>('current');
const hourInput = ref('');
const keyword = ref('');
const searching = ref(false);
const searchError = ref('');
const searchCommand = ref('');
let searchId = 0;
const result = ref<JumpLogResult>();
const history = ref<JumpHistoryRecord[]>([]);
const openHistoryDetail = shallowRef<
  | { id: string; status: 'loading' }
  | { id: string; status: 'error' }
  | { id: string; status: 'ready'; detail: JumpHistoryDetail | null }
>();
const historyLoading = ref(false);
const historyError = ref(false);
const historyLimit = ref<number>();
const limitDraft = ref<number | ''>('');
const limitAction = ref<'loading' | 'saving' | null>(null);
const limitError = ref('');
const pendingLimit = ref<number>();
const clearingHistory = ref(false);
const clearError = ref('');
const refreshHistoryButton = ref<HTMLButtonElement | null>(null);
const clearDialog = ref<InstanceType<typeof ExecutionDeleteDialog>>();
const saveLimitButton = ref<HTMLButtonElement>();
const cancelLimitButton = ref<HTMLButtonElement>();
const logView = ref<LogView>('mcp');
const manualHeading = ref<HTMLElement>();
const historyHeading = ref<HTMLElement>();
// 只展示来源明确的记录，不将旧记录归入任一视图。
const visibleHistory = computed(() =>
  history.value.filter((record) => record.source === logView.value),
);

const draft = computed<JumpConfig>(() => ({
  host: host.value.trim(),
  port: Number(port.value),
  username: username.value.trim(),
  legacyRsa: legacyRsa.value,
  environments: environments.value.map(({ name, asset, systemUser }) => ({
    name: name.trim(),
    asset: asset.trim(),
    systemUser: systemUser.trim(),
  })),
  restrictLogRoot: restrictLogRoot.value,
}));
function hasValidEndpoint({ host, port, username }: JumpConfig) {
  return !!host && !!username && Number.isInteger(port) && port >= 1 && port <= 65535;
}

const endpointValid = computed(() => hasValidEndpoint(draft.value));
const configured = computed(() => !!saved.value && hasValidEndpoint(saved.value.config));
const configState = computed(() => {
  if (configAction.value === 'loading') return '读取中';
  if (statusReadFailed.value) return '读取失败';
  return configured.value ? '已配置' : '未配置';
});
const bindingError = computed(() => {
  const { environments } = draft.value;
  const names = environments.map(({ name }) => name);
  if (environments.some(({ name, asset, systemUser }) => !name || !asset || !systemUser)) {
    return '请为每个环境填写标识、资产名和系统用户。';
  }
  if (new Set(names).size !== names.length) return '环境标识不可重复。';
  return '';
});
// 查询只能使用后端当前保存的绑定，防止草稿和执行目标不同。
const configChanged = computed(
  () =>
    saved.value &&
    (password.value !== '' ||
      rememberPassword.value !== saved.value.passwordRemembered ||
      JSON.stringify(draft.value) !== savedDraft.value),
);
const querySetupMessage = computed(() => {
  if (configAction.value === 'loading') return '';
  if (statusReadFailed.value) return '读取 Jump 配置失败，请到「连接与权限」刷新并检查配置。';
  if (!configured.value) return '尚未配置 Jump，请到「连接与权限」配置 Jump 连接。';
  if (!saved.value?.config.environments.length) return '请到「连接与权限」绑定测试环境。';
  return '';
});
const busy = computed(
  () =>
    !!configAction.value ||
    searching.value ||
    historyLoading.value ||
    !!limitAction.value ||
    clearingHistory.value,
);
const canSaveLimit = computed(
  () =>
    !busy.value &&
    pendingLimit.value === undefined &&
    historyLimit.value !== undefined &&
    typeof limitDraft.value === 'number' &&
    Number.isInteger(limitDraft.value) &&
    limitDraft.value >= 1 &&
    limitDraft.value <= MAX_HISTORY_LIMIT &&
    limitDraft.value !== historyLimit.value,
);
// 首次配置直接显示表单，只有尚无草稿和导入结果时才允许刷新。
const statusRefreshDisabled = computed(
  () => busy.value || editing.value || !!configChanged.value || assets.value !== null,
);
const queryDisabled = computed(
  () => busy.value || !configured.value || !!querySetupMessage.value || !!configChanged.value,
);
const explicitFile = computed(() => kind.value === 'file');
const archivedFile = computed(() => !explicitFile.value && fileMode.value === 'archive');
const savedRestrictsLogRoot = computed(() => saved.value?.config.restrictLogRoot ?? true);
const serviceError = computed(() =>
  SERVICE_NAME.test(service.value) && !service.value.includes('..')
    ? ''
    : `请填写服务名称/目录名，如 ${EXAMPLE_SERVICE}，不要填完整路径。`,
);
const filePathError = computed(() => {
  const path = filePath.value;
  const segments = path.slice(1).split('/');
  if (
    !path.startsWith('/') ||
    /[\\\p{Cc}]/u.test(path) ||
    segments.some((part) => !part || part === '.' || part === '..')
  ) {
    return '请输入完整的日志文件绝对路径。路径段不能留空或使用 .、..。';
  }
  if (new TextEncoder().encode(path).length > 512) return '日志文件路径最多 512 字节。';
  if (['proc', 'sys', 'dev'].includes(segments[0]))
    return '请选择普通日志文件，系统目录不支持查询。';
  // 按完整路径段检查范围，实际文件类型和解析后的路径由后端校验。
  if (
    savedRestrictsLogRoot.value &&
    (segments.length < 3 || `/${segments.slice(0, 2).join('/')}` !== LOG_ROOT)
  ) {
    return `只能查询 ${LOG_ROOT} 目录下的文件。`;
  }
  return '';
});
const hours = computed(() =>
  archivedFile.value ? hourInput.value.split(/[\s,，]+/).filter(Boolean) : [],
);
const validHours = computed(
  () =>
    !archivedFile.value ||
    (hours.value.length > 0 &&
      hours.value.length <= MAX_ARCHIVE_HOURS &&
      hours.value.every((hour) => ARCHIVE_HOUR.test(hour))),
);
const canSearch = computed(
  () =>
    !queryDisabled.value &&
    !!environment.value &&
    !!keyword.value.trim() &&
    (explicitFile.value ? !filePathError.value : !serviceError.value && validHours.value),
);

watch([host, port, username, legacyRsa], () => {
  assets.value = null;
});
watch(kind, (value) => {
  if (value === 'startup') fileMode.value = 'current';
});

function addEnvironment() {
  environments.value.push({
    id: nextEnvironmentId++,
    name: '',
    asset: '',
    systemUser: DEFAULT_SYSTEM_USER,
  });
}

function applyStatus(status: JumpStatus) {
  saved.value = status;
  statusReadFailed.value = false;
  const { config } = status;
  host.value = config.host;
  port.value = config.port;
  username.value = config.username;
  legacyRsa.value = config.legacyRsa;
  environments.value = config.environments.map((entry) => ({ ...entry, id: nextEnvironmentId++ }));
  restrictLogRoot.value = config.restrictLogRoot ?? true;
  rememberPassword.value = status.passwordRemembered;
  savedDraft.value = JSON.stringify(draft.value);
  if (!config.environments.some(({ name }) => name === environment.value)) {
    environment.value = '';
  }
}

function closeEditor(status: JumpStatus) {
  applyStatus(status);
  password.value = '';
  assets.value = null;
  editing.value = false;
}

function editConfig() {
  configError.value = '';
  configMessage.value = '';
  editing.value = true;
}

function cancelEdit() {
  if (busy.value || !saved.value) return;
  closeEditor(saved.value);
  configError.value = '';
  configMessage.value = '';
}

async function loadStatus() {
  if (statusRefreshDisabled.value) return;
  configAction.value = 'loading';
  configError.value = '';
  configMessage.value = '';
  try {
    applyStatus(await api.jumpStatus());
  } catch {
    statusReadFailed.value = true;
    configError.value = '读取 Jump 配置失败，请刷新重试。';
  } finally {
    configAction.value = null;
  }
}

async function testConnection() {
  if (busy.value || !endpointValid.value) return;
  configAction.value = 'testing';
  configError.value = '';
  configMessage.value = '';
  assets.value = null;
  try {
    const result = await api.jumpTest(draft.value, password.value || undefined);
    assets.value = [...new Set(result.assets)];
  } catch (error) {
    configError.value =
      (typeof error === 'string' ? CONNECTION_TEST_ERRORS.get(error) : undefined) ??
      'SSH / SFTP 测试失败，请检查连接信息、密码和资产授权。';
  } finally {
    configAction.value = null;
  }
}

function finishAssetSelection(event: Event) {
  const input = event.currentTarget as HTMLInputElement;
  // 原生建议选定后可能仍保留弹框；仅在确认了已导入的资产时移出焦点。
  if (assets.value?.includes(input.value) && document.activeElement === input) input.blur();
}

async function saveConfig() {
  if (busy.value || !endpointValid.value || bindingError.value) return;
  configAction.value = 'saving';
  configError.value = '';
  configMessage.value = '';
  try {
    const status = await api.jumpSave(
      draft.value,
      rememberPassword.value,
      password.value || undefined,
    );
    closeEditor(status);
    searchId++;
    searchCommand.value = '';
    result.value = undefined;
    searchError.value = '';
    configMessage.value = 'Jump 配置已保存。';
  } catch {
    configError.value = '保存 Jump 配置失败，请检查连接信息、密码和绑定后重试。';
  } finally {
    configAction.value = null;
  }
}

async function loadHistoryDetail(id: string) {
  const pending = { id, status: 'loading' } as const;
  openHistoryDetail.value = pending;
  try {
    const detail = await api.jumpHistoryDetail(id);
    // 切换记录、页签或刷新后，不重新展示先前请求的日志。
    if (openHistoryDetail.value === pending)
      openHistoryDetail.value = { id, status: 'ready', detail };
  } catch {
    if (openHistoryDetail.value === pending) openHistoryDetail.value = { id, status: 'error' };
  }
}

function toggleHistoryDetail(id: string) {
  if (openHistoryDetail.value?.id === id) openHistoryDetail.value = undefined;
  else void loadHistoryDetail(id);
}

async function refreshHistory() {
  if (historyLoading.value) return;
  openHistoryDetail.value = undefined;
  historyLoading.value = true;
  historyError.value = false;
  try {
    history.value = await api.jumpHistory();
  } catch {
    history.value = [];
    historyError.value = true;
  } finally {
    historyLoading.value = false;
  }
}

async function loadHistoryLimit() {
  if (busy.value) return;
  limitAction.value = 'loading';
  limitError.value = '';
  try {
    limitDraft.value = historyLimit.value = await api.jumpHistoryLimit();
  } catch {
    limitError.value = '读取保留上限失败，请重试。';
  } finally {
    limitAction.value = null;
  }
}

async function saveHistoryLimit(limit: number) {
  if (busy.value) return;
  pendingLimit.value = undefined;
  limitAction.value = 'saving';
  limitError.value = '';
  try {
    limitDraft.value = historyLimit.value = await api.jumpSetHistoryLimit(limit);
    await refreshHistory();
  } catch {
    limitError.value = '保存保留上限失败，请重试。';
  } finally {
    limitAction.value = null;
  }
}

async function requestLimitUpdate() {
  const limit = limitDraft.value;
  if (!canSaveLimit.value || typeof limit !== 'number' || historyLimit.value === undefined) return;
  if (limit < historyLimit.value) {
    pendingLimit.value = limit;
    await nextTick();
    cancelLimitButton.value?.focus();
    return;
  }
  await saveHistoryLimit(limit);
}

async function cancelLimitUpdate() {
  pendingLimit.value = undefined;
  await nextTick();
  saveLimitButton.value?.focus();
}

function requestClearHistory(event: MouseEvent) {
  if (busy.value || !history.value.length || pendingLimit.value !== undefined) return;
  clearError.value = '';
  clearDialog.value?.open(event.currentTarget as HTMLButtonElement);
}

async function confirmClearHistory() {
  if (busy.value) return;
  clearingHistory.value = true;
  try {
    await api.jumpClearHistory();
    openHistoryDetail.value = undefined;
    history.value = [];
    historyError.value = false;
  } catch {
    clearError.value = '清空 Jump 执行记录失败，请重试。';
  } finally {
    clearingHistory.value = false;
  }
}

async function showLogView(view: LogView) {
  openHistoryDetail.value = undefined;
  logView.value = view;
  clearError.value = '';
  pendingLimit.value = undefined;
  if (view === 'manual' && (!saved.value || statusReadFailed.value)) void loadStatus();
  await nextTick();
  (view === 'manual' ? manualHeading.value : historyHeading.value)?.focus();
}

function samplingStartMetrics(error: unknown): string | undefined {
  if (typeof error !== 'string') return;
  const match =
    /^JumpSamplingStartTimeout:([0-9]{1,4}):([0-9]{1,4}):(seen|none|unchecked)(?::(seen|none|unchecked))?$/.exec(
      error,
    );
  if (!match || match[0] !== error) return;
  const [, sentValue, totalValue, echo, tail] = match;
  const sent = Number(sentValue);
  const total = Number(totalValue);
  const sendingIncomplete = sent < total;
  // 4000 字节命令加一个换行符，只接受与发送进度一致的回显状态。
  if (
    total < 1 ||
    total > 4001 ||
    sent > total ||
    (echo === 'unchecked') !== sendingIncomplete ||
    (tail !== undefined && (tail === 'unchecked') !== sendingIncomplete) ||
    (tail === 'seen' && echo !== 'seen')
  ) {
    return;
  }
  const label =
    echo === 'seen'
      ? '检测到本次标记'
      : echo === 'none'
        ? '未检测到本次标记'
        : '发送未完成，未校验';
  const metrics = `已进入测试机，但未收到采样开始信号。写入本地 SSH 终端 ${sent}/${total} 字节；命令回显：${label}。`;
  if (tail === undefined) return metrics;
  const tailLabel =
    tail === 'seen' ? '已检测到' : tail === 'none' ? '未检测到' : '发送未完成，未校验';
  return `${metrics}命令末尾回显：${tailLabel}。`;
}

async function search() {
  if (!canSearch.value) return;
  const currentSearchId = ++searchId;
  searching.value = true;
  searchError.value = '';
  searchCommand.value = '';
  result.value = undefined;
  try {
    const query: JumpLogQuery = {
      environment: environment.value,
      service: explicitFile.value ? '' : service.value,
      kind: kind.value,
      hours: hours.value,
      keyword: keyword.value,
      ...(explicitFile.value ? { filePath: filePath.value } : {}),
    };
    result.value = await api.jumpSearch(query, (command) => {
      // 查询已切换时忽略上一条通道延迟送达的消息。
      if (currentSearchId === searchId) searchCommand.value = command;
    });
  } catch (error) {
    // 只将固定错误代号转换成提示，不回显远端输出或内部诊断。
    switch (error) {
      case 'JumpSessionTimeout':
        searchError.value = 'SSH 登录或进入测试机超时，请检查跳板机连接和资产绑定。';
        break;
      case 'JumpSamplingStartTimeout':
        searchError.value = '已进入测试机，但未收到采样开始信号。请检查跳板机命令审计和终端响应。';
        break;
      case 'JumpSamplingTimeout':
        searchError.value = '日志采样已开始，但等待完整结果超时。请缩小查询范围后重试。';
        break;
      default:
        searchError.value =
          samplingStartMetrics(error) ?? '查询失败，请检查会话、配置和日志文件后重试。';
    }
  } finally {
    // 成功和失败都可能新增一条后端记录。
    await refreshHistory();
    searching.value = false;
  }
}

function kindLabel(value: string) {
  return Object.hasOwn(LOG_KINDS, value) ? LOG_KINDS[value as JumpLogKind] : value;
}

watch(
  () => props.view,
  async (view) => {
    openHistoryDetail.value = undefined;
    clearError.value = '';
    if (view === 'connection') {
      if (!saved.value) await loadStatus();
      return;
    }
    logView.value = 'mcp';
    pendingLimit.value = undefined;
    // 后端串行执行 Jump 命令，先显示历史，再读取保留上限。
    await refreshHistory();
    if (props.view === 'logs' && historyLimit.value === undefined) await loadHistoryLimit();
  },
  { immediate: true },
);
</script>

<template>
  <div class="jump-logs">
    <section v-if="props.view === 'connection'" class="source-login" aria-label="Jump 测试日志">
      <SourceLoginHeader
        title="Jump 测试日志"
        environment="测试环境"
        :state="configState"
        :connected="configured && !statusReadFailed && configAction !== 'loading'"
        :disabled="statusRefreshDisabled"
        refresh-label="刷新 Jump 配置"
        hide-logout
        @refresh="loadStatus"
      >
        <template #after-refresh>
          <button
            v-if="configured && !editing"
            class="button small"
            type="button"
            :disabled="busy"
            @click="editConfig"
          >
            编辑配置
          </button>
        </template>
      </SourceLoginHeader>
      <div v-if="saved && configured && !editing" class="connection-summary">
        <dl>
          <div>
            <dt>SSH 地址</dt>
            <dd>{{ saved.config.host }}:{{ saved.config.port }}</dd>
          </div>
          <div>
            <dt>Jump 账号</dt>
            <dd>{{ saved.config.username }}</dd>
          </div>
          <div>
            <dt>测试环境绑定</dt>
            <dd>{{ saved.config.environments.length }} 个环境</dd>
          </div>
          <div>
            <dt>记住密码</dt>
            <dd>{{ saved.passwordRemembered ? '已在此设备记住' : '未记住' }}</dd>
          </div>
          <div>
            <dt>查询范围</dt>
            <dd>{{ savedRestrictsLogRoot ? `仅 ${LOG_ROOT} 目录` : '有权读取的普通日志文件' }}</dd>
          </div>
        </dl>
      </div>
      <form v-else-if="saved" class="jump-logs" @submit.prevent="saveConfig">
        <fieldset class="connection-fields" :disabled="busy">
          <label
            >SSH 主机名<input
              v-model="host"
              name="host"
              autocomplete="off"
              placeholder="主机名或 IPv4 地址，不填网页 URL"
          /></label>
          <label class="ssh-port"
            >SSH 端口<input v-model.number="port" name="port" type="number" min="1" max="65535"
          /></label>
          <label
            >Jump 账号<input v-model="username" name="username" autocomplete="username"
          /></label>
          <label>
            Jump 密码
            <input
              v-model="password"
              name="password"
              type="password"
              autocomplete="current-password"
              placeholder="沿用同一端点密码时可留空"
              @input="assets = null"
            />
          </label>
          <label class="remember">
            <input v-model="rememberPassword" name="rememberPassword" type="checkbox" />
            在此设备记住密码
          </label>
          <label class="remember">
            <input
              v-model="legacyRsa"
              name="legacyRsa"
              type="checkbox"
              aria-describedby="jump-legacy-rsa-note"
            />
            使用旧版 SSH RSA 兼容模式
          </label>
          <p id="jump-legacy-rsa-note" class="wide">
            仅在服务端只提供旧版 ssh-rsa
            主机签名、已核对主机指纹且公司允许时勾选。仍严格校验主机密钥。
          </p>
          <div class="connection-actions">
            <button
              class="button small"
              type="button"
              :disabled="!endpointValid"
              @click="testConnection"
            >
              测试 SSH / SFTP 并导入资产
            </button>
            <p v-if="configAction === 'testing'" role="status">正在测试 SSH / SFTP…</p>
            <p v-else-if="assets !== null" role="status">
              连接测试成功，已导入 {{ assets.length }} 个授权资产。
            </p>
          </div>
        </fieldset>

        <div class="jump-group">
          <h4>测试环境绑定</h4>
          <p id="jump-asset-note">资产名填 SFTP 列表中的主机名，手填时须确认已获授权。</p>
          <p id="jump-system-user-note">
            远端系统用户默认 {{ DEFAULT_SYSTEM_USER }}，请按测试机登录用户填写，不是 Jump 账号。
          </p>
          <datalist id="jump-authorized-assets">
            <option v-for="asset in assets ?? []" :key="asset" :value="asset" />
          </datalist>
          <fieldset
            v-for="(entry, index) in environments"
            :key="entry.id"
            class="environment-row"
            :aria-label="`环境绑定 ${index + 1}`"
            :disabled="busy"
          >
            <label
              >环境标识<input
                v-model="entry.name"
                :name="`environment-${index}`"
                placeholder="test-a"
            /></label>
            <label>
              资产名
              <input
                v-model="entry.asset"
                :name="`asset-${index}`"
                :list="
                  assets?.length && !assets.includes(entry.asset)
                    ? 'jump-authorized-assets'
                    : undefined
                "
                aria-describedby="jump-asset-note"
                autocomplete="off"
                @change="finishAssetSelection"
              />
            </label>
            <label>
              远端系统用户
              <input
                v-model="entry.systemUser"
                :name="`systemUser-${index}`"
                aria-describedby="jump-system-user-note"
                required
              />
            </label>
            <button
              class="button small negative"
              type="button"
              :aria-label="`移除环境绑定 ${index + 1}`"
              @click="environments.splice(index, 1)"
            >
              移除
            </button>
          </fieldset>
          <button class="button small" type="button" :disabled="busy" @click="addEnvironment">
            添加环境
          </button>
        </div>
        <label class="remember">
          <input
            v-model="restrictLogRoot"
            name="restrictLogRoot"
            type="checkbox"
            :disabled="busy"
            aria-describedby="jump-log-root-note"
          />
          只允许查询 /data/logs 目录下的文件
        </label>
        <p id="jump-log-root-note">
          默认启用。取消勾选并保存后，可按绝对路径查询其他目录中有权读取的普通日志文件。
        </p>
        <p v-if="bindingError" role="alert">{{ bindingError }}</p>
        <div class="connection-actions">
          <button
            class="button small primary"
            type="submit"
            :disabled="busy || !endpointValid || !!bindingError"
          >
            保存 Jump 配置
          </button>
          <button
            v-if="editing"
            class="button small"
            type="button"
            :disabled="busy"
            @click="cancelEdit"
          >
            取消
          </button>
          <p v-if="configAction === 'saving'" role="status">正在保存 Jump 配置…</p>
        </div>
      </form>
      <p v-if="configMessage" role="status">{{ configMessage }}</p>
      <p v-if="configError" role="alert">{{ configError }}</p>
    </section>

    <section
      v-if="props.view === 'logs' && logView === 'manual'"
      class="source-login"
      aria-labelledby="jump-query-title"
    >
      <header class="history-header">
        <h3 id="jump-query-title" ref="manualHeading" tabindex="-1">测试日志查询</h3>
        <button class="button small" type="button" @click="showLogView('mcp')">
          返回 MCP 记录
        </button>
      </header>
      <p v-if="configAction === 'loading'" role="status">正在读取 Jump 配置…</p>
      <div v-else-if="querySetupMessage" class="connection-actions">
        <p>{{ querySetupMessage }}</p>
        <button class="button small" type="button" @click="emit('open-connection')">
          前往连接与权限
        </button>
      </div>
      <p v-else-if="configChanged">请先保存 Jump 配置，再查询日志。</p>
      <form @submit.prevent="search">
        <fieldset class="query-fields" :disabled="queryDisabled">
          <label>
            环境
            <select v-model="environment" name="environment">
              <option disabled value="">请选择测试环境</option>
              <option
                v-for="entry in saved?.config.environments"
                :key="entry.name"
                :value="entry.name"
              >
                {{ entry.name }}
              </option>
            </select>
          </label>
          <label>
            日志类型
            <select v-model="kind" name="kind">
              <option v-for="(label, value) in LOG_KINDS" :key="value" :value="value">
                {{ label }}
              </option>
            </select>
          </label>
          <div v-if="!explicitFile" class="service-field">
            <label>
              服务名称/目录名
              <input
                v-model.trim="service"
                name="service"
                :placeholder="`填写 ${LOG_ROOT} 下的目录名`"
                autocomplete="off"
                :aria-describedby="service && serviceError ? 'jump-service-error' : undefined"
                :aria-invalid="!!service && !!serviceError"
              />
            </label>
            <p v-if="service && serviceError" id="jump-service-error" role="alert">
              {{ serviceError }}
            </p>
          </div>
          <label v-if="!explicitFile">
            文件范围
            <select v-model="fileMode" name="fileMode" :disabled="kind === 'startup'">
              <option value="current">当前文件</option>
              <option value="archive">按服务器小时查归档</option>
            </select>
          </label>
          <label v-if="explicitFile" class="wide">
            日志文件绝对路径
            <input
              v-model="filePath"
              name="filePath"
              :placeholder="`${LOG_ROOT}/${EXAMPLE_SERVICE}/info.log`"
              autocomplete="off"
              aria-describedby="jump-file-path-note"
              :aria-invalid="!!filePath && !!filePathError"
            />
          </label>
          <p v-if="explicitFile" id="jump-file-path-note" class="wide">
            <template v-if="savedRestrictsLogRoot">
              请输入 <code>{{ LOG_ROOT }}</code> 目录下的具体日志文件路径。
            </template>
            <template v-else> 请输入有权读取的普通日志文件的绝对路径。 </template>
          </p>
          <p v-if="explicitFile && filePath && filePathError" class="wide" role="alert">
            {{ filePathError }}
          </p>
          <p v-if="kind === 'startup'" class="wide">启动日志仅支持查询当前文件。</p>
          <label v-if="archivedFile" class="wide">
            归档小时（服务器时间）
            <textarea
              v-model="hourInput"
              name="hours"
              rows="2"
              aria-describedby="jump-hours-note"
            />
          </label>
          <p v-if="archivedFile" id="jump-hours-note" class="wide">
            格式为 YYYY-MM-DD-HH，用换行、空格或逗号分隔，最多 {{ MAX_ARCHIVE_HOURS }} 个小时。
          </p>
          <p v-if="hourInput && !validHours" class="wide" role="alert">
            请检查归档小时格式和数量。
          </p>
          <label class="wide"
            >关键词<input v-model="keyword" name="keyword" autocomplete="off"
          /></label>
          <div class="connection-actions">
            <button class="button small primary" type="submit" :disabled="!canSearch">
              查询日志
            </button>
          </div>
        </fieldset>
      </form>
      <details v-if="searchCommand" class="search-command" open>
        <summary>本次查询命令</summary>
        <pre tabindex="0" role="region" aria-label="本次查询命令">{{ searchCommand }}</pre>
      </details>
      <p v-if="searchError" role="alert">{{ searchError }}</p>
      <div v-else-if="result" class="search-result">
        <div role="status">
          <p>匹配 {{ result.matchedLines }} 行，耗时 {{ result.durationMs }} ms</p>
          <p v-if="!result.matchedLines">未找到匹配的日志。</p>
          <p v-if="result.truncated">原文已截断，预览最多 20 行、32 KiB。</p>
        </div>
        <pre v-if="result.lines.length" tabindex="0" role="region" aria-label="匹配的日志原文">{{
          result.lines.join('\n')
        }}</pre>
      </div>
      <p v-else-if="searching" role="status">正在查询日志…</p>
    </section>

    <section
      v-if="props.view === 'logs'"
      class="source-login"
      :aria-label="HISTORY_TITLES[logView]"
      :aria-busy="historyLoading"
    >
      <header class="history-header">
        <h3 ref="historyHeading" tabindex="-1">{{ HISTORY_TITLES[logView] }}</h3>
        <div class="connection-actions">
          <button
            v-if="logView === 'mcp'"
            class="button small"
            type="button"
            :disabled="busy"
            @click="showLogView('manual')"
          >
            手动查询
          </button>
          <button
            ref="refreshHistoryButton"
            class="button small status-refresh"
            type="button"
            :disabled="busy"
            @click="refreshHistory"
          >
            刷新记录
          </button>
          <button
            class="button small danger"
            type="button"
            :disabled="busy || !history.length || pendingLimit !== undefined"
            aria-haspopup="dialog"
            @click="requestClearHistory"
          >
            {{ clearingHistory ? '正在清空…' : '清空记录' }}
          </button>
        </div>
      </header>
      <ExecutionDeleteDialog
        ref="clearDialog"
        title="确认清空 Jump 执行记录"
        description="清空全部 Jump 本机查询记录后无法恢复，已保存的原文也会清除。不影响服务器日志或保留上限。"
        confirm-label="确认清空"
        :confirm="confirmClearHistory"
        :fallback="refreshHistoryButton"
      />
      <p v-if="clearError" role="alert">{{ clearError }}</p>
      <template v-if="logView === 'mcp'">
        <form class="connection-actions retention" @submit.prevent="requestLimitUpdate">
          <label>
            最多保留
            <input
              v-model.number="limitDraft"
              name="historyLimit"
              type="number"
              min="1"
              :max="MAX_HISTORY_LIMIT"
              step="1"
              aria-describedby="jump-history-limit-note"
              :disabled="busy || historyLimit === undefined || pendingLimit !== undefined"
            />
            条
          </label>
          <button
            ref="saveLimitButton"
            class="button small primary"
            type="submit"
            :disabled="!canSaveLimit"
          >
            保存保留上限
          </button>
        </form>
        <p id="jump-history-limit-note">
          此上限适用于全部 Jump 执行记录。可保留 1–{{ MAX_HISTORY_LIMIT }} 条，默认
          {{ DEFAULT_HISTORY_LIMIT }}
          条。降低条数上限会清理超出的最旧记录及原文；本机存储达到容量上限时，优先清理最旧的原文。
        </p>
        <div v-if="pendingLimit !== undefined" class="connection-actions">
          <p role="alert">确认将保留上限降为 {{ pendingLimit }} 条并清理超出的最旧记录？</p>
          <button
            ref="cancelLimitButton"
            class="button small"
            type="button"
            @click="cancelLimitUpdate"
          >
            取消降低
          </button>
          <button
            class="button small danger"
            type="button"
            :disabled="busy"
            @click="saveHistoryLimit(pendingLimit)"
          >
            确认降低
          </button>
        </div>
        <p v-if="limitAction === 'loading'" role="status">正在读取保留上限…</p>
        <div v-if="limitError" class="connection-actions">
          <p role="alert">{{ limitError }}</p>
          <button
            v-if="historyLimit === undefined"
            class="button small"
            type="button"
            :disabled="busy"
            @click="loadHistoryLimit"
          >
            重读保留上限
          </button>
        </div>
      </template>
      <p v-if="historyError" role="alert">读取 Jump 执行记录失败，请刷新重试。</p>
      <p v-else-if="historyLoading" role="status">正在读取执行记录…</p>
      <p v-else-if="!visibleHistory.length">暂无记录。</p>
      <div v-else class="history-table" tabindex="0" role="region" aria-label="Jump 执行摘要">
        <table>
          <thead>
            <tr>
              <th scope="col">执行时间</th>
              <th scope="col">环境 / 服务或文件</th>
              <th scope="col">类型</th>
              <th scope="col">文件范围</th>
              <th scope="col">耗时</th>
              <th scope="col">状态</th>
              <th scope="col">匹配行数</th>
              <th scope="col">关键词</th>
              <th scope="col">原文</th>
            </tr>
          </thead>
          <tbody>
            <template v-for="record in visibleHistory" :key="record.id">
              <tr>
                <td>
                  <time :datetime="new Date(record.timestamp).toISOString()">{{
                    dateFormat.format(record.timestamp)
                  }}</time>
                </td>
                <td>{{ record.environment }} / {{ record.service }}</td>
                <td>{{ kindLabel(record.kind) }}</td>
                <td>
                  {{ record.kind === 'file' ? '单个文件' : record.hours.join('、') || '当前文件' }}
                </td>
                <td>{{ record.durationMs }} ms</td>
                <td>{{ record.status === 'success' ? '成功' : '失败' }}</td>
                <td>{{ record.matchedLines ?? '—' }}</td>
                <td class="history-keyword">{{ record.keyword ?? '—' }}</td>
                <td>
                  <button
                    v-if="record.keyword && record.status === 'success'"
                    type="button"
                    class="button small"
                    :aria-expanded="openHistoryDetail?.id === record.id"
                    @click="toggleHistoryDetail(record.id)"
                  >
                    {{ openHistoryDetail?.id === record.id ? '收起原文' : '查看原文' }}
                  </button>
                  <span v-else>—</span>
                </td>
              </tr>
              <tr v-if="openHistoryDetail?.id === record.id">
                <td colspan="9">
                  <div class="history-detail">
                    <p v-if="openHistoryDetail.status === 'loading'" role="status">正在读取原文…</p>
                    <div
                      v-else-if="openHistoryDetail.status === 'error'"
                      class="connection-actions"
                    >
                      <p role="alert">读取 Jump 日志原文失败，请重试。</p>
                      <button
                        type="button"
                        class="button small"
                        @click="loadHistoryDetail(record.id)"
                      >
                        重试
                      </button>
                    </div>
                    <template v-else-if="openHistoryDetail.detail">
                      <p v-if="openHistoryDetail.detail.truncated">本次查询返回的原文已截断。</p>
                      <pre
                        v-if="openHistoryDetail.detail.lines.length"
                        tabindex="0"
                        role="region"
                        aria-label="已保存的日志原文"
                        >{{ openHistoryDetail.detail.lines.join('\n') }}</pre>
                      <p v-else>本次没有返回原文行。</p>
                    </template>
                    <p v-else>没有可查看的已保存原文。</p>
                  </div>
                </td>
              </tr>
            </template>
          </tbody>
        </table>
      </div>
    </section>
  </div>
</template>

<style scoped>
.jump-logs,
.jump-group {
  display: grid;
  gap: 12px;
  min-width: 0;
}
h3,
h4 {
  margin: 0;
}
.wide {
  grid-column: 1 / -1;
}
.source-login .query-fields {
  grid-template-columns: minmax(0, 11rem) repeat(2, minmax(0, 1fr));
  align-items: start;
}
.service-field {
  display: grid;
  gap: 5px;
  min-width: 0;
}
.source-login .connection-fields {
  grid-template-columns: minmax(0, 1.6fr) 5.5rem repeat(2, minmax(0, 1fr));
}
.ssh-port {
  max-inline-size: 5.5rem;
}
@container (max-width: 620px) {
  .source-login .connection-fields {
    grid-template-columns: minmax(0, 12rem) minmax(0, 1fr);
  }
}
@container (max-width: 360px) {
  .source-login .connection-fields {
    grid-template-columns: minmax(0, 1fr);
  }
}
.jump-group {
  border-block: 1px solid var(--line);
  padding-block: 12px;
}
.jump-group > button {
  justify-self: start;
}
.source-login .environment-row {
  grid-template-columns: minmax(0, 1fr) minmax(0, 2fr) minmax(0, 1fr) auto;
  align-items: end;
}
textarea {
  width: 100%;
  resize: vertical;
}
.history-header {
  display: flex;
  flex-wrap: wrap;
  justify-content: space-between;
  align-items: center;
  gap: 8px;
}
.source-login .retention label {
  display: inline-flex;
  flex-direction: row;
  align-items: center;
  gap: 8px;
  white-space: nowrap;
}
.source-login .retention input {
  width: 6rem;
  height: var(--control-height-small);
  padding-block: 0;
}
.search-result {
  display: grid;
  gap: 8px;
  min-width: 0;
}
.search-command {
  min-width: 0;
}
.search-command summary {
  cursor: pointer;
}
.search-result pre,
.search-command pre,
.history-detail pre {
  min-width: 0;
  max-height: 16rem;
  overflow: auto;
  margin: 0;
  padding: 10px 12px;
  border: 1px solid var(--line);
  border-radius: 6px;
  background: var(--surface-subtle);
  color: var(--ink);
  font-size: 12px;
  line-height: 1.55;
  white-space: pre;
}
.history-table {
  overflow-x: auto;
}
.history-keyword {
  white-space: pre-wrap;
}
.history-detail {
  display: grid;
  gap: 8px;
  padding: 4px 0;
}
.history-detail pre {
  white-space: pre-wrap;
  overflow-wrap: anywhere;
}
table {
  width: 100%;
  border-collapse: collapse;
  font-size: 12px;
  line-height: 1.55;
}
th,
td {
  padding: 8px;
  border-bottom: 1px solid var(--line);
  text-align: left;
  vertical-align: top;
}
th {
  white-space: nowrap;
  color: var(--text-secondary);
  background: var(--surface-subtle);
}
td {
  overflow-wrap: anywhere;
}
time {
  white-space: nowrap;
}
@container (max-width: 540px) {
  .source-login .query-fields,
  .source-login .environment-row {
    grid-template-columns: minmax(0, 1fr);
  }
  .environment-row > button {
    justify-self: start;
  }
}
</style>
