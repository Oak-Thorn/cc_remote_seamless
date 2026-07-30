import { describe, it, expect } from "vitest";
import { sessionName } from "../sessionName";

describe("sessionName", () => {
  it("shows index, last path segment, and agent for a normal working dir", () => {
    const result = sessionName({ id: "abc", agent: "claude", workingDir: "/Users/dev/my-project", index: 3 });
    expect(result).toBe("#3 my-project [claude]");
  });

  it("falls back to ~ when workingDir is null", () => {
    const result = sessionName({ id: "abc", agent: "claude", workingDir: null, index: 1 });
    expect(result).toBe("#1 ~ [claude]");
  });

  it("falls back to ~ when workingDir has a trailing slash (split(\"/\").pop() yields empty string)", () => {
    const result = sessionName({ id: "abc", agent: "claude", workingDir: "/Users/dev/my-project/", index: 2 });
    expect(result).toBe("#2 ~ [claude]");
  });

  it("leads the string with the index", () => {
    const result = sessionName({ id: "abc", agent: "pi", workingDir: "/tmp", index: 42 });
    expect(result.startsWith("#42 ")).toBe(true);
  });
});
