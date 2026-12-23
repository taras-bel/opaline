import { A, useNavigate } from "@solidjs/router";
import { navigateWithTransition } from "../lib/transitions";

export default function About() {
  const navigate = useNavigate();
  const goHome = () => navigateWithTransition(() => navigate("/"), "cut");
  return (
    <main class="page">
      <nav class="nav">
        <A href="/">Home</A>
        <A href="/about" end>About</A>
      </nav>
      <h1 style={{ "font-family": "var(--font-display)", "font-size": "var(--text-lg)" }}>
        About
      </h1>
      <p>The second route exists so transitions have somewhere to go.</p>
      <button class="btn-soft" onClick={goHome}>
        Back with a cut
      </button>
    </main>
  );
}
