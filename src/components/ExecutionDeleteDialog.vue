<script setup lang="ts">
import { nextTick, ref, useId } from 'vue';

const props = withDefaults(
  defineProps<{
    confirm: () => Promise<void>;
    fallback: HTMLButtonElement | null;
    title?: string;
    description?: string;
    confirmLabel?: string;
  }>(),
  {
    title: '确认删除执行记录',
    description: '删除这条执行记录后无法恢复。',
    confirmLabel: '确认删除',
  },
);
const emit = defineEmits<{ cancel: [] }>();
const dialog = ref<HTMLDialogElement | null>(null);
const cancelButton = ref<HTMLButtonElement | null>(null);
const descriptionId = useId();
const submitting = ref(false);
const initialFocus = ref(false);
let trigger: HTMLButtonElement | null = null;

function open(button: HTMLButtonElement) {
  trigger = button;
  initialFocus.value = true;
  dialog.value?.showModal();
  cancelButton.value?.focus();
}

function close() {
  if (!dialog.value?.open) return;
  dialog.value.close();
  // 删除或清空后，原按钮可能已移除或禁用，此时返回列表的刷新按钮。
  (trigger?.isConnected && !trigger.disabled ? trigger : props.fallback)?.focus();
  trigger = null;
}

function cancel() {
  if (submitting.value) return;
  close();
  emit('cancel');
}

async function submit() {
  if (submitting.value || !dialog.value?.open) return;
  submitting.value = true;
  try {
    await props.confirm();
  } finally {
    await nextTick();
    close();
    submitting.value = false;
  }
}

defineExpose({ open });
</script>

<template>
  <dialog
    ref="dialog"
    role="alertdialog"
    :aria-label="title"
    :aria-describedby="descriptionId"
    @cancel.prevent="cancel"
  >
    <p :id="descriptionId">{{ description }}</p>
    <div class="actions">
      <button
        ref="cancelButton"
        type="button"
        class="button small"
        autofocus
        :class="{ 'initial-focus': initialFocus }"
        @blur="initialFocus = false"
        :disabled="submitting"
        @click="cancel"
      >
        取消
      </button>
      <button type="button" class="button small danger" :disabled="submitting" @click="submit">
        {{ confirmLabel }}
      </button>
    </div>
  </dialog>
</template>

<style scoped>
dialog {
  margin: auto;
  padding: 20px;
  border: 1px solid var(--line);
  border-radius: 12px;
  background: var(--paper);
  color: var(--ink);
}
/* 仅隐藏自动聚焦时的外圈，Tab 切回取消按钮时沿用全局焦点样式。 */
.initial-focus:focus-visible {
  outline: none;
}
dialog::backdrop {
  background: color-mix(in srgb, var(--ink) 44%, transparent);
}
p {
  margin: 0 0 16px;
}
.actions {
  display: flex;
  justify-content: flex-end;
  gap: 8px;
}
</style>
