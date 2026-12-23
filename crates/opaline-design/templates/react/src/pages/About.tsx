import { Link, useNavigate } from "react-router-dom";
import { navigateWithTransition } from "../lib/transitions";

export default function About() {
  const navigate = useNavigate();
  const goHome = (e: React.MouseEvent) => {
    e.preventDefault();
    navigateWithTransition(() => navigate("/"), "cut");
  };
  return (
    <main className="page">
      <nav className="nav">
        <Link to="/">Home</Link>
        <Link to="/about">About</Link>
      </nav>
      <h1 style={{ fontFamily: "var(--font-display)", fontSize: "var(--text-lg)" }}>About</h1>
      <p>The second route exists so transitions have somewhere to go.</p>
      <button className="btn-soft" onClick={goHome}>Back with a cut</button>
    </main>
  );
}
