/** Limits of a new password; the server enforces the same ones. */
const MIN_CHARS = 12;
const MAX_CHARS = 256;

export type PasswordErrors = { current?: string; next?: string; repeat?: string };

/** Problems with a password change, by field. Empty when it can be sent. */
export function checkNewPassword(current: string, next: string, repeat: string): PasswordErrors {
  const errors: PasswordErrors = {};
  const length = [...next].length;
  if (current === "") errors.current = "Enter your current password.";
  if (length < MIN_CHARS) errors.next = `Use at least ${MIN_CHARS} characters.`;
  else if (length > MAX_CHARS) errors.next = `Use at most ${MAX_CHARS} characters.`;
  else if (next === current) errors.next = "Choose a password that differs from the current one.";
  if (repeat !== next) errors.repeat = "The passwords do not match.";
  return errors;
}
