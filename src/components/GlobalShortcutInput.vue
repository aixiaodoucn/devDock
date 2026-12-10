<script setup lang="ts">
import { computed, onBeforeUnmount, ref } from 'vue';
import { listen, type UnlistenFn } from '@tauri-apps/api/event';
import { api, desktop } from '../api';
import { isWindows } from '../platform';

const shortcut = defineModel<string>({ required: true });
defineProps<{ disabled: boolean }>();
const superLabel = isWindows ? 'Win' : 'Command';
const display = computed(() => shortcut.value.replace('Super', superLabel).split('+').join(' + '));
const feedback = ref('');
const field = ref<HTMLInputElement>();
let session = 0;
let stopListening: UnlistenFn | undefined;
let nativeRecording = false;
const VALID_SHORTCUT =
  /^(?=(?:Super|Control|Alt)\+)(?:Super\+)?(?:Control\+)?(?:Alt\+)?(?:Shift\+)?(?:[A-Z0-9]|F(?:[1-9]|1[0-2]))$/;
const hint = '聚焦后按下组合键，Esc 取消录制。';

function stopRecording() {
  session++;
  window.removeEventListener('blur', leaveWindow);
  stopListening?.();
  stopListening = undefined;
  if (nativeRecording) {
    nativeRecording = false;
    void api.setShortcutRecording(false).catch((error) => {
      feedback.value = String(error);
    });
  }
}
function leaveWindow() {
  field.value?.blur();
  stopRecording();
}
onBeforeUnmount(stopRecording);
function accept(value: string) {
  shortcut.value = value;
  feedback.value = '已录入，保存设置后生效。';
  field.value?.blur();
}
async function startRecording() {
  feedback.value = hint;
  window.addEventListener('blur', leaveWindow);
  if (!desktop) return;
  const current = ++session;
  try {
    // 先订阅再启用原生录制，已注册的组合也能送到当前输入框。
    const release = await listen<string>('global-shortcut-recorded', ({ payload }) => {
      if (
        current === session &&
        document.activeElement === field.value &&
        VALID_SHORTCUT.test(payload)
      )
        accept(payload);
    });
    if (current !== session) return release();
    stopListening = release;
    nativeRecording = true;
    await api.setShortcutRecording(true);
  } catch (error) {
    if (current === session)
      feedback.value = `原快捷键录制失败：${String(error)}。可输入其他组合，或重新聚焦重试。`;
  }
}
function clearShortcut() {
  shortcut.value = '';
  feedback.value = '已清空，保存设置后禁用。';
}
function record(event: KeyboardEvent) {
  if (event.key === 'Tab') return;
  event.preventDefault();
  event.stopPropagation();
  if (event.repeat || event.isComposing) return;
  if (event.key === 'Escape') {
    feedback.value = '已取消录制。';
    (event.currentTarget as HTMLInputElement).blur();
    return;
  }
  if (['Meta', 'OS', 'Control', 'Alt', 'Shift'].includes(event.key)) return;
  // Option 和 Shift 可能改变 event.key 的字符，使用物理键位记录可注册的主键。
  const key = event.code ? event.code.replace(/^(Key|Digit)/, '') : event.key.toUpperCase();
  const value = [
    event.metaKey && 'Super',
    event.ctrlKey && 'Control',
    event.altKey && 'Alt',
    event.shiftKey && 'Shift',
    key,
  ]
    .filter(Boolean)
    .join('+');
  if (!VALID_SHORTCUT.test(value)) {
    feedback.value = `请按 ${superLabel}、Control 或 Alt 中的至少一个，加 A–Z、0–9 或 F1–F12，可同时按 Shift。`;
    return;
  }
  accept(value);
}
</script>

<template>
  <div>
    <label class="field-label" for="global-shortcut">显示/隐藏 DevDock 快捷键</label>
    <div class="shortcut-controls">
      <input
        id="global-shortcut"
        ref="field"
        readonly
        :value="display || '已禁用'"
        :disabled="disabled"
        aria-describedby="global-shortcut-help"
        @focus="startRecording"
        @blur="stopRecording"
        @keydown="record"
      />
      <button type="button" class="button" :disabled="disabled || !shortcut" @click="clearShortcut">
        清空
      </button>
    </div>
    <p id="global-shortcut-help" class="field-help" role="status">{{ feedback || hint }}</p>
  </div>
</template>

<style scoped>
.shortcut-controls {
  display: flex;
  align-items: center;
  gap: 8px;
}
.shortcut-controls input {
  flex: 1;
  min-width: 0;
}
</style>
