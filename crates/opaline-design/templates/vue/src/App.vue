<script setup lang="ts">
import { RouterLink, RouterView, useRouter } from "vue-router";
import { navigateWithTransition } from "./lib/transitions";

const router = useRouter();
function go(path: string, e: MouseEvent) {
  e.preventDefault();
  navigateWithTransition(() => router.push(path), "cut");
}
</script>

<template>
  <main class="page">
    <nav class="nav">
      <RouterLink to="/" @click="go('/', $event)">Home</RouterLink>
      <RouterLink to="/about" @click="go('/about', $event)">About (hard cut)</RouterLink>
    </nav>
    <RouterView />
  </main>
</template>
