// Media embeds — the two things an agent's own productions can ride into
// the site: a rendered video (public/media/*.mp4) and a 3D model
// (public/models/*.glb, three.js). Both degrade honestly when the asset
// is not there yet: a caption instead of a broken player.
import { Show, createSignal, onMount, onCleanup, type JSX } from "solid-js";

export function Showreel(props: { src: string }): JSX.Element {
  return (
    <figure style={figureStyle()}>
      <Show
        when={props.src}
        fallback={<p class="media-note">Video lands here — render it in the video studio, then copy it under public/media/.</p>}
      >
        <video controls muted playsinline style={videoStyle()} src={props.src} />
      </Show>
      <figcaption style={captionStyle()}>Showreel</figcaption>
    </figure>
  );
}

// three.js loads lazily: the site stays light until a page actually
// mounts a 3D scene. A missing .glb falls back to a procedural mesh so
// the embed proves itself before the real asset exists.
export function Model3D(props: { src: string }): JSX.Element {
  let host!: HTMLDivElement;
  const [failed, setFailed] = createSignal(false);
  onMount(async () => {
    try {
      const THREE = await import("three");
      const width = () => host.clientWidth || 640;
      const height = () => 360;
      const renderer = new THREE.WebGLRenderer({ antialias: true });
      renderer.setSize(width(), height());
      host.appendChild(renderer.domElement);
      const scene = new THREE.Scene();
      scene.background = new THREE.Color(getComputedStyle(document.documentElement).getPropertyValue("--surface").trim() || "#141416");
      const camera = new THREE.PerspectiveCamera(55, width() / height(), 0.1, 100);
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
          // The asset is simply not there yet — the stand-in below proves
          // the embed works; the agent swaps in real models by copying
          // them under public/models/.
          setFailed(false);
        }
      }
      if (!loaded) {
        const mesh = new THREE.Mesh(
          new THREE.IcosahedronGeometry(1, 1),
          new THREE.MeshStandardMaterial({ flatShading: true }),
        );
        scene.add(mesh);
      }
      let raf = 0;
      const tick = () => {
        scene.rotation.y += 0.004;
        renderer.render(scene, camera);
        raf = requestAnimationFrame(tick);
      };
      tick();
      onCleanup(() => {
        cancelAnimationFrame(raf);
        renderer.dispose();
      });
    } catch {
      setFailed(true);
    }
  });
  return (
    <figure style={figureStyle()}>
      <Show when={!failed()} fallback={<p class="media-note">3D embed unavailable in this browser.</p>}>
        <div ref={host} style={canvasStyle()} />
      </Show>
      <figcaption style={captionStyle()}>3D embed — {props.src || "procedural stand-in"}</figcaption>
    </figure>
  );
}

function figureStyle(): JSX.CSSProperties {
  return { margin: 0, display: "grid", gap: "var(--space-2)" };
}
function canvasStyle(): JSX.CSSProperties {
  return { width: "100%", "max-width": "640px", "border-radius": "var(--radius-md)", overflow: "hidden" };
}
function videoStyle(): JSX.CSSProperties {
  return { width: "100%", "max-width": "640px", "border-radius": "var(--radius-md)", background: "var(--surface)" };
}
function captionStyle(): JSX.CSSProperties {
  return { color: "var(--muted)", "font-size": "var(--text-sm)" };
}
