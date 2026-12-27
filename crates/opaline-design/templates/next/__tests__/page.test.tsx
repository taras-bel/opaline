import { describe, expect, it } from "vitest";
import { render } from "@testing-library/react";
import HomeContent from "../app/HomeContent";

// The content component is router-free by design — the smoke test reads
// it directly; next/navigation lives in page.tsx, exercised by the
// browser run.
describe("home content", () => {
  it("renders on the token contract", () => {
    const { getByText } = render(<HomeContent />);
    expect(getByText(/Built on the design system/)).toBeTruthy();
  });
});
