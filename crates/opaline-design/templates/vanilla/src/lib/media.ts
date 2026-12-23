// Media embeds as plain DOM: a rendered video (public/media/*.mp4) and a
// 3D model (public/models/*.glb, three.js lazily imported). Both degrade
// honestly when the asset is not there yet.
export function mountShowreel(host: HTMLElement, src: string): void {
  host.innerHTML = src
    ? `<video controls muted playsinline src="${src}"
         style="width:100%; max-width:640px; border-radius:var(--radius-md); background:var(--surface)"></video>
       <figcaption style="color:var(--muted); font-size:var(--text-sm)">Showreel</figcaption>`
    : `<p class="media-note">Video lands here — render it in the video studio, then copy it under public/media/.</p>`;
}

export async function mountModel3D(host: HTMLElement, src: string): Promise<void> {
  host.innerHTML = "";
  try {
    const THREE = await import("three");
    const width = host.clientWidth || 640;
    const height = 360;
    const renderer = new THREE.WebGLRenderer({ antialias: true });
    renderer.setSize(width, height);
    host.appendChild(renderer.domElement);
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
    if (src) {
      try {
        const { GLTFLoader } = await import("three/examples/jsm/loaders/GLTFLoader.js");
        const gltf = await new GLTFLoader().loadAsync(src);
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
  } catch {
    host.innerHTML = `<p class="media-note">3D embed unavailable in this browser.</p>`;
  }
}
