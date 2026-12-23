import { Link, useNavigate } from "react-router-dom";
import { navigateWithTransition } from "../lib/transitions";
import HomeContent from "./HomeContent";

export default function Home() {
  const navigate = useNavigate();
  const goAbout = (e: React.MouseEvent) => {
    e.preventDefault();
    navigateWithTransition(() => navigate("/about"), "cut");
  };
  return (
    <main className="page">
      <nav className="nav">
        <Link to="/">Home</Link>
        <Link to="/about" onClick={goAbout}>About (hard cut)</Link>
      </nav>
      <HomeContent />
    </main>
  );
}
