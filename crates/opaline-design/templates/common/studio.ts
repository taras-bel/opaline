// The studio hook — the verification surface the design harness reads.
// Same contract as the single-file prototypes (`window.__ostudio`), moved
// into the app entry so compiled projects stay verifiable.
export function installStudioHook(systemId: string): void {
  (window as unknown as Record<string, unknown>).__ostudio = {
    system: systemId,
    stack: true,
    getState: () => ({
      ready: document.readyState,
      title: document.title,
    }),
    runSelfTests: () => {
      const out: Record<string, boolean> = {};
      out["tokens-imported"] =
        !!getComputedStyle(document.documentElement).getPropertyValue("--accent");
      out["no-horizontal-overflow"] =
        document.documentElement.scrollWidth <= window.innerWidth + 1;
      out["hook-installed"] = true;
      return out;
    },
  };
}
