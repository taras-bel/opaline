import { describe, expect, it } from "vitest";
import { buildNav, homeHtml } from "./main";

// Pure-DOM smoke tests: the markup builders are deterministic functions,
// so the token-driven structure is assertable without a browser.
describe("home markup", () => {
  it("nav marks the current route", () => {
    expect(buildNav("/")).toContain('class="active"');
    expect(buildNav("/about")).toContain('class="active"'), "the current route is marked";
  });
  it("home carries the token references", () => {
    expect(homeHtml()).toContain("var(--font-display)");
  });
});
