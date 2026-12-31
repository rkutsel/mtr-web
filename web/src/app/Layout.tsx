import { useQueryClient } from "@tanstack/react-query";
import { Suspense, useEffect, useState } from "react";
import { NavLink, Outlet, useLocation, useNavigate } from "react-router";
import { startFleetEvents } from "../api/events";
import { useLogout, useMe } from "../api/hooks";
import { PasswordDialog } from "../components/PasswordDialog";
import { Button, IconButton } from "../components/ui/Button";
import type { Role } from "../api/types";
import { cx } from "../components/ui/cx";
import { Icon, type IconName } from "../components/ui/Icon";
import { SkeletonRows } from "../components/ui/Skeleton";
import { LiveIndicator, UpdatesBanner } from "./LiveStatus";
import { hasRole } from "../lib/roles";
import { applyTheme, nextTheme, readStoredTheme, type ThemeChoice } from "../lib/theme";

const NAV: { to: string; label: string; icon: IconName; end?: boolean; min?: Role }[] = [
  { to: "/", label: "Overview", icon: "overview", end: true },
  { to: "/agents", label: "Agents", icon: "agents" },
  { to: "/targets", label: "Targets", icon: "targets" },
  { to: "/changes", label: "Route changes", icon: "changes" },
  { to: "/mtr", label: "Live MTR", icon: "mtr", min: "operator" },
  { to: "/users", label: "Users", icon: "users", min: "admin" },
  { to: "/audit", label: "Audit log", icon: "audit", min: "admin" },
];

const THEME_META: Record<ThemeChoice, { icon: IconName; label: string }> = {
  system: { icon: "system", label: "System theme" },
  light: { icon: "sun", label: "Light theme" },
  dark: { icon: "moon", label: "Dark theme" },
};

function ThemeToggle() {
  const [choice, setChoice] = useState<ThemeChoice>(readStoredTheme);
  const meta = THEME_META[choice];
  return (
    <IconButton
      label={`${meta.label} (click to change)`}
      icon={meta.icon}
      onClick={() => {
        const next = nextTheme(choice);
        applyTheme(next);
        setChoice(next);
      }}
    />
  );
}

/** The authenticated shell: left navigation (a drawer below `md`), header and page outlet. */
export function Layout() {
  const qc = useQueryClient();
  const me = useMe();
  const logout = useLogout();
  const navigate = useNavigate();
  const location = useLocation();
  // The drawer is tied to the pathname it was opened on, so navigating closes it without an effect.
  const [openedAt, setOpenedAt] = useState<string | null>(null);
  const [changingPassword, setChangingPassword] = useState(false);
  const navOpen = openedAt === location.pathname;
  const setNavOpen = (open: boolean) => setOpenedAt(open ? location.pathname : null);

  useEffect(() => startFleetEvents(qc), [qc]);

  // Close the drawer on Escape.
  useEffect(() => {
    if (!navOpen) return;
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") setOpenedAt(null);
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [navOpen]);

  return (
    <div className="flex h-full">
      {navOpen ? <div className="fixed inset-0 z-30 bg-[var(--overlay)] md:hidden" onClick={() => setNavOpen(false)} aria-hidden="true" /> : null}
      <aside
        id="main-nav"
        className={cx(
          "fixed inset-y-0 left-0 z-40 flex w-60 flex-col border-r border-line bg-surface transition-transform md:static md:translate-x-0",
          navOpen ? "translate-x-0" : "-translate-x-full",
        )}
      >
        <div className="flex h-14 items-center gap-2 border-b border-line px-4">
          <span className="flex size-7 items-center justify-center rounded-md bg-accent text-accent-fg">
            <Icon name="flap" size={16} />
          </span>
          <span className="text-[15px] font-semibold tracking-tight">mtrapp</span>
        </div>
        <nav aria-label="Main" className="flex-1 overflow-y-auto p-2">
          <ul className="flex flex-col gap-0.5">
            {NAV.filter((item) => !item.min || hasRole(me.data?.role, item.min)).map((item) => (
              <li key={item.to}>
                <NavLink
                  to={item.to}
                  end={item.end}
                  className={({ isActive }) =>
                    cx(
                      "flex h-9 items-center gap-2.5 rounded-md px-3 text-sm font-medium transition-colors",
                      isActive ? "bg-accent-soft text-accent" : "text-muted hover:bg-surface-2 hover:text-fg",
                    )
                  }
                >
                  <Icon name={item.icon} size={17} />
                  {item.label}
                </NavLink>
              </li>
            ))}
          </ul>
        </nav>
        <div className="border-t border-line p-3 text-xs text-muted">
          <div className="mb-2 truncate" title={me.data?.username}>
            Signed in as <span className="font-medium text-fg">{me.data?.username ?? "…"}</span>
            {me.data ? ` (${me.data.role})` : null}
          </div>
          <Button size="sm" className="mb-2 w-full" onClick={() => setChangingPassword(true)}>
            Change password
          </Button>
          <Button
            size="sm"
            icon="logout"
            className="w-full"
            loading={logout.isPending}
            onClick={() => logout.mutate(undefined, { onSettled: () => navigate("/login", { replace: true }) })}
          >
            Sign out
          </Button>
        </div>
      </aside>
      <PasswordDialog open={changingPassword} onClose={() => setChangingPassword(false)} username={me.data?.username ?? ""} />

      <div className="flex min-w-0 flex-1 flex-col">
        <header className="flex h-14 shrink-0 items-center gap-2 border-b border-line bg-surface px-3 md:px-6">
          <IconButton
            label={navOpen ? "Close navigation" : "Open navigation"}
            icon={navOpen ? "close" : "menu"}
            className="md:hidden"
            aria-expanded={navOpen}
            aria-controls="main-nav"
            onClick={() => setNavOpen(!navOpen)}
          />
          <div className="flex-1" />
          <LiveIndicator />
          <ThemeToggle />
        </header>
        <UpdatesBanner />
        <main id="main" className="min-h-0 flex-1 overflow-y-auto">
          <div className="mx-auto w-full max-w-[1400px] px-4 py-5 md:px-6 md:py-6">
            <Suspense
              fallback={
                <div aria-busy="true" aria-label="Loading page">
                  <SkeletonRows rows={6} />
                </div>
              }
            >
              <Outlet />
            </Suspense>
          </div>
        </main>
      </div>
    </div>
  );
}
