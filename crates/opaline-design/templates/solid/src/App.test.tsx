import { describe, expect, it } from "vitest";
import { render } from "@solidjs/testing-library";
import HomeContent from "./pages/HomeContent";

// The content component is router-free by design — the smoke test reads
// it directly, no router context needed. Route wiring and transitions
// are exercised in the browser, not here.
describe("home content", () => {
  it("renders on the token contract", () => {
    const { getByText, container } = render(() => <HomeContent />);
    expect(getByText(/Built on the design system/)).toBeTruthy();
    expect(container.innerHTML).toContain("var(--font-display)"), "token-driven styles";
  });
});
