import { describe, expect, it } from "vitest";
import { render } from "@testing-library/vue";
import Home from "./pages/Home.vue";

describe("home page", () => {
  it("renders on the token contract", () => {
    const { getByText } = render(Home);
    expect(getByText(/Built on the design system/)).toBeTruthy();
  });
});
