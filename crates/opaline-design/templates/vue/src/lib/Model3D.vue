<script setup lang="ts">
// three.js loads lazily; a missing .glb falls back to a procedural mesh
// so the embed proves itself before the real asset exists.
import { onMounted, onUnmounted, ref } from "vue";

const props = defineProps<{ src?: string }>();
const host = ref<HTMLDivElement | null>(null);

onMounted(async () => {
  if (!host.value) return;
  try {
    const THREE = await import("three");
    const width = host.value.clientWidth || 640;
    const height = 360;
    const renderer = new THREE.WebGLRenderer({ antialias: true });
    renderer.setSize(width, height);
    host.value.appendChild(renderer.domElement);
    const scene = new THREE.Scene();
    scene.background = new THREE.Color(
      getComputedStyle(document.documentElement).getPropertyValue("--surface").trim() || "#141416",
    );
    const camera = new THREE.PerspectiveCamera(55, width / height, 0.1, 100);
    camera.position.set(2.2, 1.6, 2.8);
    camera.lookAt(0, 0, 0);
    scene.add(new THREE.HemisphereLight(0xffffff, 0x444455, 1.1));
    const key = new THREE.DirectionalLight(0xffffff, 2.0);
    key.position.set(3, 4, 2);
    scene.add(key);
    let loaded = false;
    if (props.src) {
      try {
        const { GLTFLoader } = await import("three/examples/jsm/loaders/GLTFLoader.js");
        const gltf = await new GLTFLoader().loadAsync(props.src);
        scene.add(gltf.scene);
        loaded = true;
      } catch {
        // no asset yet — the stand-in proves the embed works
      }
    }
    if (!loaded) {
      scene.add(new THREE.Mesh(
        new THREE.IcosahedronGeometry(1, 1),
        new THREE.MeshStandardMaterial({ flatShading: true }),
      ));
    }
    let raf = 0;
    const tick = () => {
      scene.rotation.y += 0.004;
      renderer.render(scene, camera);
      raf = requestAnimationFrame(tick);
    };
    tick();
    onUnmounted(() => {
      cancelAnimationFrame(raf);
      renderer.dispose();
    });
  } catch {
    // WebGL unavailable — the caption stays honest
  }
});
</script>

<template>
  <figure :style="{ margin: 0, display: 'grid', gap: 'var(--space-2)' }">
    <div ref="host" :style="{ width: '100%', maxWidth: '640px', borderRadius: 'var(--radius-md)', overflow: 'hidden' }" />
    <figcaption :style="{ color: 'var(--muted)', fontSize: 'var(--text-sm)' }">
      3D embed — {{ src || "procedural stand-in" }}
    </figcaption>
  </figure>
</template>
