<script setup lang="ts">
defineProps<{ src?: string }>();
</script>

<template>
  <figure :style="{ margin: 0, display: 'grid', gap: 'var(--space-2)' }">
    <video
      v-if="src"
      controls
      muted
      playsinline
      :src="src"
      :style="{ width: '100%', maxWidth: '640px', borderRadius: 'var(--radius-md)', background: 'var(--surface)' }"
    />
    <p v-else class="media-note">
      Video lands here — render it in the video studio, then copy it under public/media/.
    </p>
    <figcaption :style="{ color: 'var(--muted)', fontSize: 'var(--text-sm)' }">Showreel</figcaption>
  </figure>
</template>
