/**
 * react-query hooks for the REST API. Query keys are centralised in {@link keys}
 * so the live-event layer (`events.ts`) can update or invalidate caches precisely.
 */
import {
  keepPreviousData,
  useInfiniteQuery,
  useMutation,
  useQuery,
  useQueryClient,
  type QueryClient,
  type UseQueryOptions,
} from "@tanstack/react-query";
import { api } from "./client";
import type {
  Agent,
  AgentPatch,
  AuditPage,
  AuditQuery,
  CreatedUser,
  CreatedEnrollmentToken,
  CreateEnrollmentTokenRequest,
  EnrollmentToken,
  LoginRequest,
  PasswordChange,
  Me,
  NewUser,
  Overview,
  PathInfo,
  PathsQuery,
  RouteChange,
  RouteChangesQuery,
  Role,
  RunsQuery,
  RunsResponse,
  SeriesPoint,
  SeriesResponse,
  Settings,
  StartMtrRequest,
  StartMtrResponse,
  Target,
  TargetInput,
  User,
  UserPatch,
} from "./types";
import { hasRole } from "../lib/roles";
import { rangeSince, type RangeKey } from "../lib/series";

export const keys = {
  me: ["me"] as const,
  users: ["users"] as const,
  audit: (query: AuditQuery) => ["audit", query] as const,
  settings: ["settings"] as const,
  overview: ["overview"] as const,
  agents: ["agents"] as const,
  agent: (id: string) => ["agents", id] as const,
  tokens: ["enrollment-tokens"] as const,
  targets: ["targets"] as const,
  target: (id: string) => ["targets", id] as const,
  changesAll: ["route-changes"] as const,
  changes: (q: RouteChangesQuery) => ["route-changes", q] as const,
  seriesAll: ["series"] as const,
  seriesPair: (agentId: string, targetId: string) => ["series", agentId, targetId] as const,
  series: (agentId: string, targetId: string, range: RangeKey) => ["series", agentId, targetId, range] as const,
  latest: (agentId: string, targetId: string) => ["latest", agentId, targetId] as const,
  paths: (agentId: string, targetId: string, since?: string, limit?: number) =>
    ["paths", agentId, targetId, since ?? null, limit ?? null] as const,
  runs: (agentId: string, q: RunsQuery) => ["runs", agentId, q] as const,
};

// ---------------------------------------------------------------- auth

/** The current user, or an ApiError(401). Never triggers the global redirect. */
export function useMe() {
  return useQuery({
    queryKey: keys.me,
    queryFn: () => api.get<Me>("/auth/me", undefined, { skipUnauthorizedHandler: true }),
    retry: false,
    staleTime: 5 * 60_000,
  });
}

/** Whether the signed-in user has at least this role. Only hides controls; the server decides. */
export function useCan(min: Role): boolean {
  return hasRole(useMe().data?.role, min);
}

export function useLogin() {
  const qc = useQueryClient();
  return useMutation({
    mutationFn: (body: LoginRequest) => api.post<Me>("/auth/login", body, { skipUnauthorizedHandler: true }),
    onSuccess: (me) => qc.setQueryData(keys.me, me),
    meta: { silent: true },
  });
}

export function useLogout() {
  const qc = useQueryClient();
  return useMutation({
    mutationFn: () => api.post<void>("/auth/logout"),
    onSettled: () => {
      qc.clear();
    },
  });
}

/** The server ends all of the user's sessions and gives this browser a new one. */
export function useChangePassword() {
  return useMutation({
    mutationFn: (body: PasswordChange) => api.post<void>("/auth/password", body),
    meta: { silent: true },
  });
}

// ---------------------------------------------------------------- users (admins)

export function useUsers(enabled: boolean) {
  return useQuery({ queryKey: keys.users, queryFn: () => api.get<User[]>("/users"), enabled });
}

export function useCreateUser() {
  const qc = useQueryClient();
  return useMutation({
    mutationFn: (body: NewUser) => api.post<CreatedUser>("/users", body),
    onSuccess: () => void qc.invalidateQueries({ queryKey: keys.users }),
    meta: { silent: true },
  });
}

export function useUpdateUser() {
  const qc = useQueryClient();
  return useMutation({
    mutationFn: ({ id, patch }: { id: string; patch: UserPatch }) => api.patch<User>(`/users/${id}`, patch),
    onSettled: () => void qc.invalidateQueries({ queryKey: keys.users }),
  });
}

export function useResetUserPassword() {
  return useMutation({ mutationFn: (id: string) => api.post<{ password: string }>(`/users/${id}/password`) });
}

/** The audit log, newest first, one page at a time. Always fetched anew when opened. */
export function useAudit(query: AuditQuery, enabled: boolean) {
  return useInfiniteQuery({
    queryKey: keys.audit(query),
    queryFn: ({ pageParam }) => api.get<AuditPage>("/audit", { ...query, cursor: pageParam }),
    initialPageParam: null as number | null,
    getNextPageParam: (last) => last.next_cursor,
    staleTime: 0,
    enabled,
  });
}

// ---------------------------------------------------------------- fleet

export function useSettings() {
  return useQuery({ queryKey: keys.settings, queryFn: () => api.get<Settings>("/settings"), staleTime: 5 * 60_000 });
}

export function useOverview() {
  return useQuery({ queryKey: keys.overview, queryFn: () => api.get<Overview>("/overview"), staleTime: 15_000 });
}

export function useAgents() {
  return useQuery({ queryKey: keys.agents, queryFn: () => api.get<Agent[]>("/agents"), staleTime: 15_000 });
}

export function useAgent(id: string) {
  return useQuery({ queryKey: keys.agent(id), queryFn: () => api.get<Agent>(`/agents/${id}`), staleTime: 15_000 });
}

export function useUpdateAgent(id: string) {
  const qc = useQueryClient();
  return useMutation({
    mutationFn: (patch: AgentPatch) => api.patch<Agent>(`/agents/${id}`, patch),
    onSuccess: (agent) => {
      qc.setQueryData(keys.agent(id), agent);
      qc.setQueryData<Agent[]>(keys.agents, (list) => list?.map((a) => (a.id === id ? agent : a)));
      void qc.invalidateQueries({ queryKey: keys.overview });
    },
  });
}

export function useDeleteAgent() {
  const qc = useQueryClient();
  return useMutation({
    mutationFn: (id: string) => api.delete(`/agents/${id}`),
    onSuccess: (_void, id) => {
      // The detail page that triggered the delete is still mounted for one more render;
      // removing (or refetching) its query would request the agent that no longer exists.
      void qc.invalidateQueries({ queryKey: keys.agent(id), refetchType: "none" });
      // `keys.agents` is a prefix of every agent's detail key; refetch all of them except the deleted one.
      void qc.invalidateQueries({ queryKey: keys.agents, predicate: (q) => q.queryKey[1] !== id });
      void qc.invalidateQueries({ queryKey: keys.overview });
      void qc.invalidateQueries({ queryKey: keys.targets });
    },
  });
}

export function useEnrollmentTokens(enabled = true) {
  return useQuery({
    queryKey: keys.tokens,
    queryFn: () => api.get<EnrollmentToken[]>("/enrollment-tokens"),
    enabled,
  });
}

export function useCreateEnrollmentToken() {
  const qc = useQueryClient();
  return useMutation({
    mutationFn: (body: CreateEnrollmentTokenRequest) => api.post<CreatedEnrollmentToken>("/enrollment-tokens", body),
    onSuccess: () => void qc.invalidateQueries({ queryKey: keys.tokens }),
  });
}

export function useRevokeEnrollmentToken() {
  const qc = useQueryClient();
  return useMutation({
    mutationFn: (id: string) => api.delete(`/enrollment-tokens/${id}`),
    onSuccess: () => void qc.invalidateQueries({ queryKey: keys.tokens }),
  });
}

// ---------------------------------------------------------------- targets

export function useTargets() {
  return useQuery({ queryKey: keys.targets, queryFn: () => api.get<Target[]>("/targets"), staleTime: 15_000 });
}

export function useTarget(id: string) {
  return useQuery({ queryKey: keys.target(id), queryFn: () => api.get<Target>(`/targets/${id}`), staleTime: 15_000 });
}

function invalidateTargets(qc: QueryClient): void {
  void qc.invalidateQueries({ queryKey: keys.targets });
  void qc.invalidateQueries({ queryKey: keys.agents });
  void qc.invalidateQueries({ queryKey: keys.overview });
}

export function useCreateTarget() {
  const qc = useQueryClient();
  return useMutation({
    mutationFn: (input: TargetInput) => api.post<Target>("/targets", input),
    onSuccess: () => invalidateTargets(qc),
  });
}

export function useUpdateTarget() {
  const qc = useQueryClient();
  return useMutation({
    mutationFn: ({ id, input }: { id: string; input: TargetInput }) => api.put<Target>(`/targets/${id}`, input),
    onSuccess: () => invalidateTargets(qc),
  });
}

export function useDeleteTarget() {
  const qc = useQueryClient();
  return useMutation({
    mutationFn: (id: string) => api.delete(`/targets/${id}`),
    onSuccess: () => invalidateTargets(qc),
  });
}

// ---------------------------------------------------------------- measurements

export function useRouteChanges(query: RouteChangesQuery, options?: Partial<UseQueryOptions<RouteChange[]>>) {
  return useQuery({
    queryKey: keys.changes(query),
    queryFn: () => api.get<RouteChange[]>("/route-changes", { ...query }),
    staleTime: 15_000,
    placeholderData: keepPreviousData,
    ...options,
  });
}

/** Latency series for one agent and target over a relative range (`since` is computed at fetch time). */
export function useSeries(agentId: string, targetId: string, range: RangeKey, maxPoints = 800) {
  return useQuery({
    queryKey: keys.series(agentId, targetId, range),
    queryFn: () =>
      api.get<SeriesResponse>("/series", {
        agent_id: agentId,
        target_id: targetId,
        since: rangeSince(range),
        max_points: maxPoints,
      }),
    staleTime: 30_000,
    placeholderData: keepPreviousData,
  });
}

/**
 * Most recent run of an agent/target pair. The API has no "latest" endpoint, so
 * this reads the tail of the last 24 h; live `run_summary` events keep it fresh.
 */
export function useLatestPoint(agentId: string, targetId: string, enabled = true) {
  return useQuery({
    queryKey: keys.latest(agentId, targetId),
    queryFn: async (): Promise<SeriesPoint | null> => {
      const res = await api.get<SeriesResponse>("/series", {
        agent_id: agentId,
        target_id: targetId,
        since: rangeSince("24h"),
        max_points: 60,
      });
      return res.points.length ? (res.points[res.points.length - 1] ?? null) : null;
    },
    staleTime: 30_000,
    enabled,
  });
}

/** Path details of one agent and target; `since` and `limit` bound the list on long-lived pairs. */
export function usePaths(agentId: string, targetId: string, bounds: Pick<PathsQuery, "since" | "limit"> = {}, enabled = true) {
  const query: PathsQuery = { agent_id: agentId, target_id: targetId, ...bounds };
  return useQuery({
    queryKey: keys.paths(agentId, targetId, bounds.since, bounds.limit),
    queryFn: ({ signal }) => api.get<PathInfo[]>("/paths", { ...query }, { signal }),
    enabled,
    staleTime: 60_000,
  });
}

/** Per-hop detail of recent runs, fetched from the agent on demand (can 503/504 when it is offline). */
export function useRuns(agentId: string, query: RunsQuery, enabled = true) {
  return useQuery({
    queryKey: keys.runs(agentId, query),
    queryFn: ({ signal }) => api.get<RunsResponse>(`/agents/${agentId}/runs`, { ...query }, { signal }),
    enabled,
    retry: false,
    staleTime: 60_000,
  });
}

export function useStartMtr() {
  return useMutation({ mutationFn: (body: StartMtrRequest) => api.post<StartMtrResponse>("/mtr", body) });
}

export function cancelMtr(sessionId: string): Promise<void> {
  return api.delete(`/mtr/${sessionId}`);
}
