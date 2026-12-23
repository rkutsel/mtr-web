import { useState, type FormEvent } from "react";
import { Navigate, useLocation, useNavigate } from "react-router";
import { useLogin, useMe } from "../api/hooks";
import { Button } from "../components/ui/Button";
import { TextField } from "../components/ui/Fields";
import { Icon } from "../components/ui/Icon";
import { errorMessage } from "../components/ui/States";
import { useDocumentTitle } from "../hooks/useDocumentTitle";

function redirectTarget(state: unknown): string {
  const from = (state as { from?: unknown } | null)?.from;
  return typeof from === "string" && from.startsWith("/") && !from.startsWith("//") && from !== "/login" ? from : "/";
}

/** Username/password sign-in. Already-authenticated visitors are sent on to the app. */
export function LoginPage() {
  useDocumentTitle("Sign in");
  const me = useMe();
  const login = useLogin();
  const navigate = useNavigate();
  const location = useLocation();
  const [username, setUsername] = useState("");
  const [password, setPassword] = useState("");

  if (me.data) return <Navigate to={redirectTarget(location.state)} replace />;

  function submit(e: FormEvent) {
    e.preventDefault();
    if (login.isPending) return;
    login.mutate(
      { username: username.trim(), password },
      { onSuccess: () => navigate(redirectTarget(location.state), { replace: true }) },
    );
  }

  return (
    <main className="flex min-h-full items-center justify-center bg-bg px-4 py-10">
      <div className="w-full max-w-sm">
        <div className="mb-6 flex items-center justify-center gap-2">
          <span className="flex size-9 items-center justify-center rounded-lg bg-accent text-accent-fg">
            <Icon name="flap" size={20} />
          </span>
          <span className="text-xl font-semibold tracking-tight">mtrapp</span>
        </div>
        <form onSubmit={submit} className="flex flex-col gap-4 rounded-xl border border-line bg-surface p-6 shadow-card" aria-labelledby="login-title">
          <div>
            <h1 id="login-title" className="text-lg font-semibold">
              Sign in
            </h1>
            <p className="text-sm text-muted">Continue to your network path monitor.</p>
          </div>
          <TextField
            label="Username"
            name="username"
            autoComplete="username"
            autoFocus
            required
            value={username}
            onChange={(e) => setUsername(e.target.value)}
          />
          <TextField
            label="Password"
            name="password"
            type="password"
            autoComplete="current-password"
            required
            value={password}
            onChange={(e) => setPassword(e.target.value)}
          />
          {login.isError ? (
            <p role="alert" className="rounded-md bg-bad-soft px-3 py-2 text-sm text-bad">
              {errorMessage(login.error)}
            </p>
          ) : null}
          <Button type="submit" variant="primary" loading={login.isPending} disabled={!username.trim() || !password}>
            Sign in
          </Button>
        </form>
      </div>
    </main>
  );
}
