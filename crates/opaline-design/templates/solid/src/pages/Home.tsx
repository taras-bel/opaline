import { A, useNavigate } from "@solidjs/router";
import { navigateWithTransition } from "../lib/transitions";
import HomeContent from "./HomeContent";

// The route component: navigation wiring around the content. The hard
// cut on navigation is the design system's motion signature.
export default function Home() {
  const navigate = useNavigate();
  const goAbout = () => navigateWithTransition(() => navigate("/about"), "cut");
  return (
    <main class="page">
      <nav class="nav">
        <A href="/" end>Home</A>
        <A href="/about" onClick={goAbout}>About (hard cut)</A>
      </nav>
      <HomeContent />
    </main>
  );
}
