import { lazy } from "react";
import { Navigate, Route, Routes } from "react-router";
import { Toaster } from "../components/ui/Toaster";
import { AgentDetailPage } from "../pages/AgentDetailPage";
import { AgentsPage } from "../pages/AgentsPage";
import { AuditPage } from "../pages/AuditPage";
import { ChangesPage } from "../pages/ChangesPage";
import { LiveMtrPage } from "../pages/LiveMtrPage";
import { LoginPage } from "../pages/LoginPage";
import { NotFoundPage } from "../pages/NotFoundPage";
import { TargetDetailPage } from "../pages/TargetDetailPage";
import { TargetsPage } from "../pages/TargetsPage";
import { UsersPage } from "../pages/UsersPage";
import { AuthGate } from "./AuthGate";
import { Layout } from "./Layout";

// The map, hop graph and chart libraries are large; load them with their pages.
const OverviewPage = lazy(() => import("../pages/OverviewPage").then((m) => ({ default: m.OverviewPage })));
const PathViewPage = lazy(() => import("../pages/PathViewPage").then((m) => ({ default: m.PathViewPage })));

export function App() {
  return (
    <>
      <Routes>
        <Route path="/login" element={<LoginPage />} />
        <Route element={<AuthGate />}>
          <Route element={<Layout />}>
            <Route index element={<OverviewPage />} />
            <Route path="agents" element={<AgentsPage />} />
            <Route path="agents/:id" element={<AgentDetailPage />} />
            <Route path="targets" element={<TargetsPage />} />
            <Route path="targets/:id" element={<TargetDetailPage />} />
            <Route path="paths/:agentId/:targetId" element={<PathViewPage />} />
            <Route path="mtr" element={<LiveMtrPage />} />
            <Route path="changes" element={<ChangesPage />} />
            <Route path="users" element={<UsersPage />} />
            <Route path="audit" element={<AuditPage />} />
            <Route path="overview" element={<Navigate to="/" replace />} />
            <Route path="*" element={<NotFoundPage />} />
          </Route>
        </Route>
      </Routes>
      <Toaster />
    </>
  );
}
