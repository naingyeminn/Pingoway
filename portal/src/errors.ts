/** One error shape for the whole API surface (see control-plane `error.rs`). */
export class ApiError extends Error {
  status = 0;
  code?: string;
  details?: unknown;
}

type ValidationDetails = {
  errors?: Array<{ path: string; message: string }>;
};

export type DescribeErrorOptions = {
  /** Message to show for a 401, tuned per console. */
  unauthorizedHint?: string;
  /** Expand 422 validation details to one `path: message` line each. */
  expandDetails?: boolean;
};

/**
 * Human-readable message for anything a handler might throw.
 *
 * Each console adds the hints that make sense to it: the publisher console
 * explains where the token field is, the developer console expands validation
 * details, and the admin console stays terse.
 */
export function describeError(
  err: unknown,
  options: DescribeErrorOptions = {},
): string {
  if (err instanceof ApiError) {
    if (err.status === 401 && options.unauthorizedHint) {
      return options.unauthorizedHint;
    }
    if (options.expandDetails) {
      const details = err.details as ValidationDetails | undefined;
      if (details?.errors?.length) {
        return details.errors
          .map((issue) => `${issue.path}: ${issue.message}`)
          .join("\n");
      }
    }
    return `${err.status} ${err.code ?? ""}: ${err.message}`.trim();
  }
  return err instanceof Error ? err.message : String(err);
}

/**
 * Read `?login_error=...` and strip it from the URL so the message does not
 * survive a reload or get copied into a shared link.
 */
export function readLoginError(): string {
  if (typeof window === "undefined") return "";
  const params = new URLSearchParams(window.location.search);
  const value = params.get("login_error") ?? "";
  if (value) {
    params.delete("login_error");
    const query = params.toString();
    window.history.replaceState(
      {},
      "",
      `${window.location.pathname}${query ? `?${query}` : ""}`,
    );
  }
  return value;
}
