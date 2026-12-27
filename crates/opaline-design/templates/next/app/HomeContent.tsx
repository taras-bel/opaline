"use client";

// The page's CONTENT — router-free by design: page.tsx owns navigation,
// the content owns the layout.
import { Showreel, Model3D } from "../src/lib/media";

export default function HomeContent() {
  return (
    <>
      <h1 style={{ fontFamily: "var(--font-display)", fontSize: "var(--text-xl)" }}>
        Built on the design system
      </h1>
      <p>
        This scaffold carries the token contract, hard page transitions and the
        media embeds. Replace this copy with the real thing.
      </p>
      <Showreel src="/media/showreel.mp4" />
      <Model3D src="/models/model.glb" />
    </>
  );
}
