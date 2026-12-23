import { describe, expect, it } from "vitest";
import { render } from "@testing-library/react";
import HomeContent from "./pages/HomeContent";

// The content component is router-free by design — the smoke test reads
// it directly; route wiring is exercised in the browser.
describe("home content", () => {
  it("renders on the token contract", () => {
    const { getByText } = render(<HomeContent />);
    expect(getByText(/Built on the design system/)).toBeTruthy();
  });
});
