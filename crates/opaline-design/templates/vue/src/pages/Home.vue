<script setup lang="ts">
// The home page demonstrates every capability the studio expects the
// agent to carry into real work: token-driven styling, hard route
// transitions, and both media embeds.
</script>

<template>
  <h1 :style="{ fontFamily: 'var(--font-display)', fontSize: 'var(--text-xl)' }">
    Built on the design system
  </h1>
  <p>
    This scaffold carries the token contract, hard page transitions and the
    media embeds. Replace this copy with the real thing.
  </p>
  <Showreel src="/media/showreel.mp4" />
  <Model3D src="/models/model.glb" />
</template>

<script lang="ts">
import Showreel from "../lib/Showreel.vue";
import Model3D from "../lib/Model3D.vue";
export default { components: { Showreel, Model3D } };
</script>
