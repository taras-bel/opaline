// The page's CONTENT — router-free by design: the entry owns route
// wiring and navigation, the content owns the layout. That split is what
// makes the page testable without router context and reusable across
// routes.
import { Showreel, Model3D } from "../lib/media";

export default function HomeContent() {
  return (
    <>
      <h1 style={{ "font-family": "var(--font-display)", "font-size": "var(--text-xl)" }}>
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
