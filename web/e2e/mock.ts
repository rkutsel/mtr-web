/**
 * Installs a stateful in-browser fake of the mtr-server REST + SSE API using
 * `page.route`. Nothing here talks to a real server.
 */
import type { Page, Route } from "@playwright/test";
import type { Agent, AuditEntry, EnrollmentToken, NewUser, Role, RouteChange, Target, TargetInput, User, UserPatch } from "../src/api/types";
import * as fx from "./fixtures";

export type MockOptions = {
  /** Start with a valid session (default true). */
  loggedIn?: boolean;
  /** Role of the signed-in user (default admin). */
  role?: Role;
};

export type Mock = {
  /** Every non-GET request the UI made, as `METHOD /path`. */
  mutations: string[];
  /** The decoded JSON bodies sent with those requests, in order. */
  bodies: unknown[];
  /** Set to make the next login fail even for the right password. */
  state: { loggedIn: boolean };
};

const json = (route: Route, status: number, body: unknown) =>
  route.fulfill({ status, contentType: "application/json", body: JSON.stringify(body) });

const apiError = (route: Route, status: number, error: string, message: string) => json(route, status, { error, message });

/** A minimal, network-free MapLibre style so the overview map renders without the demo-tiles host. */
const MAP_STYLE = {
  version: 8,
  name: "e2e",
  sources: {},
  layers: [{ id: "background", type: "background", paint: { "background-color": "#dfe6ee" } }],
};

export async function installMock(page: Page, options: MockOptions = {}): Promise<Mock> {
  const now = Date.now();
  let agents: Agent[] = fx.agents(now);
  let targets: Target[] = fx.targets(now);
  let tokens: EnrollmentToken[] = fx.tokens(now);
  const me = { id: "us_1", username: "admin", role: options.role ?? "admin" };
  let users: User[] = [
    { ...me, disabled: false, created_at: new Date(now - 90 * 86_400_000).toISOString() },
    { id: "us_2", username: "noc.shift", role: "operator", disabled: false, created_at: new Date(now - 20 * 86_400_000).toISOString() },
    { id: "us_3", username: "former-colleague", role: "viewer", disabled: true, created_at: new Date(now - 60 * 86_400_000).toISOString() },
  ];
  const changes: RouteChange[] = fx.allChanges(now);
  const mock: Mock = { mutations: [], bodies: [], state: { loggedIn: options.loggedIn ?? true } };

  // The map style and tiles come from a third-party host in production.
  await page.route(/demotiles\.maplibre\.org/, (route) => json(route, 200, MAP_STYLE));

  await page.route("**/api/v1/**", async (route) => {
    const req = route.request();
    const url = new URL(req.url());
    const path = url.pathname.replace(/^\/api\/v1/, "");
    const method = req.method();
    const q = url.searchParams;

    if (method !== "GET") {
      mock.mutations.push(`${method} ${path}`);
      const raw = req.postData();
      mock.bodies.push(raw ? (JSON.parse(raw) as unknown) : null);
      if (req.headers()["x-mtr-client"] !== "web") {
        return apiError(route, 403, "csrf", "Missing x-mtr-client header");
      }
    }

    // ---- fleet SSE: held open so the UI stays "live" without reconnect churn
    if (path === "/events") {
      return new Promise<void>(() => {
        /* never settles: the request stays pending until the page closes */
      });
    }

    // ---- ad-hoc SSE: a short complete stream
    const sse = /^\/mtr\/([^/]+)\/events$/.exec(path);
    if (sse && method === "GET") {
      const id = sse[1] ?? "";
      const agentId = id.replace(/^sess_/, "");
      const body = fx
        .adhocUpdates(id, agentId)
        .map((u) => `event: update\ndata: ${JSON.stringify(u)}\n\n`)
        .join("");
      return route.fulfill({ status: 200, contentType: "text/event-stream", headers: { "cache-control": "no-cache" }, body });
    }

    // ---- auth
    if (path === "/auth/me") {
      return mock.state.loggedIn ? json(route, 200, me) : apiError(route, 401, "unauthorized", "Sign in required");
    }
    if (path === "/auth/login" && method === "POST") {
      const body = JSON.parse(req.postData() ?? "{}") as { username?: string; password?: string };
      if (body.password !== "correct horse") return apiError(route, 401, "invalid_credentials", "Invalid username or password.");
      mock.state.loggedIn = true;
      return json(route, 200, { ...me, username: body.username ?? "admin" });
    }
    if (path === "/auth/logout" && method === "POST") {
      mock.state.loggedIn = false;
      return route.fulfill({ status: 204 });
    }
    if (!mock.state.loggedIn) return apiError(route, 401, "unauthorized", "Sign in required");

    if (path === "/auth/password" && method === "POST") {
      const body = JSON.parse(req.postData() ?? "{}") as { current_password?: string };
      if (body.current_password !== "correct horse") return apiError(route, 403, "forbidden", "the current password is wrong");
      return route.fulfill({ status: 204 });
    }

    // ---- users
    if (path.startsWith("/users") && me.role !== "admin") return apiError(route, 403, "forbidden", "this needs the admin role");
    if (path === "/users" && method === "GET") return json(route, 200, users);
    if (path === "/users" && method === "POST") {
      const body = JSON.parse(req.postData() ?? "{}") as NewUser;
      const user: User = { ...body, id: `us_${users.length + 1}`, disabled: false, created_at: new Date().toISOString() };
      users = [...users, user];
      return json(route, 201, { user, password: "generated-once-4f1c" });
    }
    const userMatch = /^\/users\/([^/]+)(\/password)?$/.exec(path);
    if (userMatch) {
      if (userMatch[2]) return json(route, 200, { password: "generated-again-9b2e" });
      const patch = JSON.parse(req.postData() ?? "{}") as UserPatch;
      users = users.map((u) => (u.id === userMatch[1] ? { ...u, ...patch } : u));
      return json(route, 200, users.find((u) => u.id === userMatch[1]));
    }

    // ---- audit log
    if (path === "/audit") {
      if (me.role !== "admin") return apiError(route, 403, "forbidden", "this needs the admin role");
      const text = (q.get("q") ?? "").toLowerCase();
      const out = fx.audit(now).filter(
        (e: AuditEntry) =>
          (!text || `${e.actor}\n${e.subject ?? ""}`.toLowerCase().includes(text)) &&
          (!q.get("action") || e.action === q.get("action")) &&
          (!q.get("since") || Date.parse(e.at) >= Date.parse(q.get("since") ?? "")) &&
          (!q.get("cursor") || e.id < Number(q.get("cursor"))),
      );
      const entries = out.slice(0, 6);
      return json(route, 200, { entries, next_cursor: out.length > 6 ? entries[5]?.id : null });
    }

    // ---- reads
    if (path === "/settings") return json(route, 200, fx.settings);
    if (path === "/overview") return json(route, 200, { ...fx.overview(now), agents_total: agents.length, targets_total: targets.length });

    if (path === "/agents" && method === "GET") return json(route, 200, agents);
    const agentMatch = /^\/agents\/([^/]+)$/.exec(path);
    if (agentMatch) {
      const id = agentMatch[1];
      const found = agents.find((a) => a.id === id);
      if (!found) return apiError(route, 404, "not_found", "Agent not found");
      if (method === "GET") return json(route, 200, found);
      if (method === "PATCH") {
        const patch = JSON.parse(req.postData() ?? "{}") as Partial<Agent>;
        const updated = { ...found, ...patch };
        agents = agents.map((a) => (a.id === id ? updated : a));
        return json(route, 200, updated);
      }
      if (method === "DELETE") {
        agents = agents.filter((a) => a.id !== id);
        return route.fulfill({ status: 204 });
      }
    }
    const runsMatch = /^\/agents\/([^/]+)\/runs$/.exec(path);
    if (runsMatch) {
      const agent = agents.find((a) => a.id === runsMatch[1]);
      if (!agent?.online) return apiError(route, 503, "agent_unavailable", "The agent is offline.");
      return json(route, 200, { runs: fx.runs(now) });
    }

    if (path === "/targets" && method === "GET") return json(route, 200, targets);
    if (path === "/targets" && method === "POST") {
      const input = JSON.parse(req.postData() ?? "{}") as TargetInput;
      const created: Target = { ...input, id: `tg_${targets.length + 1}_new`, created_at: new Date().toISOString(), updated_at: new Date().toISOString() };
      targets = [...targets, created];
      return json(route, 201, created);
    }
    const targetMatch = /^\/targets\/([^/]+)$/.exec(path);
    if (targetMatch) {
      const id = targetMatch[1];
      const found = targets.find((t) => t.id === id);
      if (!found) return apiError(route, 404, "not_found", "Target not found");
      if (method === "GET") return json(route, 200, found);
      if (method === "PUT") {
        const input = JSON.parse(req.postData() ?? "{}") as TargetInput;
        const updated: Target = { ...found, ...input, updated_at: new Date().toISOString() };
        targets = targets.map((t) => (t.id === id ? updated : t));
        return json(route, 200, updated);
      }
      if (method === "DELETE") {
        targets = targets.filter((t) => t.id !== id);
        return route.fulfill({ status: 204 });
      }
    }

    if (path === "/enrollment-tokens" && method === "GET") return json(route, 200, tokens);
    if (path === "/enrollment-tokens" && method === "POST") {
      const body = JSON.parse(req.postData() ?? "{}") as { name: string; ttl_hours?: number; max_uses?: number };
      const token: EnrollmentToken = {
        id: `tk_${tokens.length + 1}`,
        name: body.name,
        created_at: new Date().toISOString(),
        expires_at: new Date(Date.now() + (body.ttl_hours ?? 24) * 3_600_000).toISOString(),
        max_uses: body.max_uses ?? 1,
        uses: 0,
        revoked: false,
      };
      tokens = [token, ...tokens];
      const secret = "mtr_enroll_3f9a1c7e5b2d4086a1f3c9e7";
      return json(route, 201, {
        token,
        secret,
        join_command: `mtr-agent enroll --server https://mtr.example.net:8443 --ca-url https://mtr.example.net/api/v1/ca.pem --ca-sha256 ${fx.settings.ca_sha256} --token ${secret}`,
      });
    }
    if (/^\/enrollment-tokens\/[^/]+$/.test(path) && method === "DELETE") return route.fulfill({ status: 204 });

    if (path === "/route-changes") {
      const since = q.get("since");
      const limit = Number(q.get("limit") ?? 500);
      const out = changes.filter(
        (c) =>
          (!q.get("agent_id") || c.agent_id === q.get("agent_id")) &&
          (!q.get("target_id") || c.target_id === q.get("target_id")) &&
          (!q.get("kind") || c.kind === q.get("kind")) &&
          (!since || Date.parse(c.at) >= Date.parse(since)),
      );
      return json(route, 200, out.slice(0, limit));
    }
    if (path === "/series") {
      const since = q.get("since");
      const points = fx.series(now).filter((p) => !since || Date.parse(p.t) >= Date.parse(since));
      return json(route, 200, { points, bucket_s: null });
    }
    if (path === "/paths") return json(route, 200, fx.paths);

    if (path === "/mtr" && method === "POST") {
      const body = JSON.parse(req.postData() ?? "{}") as { agent_ids: string[] };
      return json(route, 200, {
        sessions: body.agent_ids.map((agent_id) => ({ agent_id, session_id: `sess_${agent_id}`, error: null })),
      });
    }
    if (/^\/mtr\/[^/]+$/.test(path) && method === "DELETE") return route.fulfill({ status: 204 });

    return apiError(route, 404, "not_found", `No fixture for ${method} ${path}`);
  });

  return mock;
}
