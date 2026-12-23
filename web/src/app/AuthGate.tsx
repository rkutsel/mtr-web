import { Navigate, Outlet, useLocation } from "react-router";
import { ApiError } from "../api/client";
import { useMe } from "../api/hooks";
import { Button } from "../components/ui/Button";
import { errorMessage } from "../components/ui/States";
import { Skeleton } from "../components/ui/Skeleton";

/** Renders child routes only for an authenticated session; otherwise redirects to /login. */
export function AuthGate() {
  const me = useMe();
  const location = useLocation();

  if (me.isPending) {
    return (
      <div className="flex h-full items-center justify-center" role="status" aria-label="Loading">
        <Skeleton className="h-8 w-40" />
      </div>
    );
  }
  if (me.isError) {
    if (me.error instanceof ApiError && me.error.isUnauthorized) {
      return <Navigate to="/login" replace state={{ from: location.pathname + location.search }} />;
    }
    return (
      <div role="alert" className="mx-auto flex h-full max-w-md flex-col items-center justify-center gap-3 p-6 text-center">
        <h1 className="text-lg font-semibold">Cannot reach the server</h1>
        <p className="text-sm text-muted">{errorMessage(me.error)}</p>
        <Button variant="primary" onClick={() => void me.refetch()}>
          Try again
        </Button>
      </div>
    );
  }
  return <Outlet />;
}
