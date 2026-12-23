"use client";

import Link from "next/link";
import { useRouter } from "next/navigation";
import { navigateWithTransition } from "../../src/lib/transitions";

export default function About() {
  const router = useRouter();
  const goHome = (e: React.MouseEvent) => {
    e.preventDefault();
    navigateWithTransition(() => router.push("/"), "cut");
  };
  return (
    <main className="page">
      <nav className="nav">
        <Link href="/">Home</Link>
        <Link href="/about">About</Link>
      </nav>
      <h1 style={{ fontFamily: "var(--font-display)", fontSize: "var(--text-lg)" }}>About</h1>
      <p>The second route exists so transitions have somewhere to go.</p>
      <button className="btn-soft" onClick={goHome}>Back with a cut</button>
    </main>
  );
}
