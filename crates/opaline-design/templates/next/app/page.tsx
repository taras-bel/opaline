"use client";

import Link from "next/link";
import { useRouter } from "next/navigation";
import { navigateWithTransition } from "../src/lib/transitions";
import HomeContent from "./HomeContent";

// The route component: navigation wiring around the content.
export default function Home() {
  const router = useRouter();
  const goAbout = (e: React.MouseEvent) => {
    e.preventDefault();
    navigateWithTransition(() => router.push("/about"), "cut");
  };
  return (
    <main className="page">
      <nav className="nav">
        <Link href="/">Home</Link>
        <Link href="/about" onClick={goAbout}>About (hard cut)</Link>
      </nav>
      <HomeContent />
    </main>
  );
}
