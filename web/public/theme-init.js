// Applies the stored theme before first paint to avoid a flash. A separate file
// because the server's Content-Security-Policy forbids inline scripts. The key
// is THEME_KEY in src/lib/theme.ts.
try {
  const t = globalThis.localStorage.getItem("mtr-theme");
  if (t === "light" || t === "dark") globalThis.document.documentElement.dataset.theme = t;
} catch {
  // Storage is blocked: follow the system theme.
}
