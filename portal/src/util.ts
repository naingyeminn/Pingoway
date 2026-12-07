/** Lowercase DNS label, matching the control plane's name validation. */
export function isDnsLabel(value: string): boolean {
  return (
    value.length > 0 &&
    value.length <= 63 &&
    !value.startsWith("-") &&
    !value.endsWith("-") &&
    /^[a-z0-9-]+$/.test(value)
  );
}
