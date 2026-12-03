<script setup lang="ts">
import { computed, ref, watch } from 'vue';
import { GitBranch } from 'lucide-vue-next';
import { api, desktop } from '../api';
import type { Project } from '../types';

const props = defineProps<{ project: Project }>();
const targets = computed(() =>
  props.project.type === 'backend'
    ? props.project.subProjects.map(({ name, path }) => ({ name: name || path, path }))
    : [{ name: '', path: props.project.path }],
);
const summary = ref('');
watch(
  targets,
  async (repositories, _, onCleanup) => {
    // 收起或更换仓库时使旧结果失效，重新展开会重新读取 HEAD。
    let active = true;
    onCleanup(() => {
      active = false;
    });
    if (!desktop || !repositories.length) {
      summary.value = desktop ? '未配置子仓库' : '桌面端查看分支';
      return;
    }
    summary.value = '读取分支…';
    const branches = await Promise.all(
      repositories.map(async ({ name, path }) => {
        const branch = path.trim()
          ? await api.gitBranch(path).catch(() => '分支读取失败')
          : '未配置目录';
        return name ? `${name} · ${branch}` : branch;
      }),
    );
    if (active) summary.value = branches.join('；');
  },
  { immediate: true },
);
</script>

<template>
  <div class="quick-branch" role="group" aria-label="当前 Git 分支" :title="summary">
    <GitBranch :size="12" aria-hidden="true" /><span>{{ summary }}</span>
  </div>
</template>

<style scoped>
.quick-branch {
  display: flex;
  align-items: center;
  gap: 5px;
  padding: 3px 0;
  color: var(--muted);
  font-family: var(--mono);
  font-size: 11px;
}
.quick-branch svg {
  flex-shrink: 0;
}
.quick-branch span {
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}
</style>
