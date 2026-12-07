import { describe, expect, it } from "vitest";
import {
  emptyBundle,
  formatRoles,
  newPolicy,
  newRoute,
  newUpstream,
  policyKindInfo,
} from "./types";

describe("portal helpers", () => {
  it("renders consumer roles as developer", () => {
    expect(formatRoles(["consumer", "viewer"])).toBe("developer, viewer");
    expect(formatRoles([])).toBe("");
  });

  it("starts from an empty bundle", () => {
    expect(emptyBundle()).toEqual({ routes: [], upstreams: [], policies: [] });
  });

  it("builds the default config for a policy kind", () => {
    expect(newPolicy("rate_limit").config).toEqual({ rps: 10 });
    expect(newPolicy("cors").config).toEqual({ allowOrigin: "*" });
  });

  it("creates upstreams and routes with generated ids", () => {
    expect(newUpstream().id).toMatch(/^upstream-/);
    expect(newUpstream().endpoints).toHaveLength(1);
    const route = newRoute("upstream-x");
    expect(route.id).toMatch(/^route-/);
    expect(route.upstream).toBe("upstream-x");
  });

  it("falls back to a generic description for unknown kinds", () => {
    expect(policyKindInfo("not-a-kind").label).toBeTruthy();
  });
});
