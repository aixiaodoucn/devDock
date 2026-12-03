<script setup lang="ts">
import { computed, nextTick, onBeforeUnmount, onMounted, ref, watch } from 'vue';
import type {
  ScmCreateProjectInput,
  ScmCreateProjectOptions,
  ScmEditProjectOptions,
} from '../types';
const props = defineProps<{
  options: ScmCreateProjectOptions;
  disabled: boolean;
  error?: string;
  edit?: ScmEditProjectOptions;
  projectId?: string;
}>();
const emit = defineEmits<{
  submit: [input: ScmCreateProjectInput, authors: string[]];
  'remove-module': [moduleId: string];
  update: [input: ScmCreateProjectInput, authors: string[]];
  cancel: [];
}>();
const title = computed(() => (props.edit ? '修改 SCM 项目' : '创建 SCM 项目'));
const choices = computed(() => props.edit?.options ?? props.options);
const createDefaults = (): ScmCreateProjectInput => ({
  name: '',
  branchSuffix: '',
  details: '',
  modules: [],
  projectType: props.options.types[0]?.value ?? '',
  user: props.options.users.some((item) => item.value === props.options.defaultUser)
    ? props.options.defaultUser
    : '',
});
const form = ref(createDefaults());
const authors = ref<string[]>([]);
const dialog = ref<HTMLDialogElement>();
const confirmation = ref<HTMLDialogElement>();
const pendingModule = ref('');
const authorSearch = ref('');
const authorPicker = ref<HTMLElement>();
const authorSearchBox = ref<HTMLInputElement>();
const authorTrigger = ref<HTMLButtonElement>();
const authorsOpen = ref(false);
function closeAuthors(restoreFocus = false) {
  authorsOpen.value = false;
  authorSearch.value = '';
  if (restoreFocus) authorTrigger.value?.focus();
}
async function toggleAuthors() {
  if (authorsOpen.value) return closeAuthors();
  authorsOpen.value = true;
  await nextTick();
  authorSearchBox.value?.focus();
}
function addAuthor(value: string) {
  if (!authors.value.includes(value)) authors.value.push(value);
  closeAuthors(true);
}
function outsideAuthors(event: Event) {
  if (authorsOpen.value && !authorPicker.value?.contains(event.target as Node)) closeAuthors();
}
onMounted(() => document.addEventListener('pointerdown', outsideAuthors));
onBeforeUnmount(() => document.removeEventListener('pointerdown', outsideAuthors));
// 原生模态层隔离背景交互，并由浏览器处理焦点循环和关闭时的焦点还原。
onMounted(() => dialog.value?.showModal());
onBeforeUnmount(() => {
  confirmation.value?.close();
  dialog.value?.close();
});
const cancelRemovalButton = ref<HTMLButtonElement>();
let removalTrigger: HTMLButtonElement | undefined;
async function requestRemoval(id: string, event: MouseEvent) {
  if (props.disabled || !existingModules.value.has(id)) return;
  removalTrigger = event.currentTarget as HTMLButtonElement;
  pendingModule.value = id;
  // 让完整模块名先进入对话框的无障碍描述，再打开模态层。
  await nextTick();
  if (pendingModule.value !== id || confirmation.value?.open) return;
  confirmation.value?.showModal();
  cancelRemovalButton.value?.focus();
}
function closeConfirmation() {
  confirmation.value?.close();
  removalTrigger?.focus();
  removalTrigger = undefined;
  pendingModule.value = '';
}
function confirmRemoval() {
  const id = pendingModule.value;
  closeConfirmation();
  if (!props.disabled && existingModules.value.has(id)) emit('remove-module', id);
}
const moduleSearch = ref('');
const existingModules = computed(() => new Set(props.edit?.existingModules));
watch(
  [() => props.edit, () => props.projectId],
  ([edit]) => {
    // 现有绑定单独展示，modules 只记录本次追加的模块。
    form.value = edit ? { ...edit.input, modules: [] } : createDefaults();
    authors.value = edit ? [...new Set(edit.authors)] : form.value.user ? [form.value.user] : [];
    closeAuthors();
    closeConfirmation();
    moduleSearch.value = '';
  },
  { immediate: true },
);
const authorOptions = computed(() => {
  const labels = new Map(choices.value.users.map((item) => [item.value, item.label]));
  // 原负责人可能已不在候选名单中，仍需保留其身份和顺序。
  return [...new Set([...(props.edit?.authors ?? []), ...labels.keys()])].map((value) => ({
    value,
    label: labels.get(value) ?? value,
  }));
});
const filteredAuthors = computed(() => {
  const query = authorSearch.value.trim().toLowerCase();
  return authorOptions.value.filter(
    ({ value, label }) =>
      value.toLowerCase().includes(query) || label.toLowerCase().includes(query),
  );
});
const authorLabels = computed(
  () => new Map(authorOptions.value.map(({ value, label }) => [value, label])),
);
const canSubmit = computed(
  () =>
    !props.disabled && !!form.value.name && !!form.value.projectType && authors.value.length > 0,
);
function submitForm() {
  if (!canSubmit.value) return;
  const input = { ...form.value, user: authors.value[0], modules: [...form.value.modules] };
  if (props.edit) emit('update', input, [...authors.value]);
  else emit('submit', input, [...authors.value]);
}
function addModule(value: string) {
  if (!existingModules.value.has(value) && !form.value.modules.includes(value))
    form.value.modules.push(value);
}
const filteredModules = computed(() => {
  const query = moduleSearch.value.trim().toLowerCase();
  return choices.value.modules.filter(
    (item) =>
      !existingModules.value.has(item.value) &&
      (item.label.toLowerCase().includes(query) || item.value.toLowerCase().includes(query)),
  );
});
// 已选列表独立于搜索结果，按用户添加顺序展示。
const moduleLabels = computed(
  () => new Map(choices.value.modules.map((item) => [item.value, item.label])),
);
function removeModule(value: string) {
  form.value.modules = form.value.modules.filter((id) => id !== value);
}
</script>
<template>
  <dialog
    ref="dialog"
    class="project-dialog"
    :aria-label="title"
    @cancel.prevent="!disabled && emit('cancel')"
  >
    <form :aria-label="title" @submit.prevent="submitForm">
      <header>
        <span class="eyebrow">SCM / 项目管理</span>
        <h2>
          {{ title }} <small v-if="edit && projectId">#{{ projectId }}</small>
        </h2>
      </header>
      <div class="scroll-body">
        <fieldset :disabled="disabled">
          <fieldset class="basics">
            <legend>项目信息</legend>
            <div class="fields">
              <label
                >项目名称<input v-model.trim="form.name" name="name" autofocus required
              /></label>
              <label
                >分支后缀（可选）<input
                  v-model.trim="form.branchSuffix"
                  name="branchSuffix"
                  pattern="[A-Za-z0-9_.]+"
                  title="可使用英文字母、数字、下划线或点"
              /></label>
              <label
                >项目类型<select v-model="form.projectType" name="projectType" required>
                  <option v-for="item in choices.types" :key="item.value" :value="item.value">
                    {{ item.label }}
                  </option>
                </select></label
              >
              <label
                >项目详情（可选）<input v-model="form.details" name="details" type="text"
              /></label>
            </div>
          </fieldset>
          <fieldset class="authors">
            <legend>
              负责人 <small>可多选 · 已选 {{ authors.length }} 人</small>
            </legend>
            <div
              ref="authorPicker"
              class="author-picker"
              @focusout="!authorPicker?.contains($event.relatedTarget as Node) && closeAuthors()"
              @keydown.esc="
                authorsOpen &&
                ($event.stopPropagation(), $event.preventDefault(), closeAuthors(true))
              "
            >
              <button
                ref="authorTrigger"
                type="button"
                class="author-trigger"
                :aria-expanded="authorsOpen"
                aria-controls="scm-author-options"
                @click="toggleAuthors"
              >
                选择负责人<span aria-hidden="true">▾</span>
              </button>
              <div v-if="authorsOpen" id="scm-author-options" class="author-popover">
                <input
                  ref="authorSearchBox"
                  v-model="authorSearch"
                  name="authorSearch"
                  type="search"
                  aria-label="搜索负责人"
                  placeholder="按姓名或账号搜索"
                  @keydown.enter.prevent
                />
                <div class="author-list" role="group" aria-label="候选负责人">
                  <button
                    v-for="item in filteredAuthors"
                    :key="item.value"
                    type="button"
                    :value="item.value"
                    :disabled="authors.includes(item.value)"
                    @click="addAuthor(item.value)"
                  >
                    {{ item.label }}<span v-if="authors.includes(item.value)"> · 已选</span>
                  </button>
                  <span v-if="!filteredAuthors.length" role="status">没有匹配的负责人</span>
                </div>
              </div>
            </div>
            <div class="module-tags" role="group" aria-label="已选负责人">
              <button
                v-for="id in authors"
                :key="id"
                type="button"
                class="button small"
                :aria-label="`移除负责人 ${id}`"
                :title="authorLabels.get(id) || id"
                @click="authors = authors.filter((value) => value !== id)"
              >
                <span class="author-name">{{ authorLabels.get(id) || id }}</span
                ><span aria-hidden="true">×</span>
              </button>
            </div>
          </fieldset>
          <fieldset class="modules">
            <legend>项目模块</legend>
            <div v-if="edit" class="existing-modules" role="group" aria-label="已有模块">
              <strong>已有模块（{{ existingModules.size }}）</strong>
              <p>解除关联经确认后立即生效，不会删除仓库。</p>
              <ul v-if="existingModules.size">
                <li v-for="id in existingModules" :key="id">
                  <span>{{ moduleLabels.get(id) || id }}</span
                  ><button
                    type="button"
                    class="button small"
                    :aria-label="`解除关联 ${moduleLabels.get(id) || id}`"
                    @click="requestRemoval(id, $event)"
                  >
                    解除关联
                  </button>
                </li>
              </ul>
              <span v-else>暂无已有模块</span>
            </div>
            <div class="addition-heading">
              <strong>{{ edit ? '新增模块' : '选择模块' }}</strong
              ><span>保存后关联</span>
            </div>
            <div class="module-columns">
              <div>
                <label
                  >搜索模块<input
                    type="search"
                    v-model="moduleSearch"
                    name="moduleSearch"
                    placeholder="按模块名称或编号搜索"
                /></label>
                <div class="module-list" role="group" aria-label="选择模块">
                  <button
                    v-for="item in filteredModules"
                    :key="item.value"
                    type="button"
                    :disabled="form.modules.includes(item.value)"
                    @click="addModule(item.value)"
                  >
                    {{ item.label }}<span v-if="form.modules.includes(item.value)"> · 已选</span>
                  </button>
                  <span v-if="!filteredModules.length" role="status">没有匹配的模块</span>
                </div>
              </div>
              <div class="pending-modules" role="group" aria-label="已选模块">
                <strong>待关联（{{ form.modules.length }}）</strong>
                <div class="module-tags">
                  <span v-if="!form.modules.length" class="empty-selection"
                    >从候选列表选择模块后，将显示在这里。</span
                  >
                  <button
                    v-for="id in form.modules"
                    :key="id"
                    type="button"
                    class="button small"
                    :aria-label="`移除${moduleLabels.get(id)}`"
                    @click="removeModule(id)"
                  >
                    {{ moduleLabels.get(id) }} <span aria-hidden="true">×</span>
                  </button>
                </div>
              </div>
            </div>
          </fieldset>
        </fieldset>
      </div>
      <footer>
        <p v-if="error" role="alert">{{ error }}</p>
        <div class="actions">
          <button type="submit" class="button small primary" :disabled="!canSubmit">
            {{ edit ? '保存修改' : '确认创建' }}</button
          ><button type="button" class="button small" :disabled="disabled" @click="emit('cancel')">
            取消
          </button>
        </div>
      </footer>
    </form>
    <dialog
      ref="confirmation"
      role="alertdialog"
      class="confirmation"
      aria-labelledby="scm-unlink-title"
      aria-describedby="scm-unlink-module scm-unlink-scope scm-unlink-timing"
      @cancel.stop.prevent="closeConfirmation"
    >
      <h3 id="scm-unlink-title">解除模块关联？</h3>
      <strong id="scm-unlink-module">{{ moduleLabels.get(pendingModule) || pendingModule }}</strong>
      <p id="scm-unlink-scope">仅解除此模块与当前项目的关联，Git 仓库会保留。</p>
      <p id="scm-unlink-timing">确认后立即生效，无需保存表单。</p>
      <div class="actions">
        <button
          ref="cancelRemovalButton"
          type="button"
          class="button"
          data-action="cancel"
          autofocus
          @click="closeConfirmation"
        >
          取消</button
        ><button
          type="button"
          class="button danger"
          data-action="confirm"
          :disabled="disabled"
          @click="confirmRemoval"
        >
          立即解除关联
        </button>
      </div>
    </dialog>
  </dialog>
</template>
<style scoped>
dialog {
  border: 1px solid var(--line);
  border-radius: 12px;
  box-shadow: 0 20px 64px color-mix(in srgb, var(--ink) 24%, transparent);
  background: var(--paper);
  color: var(--ink);
  margin: auto;
}
dialog::backdrop {
  background: color-mix(in srgb, var(--ink) 44%, transparent);
}
.project-dialog {
  width: min(50rem, calc(100vw - 32px));
  padding: 0;
  max-height: none;
  overflow: hidden;
}
form {
  display: flex;
  flex-direction: column;
  max-height: calc(100dvh - 32px);
}
header,
footer {
  flex: none;
  padding: 12px 20px;
}
header {
  border-bottom: 1px solid var(--line);
}
.eyebrow,
h2 small {
  color: var(--muted);
  font: 11px var(--mono);
}
h2 {
  margin: 3px 0 0;
  font-size: 18px;
}
.scroll-body {
  overflow-y: auto;
  overscroll-behavior: contain;
  padding: 16px 20px;
}
footer {
  border-top: 1px solid var(--line);
  text-align: right;
}
footer p {
  margin: 0 0 8px;
  text-align: left;
  color: var(--danger);
  overflow-wrap: anywhere;
}
.scroll-body > fieldset > fieldset + fieldset {
  margin-top: 20px;
}
legend small,
.addition-heading span,
.existing-modules p,
.empty-selection {
  color: var(--muted);
  font-size: 12px;
  font-weight: 400;
}
legend small {
  margin-left: 6px;
}
.authors .module-tags:not(:empty) {
  margin-top: 8px;
}
.authors .module-tags button {
  display: inline-flex;
  align-items: center;
  gap: 8px;
  border-radius: 20px;
  background: var(--surface-subtle);
}
.author-name {
  overflow: hidden;
  white-space: nowrap;
  text-overflow: ellipsis;
}

.author-picker {
  position: relative;
}
.author-trigger {
  display: flex;
  align-items: center;
  justify-content: space-between;
  width: 100%;
  padding: 9px 12px;
  border: 1px solid var(--line);
  border-radius: 7px;
  background: var(--paper);
  color: var(--ink);
}
.author-popover {
  position: absolute;
  z-index: 2;
  inset: calc(100% + 3px) 0 auto;
  padding: 6px;
  background: var(--paper);
  border: 1px solid var(--line);
  border-radius: 7px;
  box-shadow: 0 4px 16px color-mix(in srgb, var(--ink) 12%, transparent);
}
.author-list {
  display: grid;
  max-height: 9rem;
  overflow-y: auto;
}
.author-list button {
  text-align: start;
  background: transparent;
  border: 0;
  color: var(--ink);
  padding: 6px;
  overflow-wrap: anywhere;
}
.author-list button:hover:not(:disabled),
.author-list button:focus-visible {
  background: var(--line);
}
.author-list button:disabled {
  color: var(--muted);
}
.existing-modules li {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 12px;
  padding: 5px 10px;
  overflow-wrap: anywhere;
}
.existing-modules li + li {
  border-top: 1px solid var(--line);
}
.existing-modules li button {
  flex: none;
}
.authors .module-tags {
  align-items: center;
  font-size: 12px;
}
.confirmation {
  width: min(27rem, calc(100vw - 32px));
  padding: 20px;
}
.confirmation h3 {
  margin: 0;
  font-size: 18px;
}
.confirmation strong {
  display: block;
  margin: 14px 0;
  padding: 10px 12px;
  border-radius: 7px;
  background: var(--surface-subtle);
  font: 600 14px/1.5 var(--mono);
  overflow-wrap: anywhere;
}
.confirmation p {
  margin: 0;
  font-size: 13px;
  line-height: 1.6;
}
.confirmation p + p {
  margin-top: 4px;
}
.confirmation .actions {
  display: flex;
  justify-content: flex-end;
  flex-wrap: wrap;
  gap: 8px;
  margin-top: 18px;
  padding-top: 14px;
  border-top: 1px solid var(--line);
}
.confirmation .button.danger:hover:not(:disabled) {
  background: color-mix(in srgb, var(--danger) 88%, black);
  border-color: var(--danger);
}
fieldset {
  min-width: 0;
  margin: 0;
  padding: 0;
  border: 0;
}
legend {
  padding: 0;
  margin-bottom: 8px;
  font-weight: 600;
}
.fields {
  display: grid;
  grid-template-columns: repeat(auto-fit, minmax(min(100%, 16rem), 1fr));
  gap: 8px 12px;
  margin-bottom: 8px;
}
label {
  display: grid;
  gap: 4px;
  font-size: 12px;
}
.modules {
  margin-block: 10px;
  display: grid;
  gap: 6px;
}
.existing-modules {
  font-size: 12px;
}
.existing-modules p {
  margin: 4px 0 8px;
}
.existing-modules ul {
  max-height: 12rem;
  overflow: auto;
  border: 1px solid var(--line);
  border-radius: 7px;
  list-style: none;
  margin: 0;
  padding: 0;
}
.addition-heading {
  display: flex;
  align-items: baseline;
  gap: 8px;
  margin: 4px 0;
  font-size: 13px;
}
.existing-modules + .addition-heading {
  margin-top: 12px;
}
.pending-modules {
  min-width: 0;
  padding: 10px 12px;
  border-radius: 7px;
  background: var(--surface-subtle);
}
.pending-modules .module-tags {
  flex-direction: column;
  align-items: flex-start;
}
.module-columns {
  display: grid;
  grid-template-columns: repeat(auto-fit, minmax(min(100%, 13rem), 1fr));
  gap: 12px;
  font-size: 12px;
}
.module-list,
.module-tags {
  margin-top: 6px;
  padding: 4px;
}
.module-list,
.authors .module-tags {
  max-height: 11rem;
  overflow: auto;
}
.module-list {
  display: grid;
  border: 1px solid var(--line);
  border-radius: 6px;
}
.module-list button {
  overflow-wrap: anywhere;
  text-align: left;
  padding: 5px 8px;
  border: 0;
  background: transparent;
  color: inherit;
}
.module-list button:hover:not(:disabled) {
  background: var(--line);
}
.module-list button:disabled {
  opacity: 0.55;
}
.module-tags {
  display: flex;
  flex-wrap: wrap;
  gap: 6px;
}
.module-tags button {
  max-width: 100%;
  overflow-wrap: anywhere;
}

.actions {
  display: inline-flex;
  align-items: center;
  gap: 6px;
}
</style>
