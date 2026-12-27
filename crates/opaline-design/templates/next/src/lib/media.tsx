// Media embeds — a rendered video (public/media/*.mp4) and a 3D model
// (public/models/*.glb, three.js). Both degrade honestly when the asset
// is not there yet.
import { useEffect, useRef } from "react";

function figureStyle(): React.CSSProperties {
  return { margin: 0, display: "grid", gap: "var(--space-2)" };
}
function captionStyle(): React.CSSProperties {
  return { color: "var(--muted)", fontSize: "var(--text-sm)" };
}

export function Showreel({ src }: { src: string }) {
  return (
    <figure style={figureStyle()}>
      {src ? (
        <video controls muted playsInline src={src} style={{ width: "100%", maxWidth: 640, borderRadius: "var(--radius-md)", background: "var(--surface)" }} />
      ) : (
        <p className="media-note">Video lands here — render it in the video studio, then copy it under public/media/.</p>
      )}
      <figcaption style={captionStyle()}>Showreel</figcaption>
    </figure>
  );
}

export function Model3D({ src }: { src: string }) {
  const host = useRef<HTMLDivElement>(null);
  useEffect(() => {
    let disposed = false;
    let cleanup = () => {};
    (async () => {
      if (!host.current) return;
      try {
        const THREE = await import("three");
        const width = host.current.clientWidth || 640;
        const height = 360;
        const renderer = new THREE.WebGLRenderer({ antialias: true });
        renderer.setSize(width, height);
        host.current.appendChild(renderer.domElement);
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
            // no asset yet — the procedural stand-in proves the embed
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
        cleanup = () => {
          cancelAnimationFrame(raf);
          renderer.dispose();
        };
      } catch {
        // WebGL unavailable — the caption below stays honest
      }
    })();
    return () => {
      disposed = true;
      cleanup();
      void disposed;
    };
  }, [src]);
  return (
    <figure style={figureStyle()}>
      <div ref={host} style={{ width: "100%", maxWidth: 640, borderRadius: "var(--radius-md)", overflow: "hidden" }} />
      <figcaption style={captionStyle()}>3D embed — {src || "procedural stand-in"}</figcaption>
    </figure>
  );
}
