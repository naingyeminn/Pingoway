import { describe, expect, it } from "vitest";
import { ApiError, describeError } from "./errors";

function apiError(
  status: number,
  code: string,
  message: string,
  details?: unknown,
): ApiError {
  const error = new ApiError(message);
  error.status = status;
  error.code = code;
  error.details = details;
  return error;
}

describe("describeError", () => {
  it("formats API errors", () => {
    expect(describeError(apiError(409, "conflict", "already exists"))).toBe(
      "409 conflict: already exists",
    );
  });

  it("expands validation details only when asked", () => {
    const err = apiError(422, "invalid_spec", "the spec has validation errors", {
      errors: [{ path: "routes[0].upstream", message: "unknown upstream" }],
    });
    expect(describeError(err, { expandDetails: true })).toBe(
      "routes[0].upstream: unknown upstream",
    );
    expect(describeError(err)).toBe(
      "422 invalid_spec: the spec has validation errors",
    );
  });

  it("uses the console-specific hint for 401", () => {
    expect(
      describeError(apiError(401, "unauthorized", "nope"), {
        unauthorizedHint: "sign in",
      }),
    ).toBe("sign in");
  });

  it("passes through plain errors", () => {
    expect(describeError(new Error("boom"))).toBe("boom");
    expect(describeError("text")).toBe("text");
  });
});
