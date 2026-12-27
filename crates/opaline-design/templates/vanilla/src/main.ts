/* Vanilla entry: the DOM is built by hand, but the contract is identical —
   tokens first, studio hook before paint, hard transitions between views. */
import "./tokens.css";
import "./app.css";
import { installStudioHook } from "./lib/studio";
import { navigateWithTransition } from "./lib/transitions";
import { mountShowreel, mountModel3D } from "./lib/media";

installStudioHook("{{SYSTEM_ID}}");

export function buildNav(current: string): string {
  const link = (href: string, label: string) =>
    `<a href="${href}" class="${current === href ? "active" : ""}">${label}</a>`;
  return `<nav class="nav">${link("/", "Home")}${link("/about", "About")}</nav>`;
}

export function homeHtml(): string {
  return `
    ${buildNav("/")}
    <h1 style="font-family: var(--font-display); font-size: var(--text-xl)">
      Built on the design system
    </h1>
    <p>
      This scaffold carries the token contract, hard page transitions and the
      media embeds. Replace this copy with the real thing.
    </p>
    <figure id="showreel" style="margin:0; display:grid; gap: var(--space-2)"></figure>
    <figure id="model3d" style="margin:0; display:grid; gap: var(--space-2)"></figure>
  `;
}

export function aboutHtml(): string {
  return `
    ${buildNav("/about")}
    <h1 style="font-family: var(--font-display); font-size: var(--text-lg)">About</h1>
    <p>The second route exists so transitions have somewhere to go.</p>
  `;
}

let route = "/";

function render(app: HTMLElement): void {
  app.innerHTML = route === "/" ? homeHtml() : aboutHtml();
  if (route === "/") {
    mountShowreel(app.querySelector("#showreel")!, "/media/showreel.mp4");
    mountModel3D(app.querySelector("#model3d")!, "/models/model.glb");
  }
  app.querySelectorAll<HTMLAnchorElement>(".nav a").forEach((a) => {
    a.addEventListener("click", (e) => {
      e.preventDefault();
      const target = a.getAttribute("href")!;
      navigateWithTransition(() => {
        route = target;
        render(app);
      }, "cut");
    });
  });
}

// Auto-run only when the mount point exists — importing this module in
// tests must not require a DOM tree.
export function boot(): void {
  const app = document.getElementById("app");
  if (app) render(app);
}

boot();
