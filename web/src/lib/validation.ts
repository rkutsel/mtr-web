/**
 * Client-side validation that mirrors `mtr_core::safety` (limits and syntactic
 * host checks) so forms can fail fast. The server remains the authority.
 */
import type { AddressFamily, AgentPatch, Multipath, Protocol, TargetInput } from "../api/types";

export const LIMITS = {
  minIntervalS: 10,
  maxIntervalS: 86_400,
  minRounds: 1,
  maxRounds: 100,
  minTtl: 1,
  maxTtl: 64,
  maxHostLen: 253,
  maxNameLen: 100,
  minTokenTtlHours: 1,
  maxTokenTtlHours: 720,
  minTokenUses: 1,
  maxTokenUses: 1000,
} as const;

/** Explains a multipath choice that has no effect, or `undefined` when it applies. */
export function multipathNote(protocol: TargetInput["protocol"], multipath: TargetInput["multipath"]): string | undefined {
  return protocol !== "udp" && multipath !== "paris" ? "Multipath only affects UDP traces; with this protocol the setting is ignored." : undefined;
}

export const DEFAULT_TARGET: TargetInput = {
  name: "",
  host: "",
  protocol: "icmp",
  port: null,
  interval_s: 60,
  rounds: 10,
  max_ttl: 30,
  multipath: "paris",
  address_family: "any",
  all_agents: true,
  agent_ids: [],
  enabled: true,
};

export const PROTOCOLS: Protocol[] = ["icmp", "udp", "tcp"];
export const MULTIPATHS: Multipath[] = ["classic", "paris", "dublin"];
export const FAMILIES: AddressFamily[] = ["any", "ipv4", "ipv6"];

export type FieldErrors<K extends string = string> = Partial<Record<K, string>>;

// ---- host ----

function parseIpv4(s: string): [number, number, number, number] | null {
  const m = /^(\d{1,3})\.(\d{1,3})\.(\d{1,3})\.(\d{1,3})$/.exec(s);
  if (!m) return null;
  const parts = m.slice(1, 5).map((p) => (p.length > 1 && p.startsWith("0") ? Number.NaN : Number(p)));
  if (parts.some((p) => !Number.isInteger(p) || p > 255)) return null;
  return parts as [number, number, number, number];
}

/** Expands an IPv6 literal into eight 16-bit groups, or null when malformed. */
function parseIpv6(input: string): number[] | null {
  let s = input;
  if (s.includes("%")) s = s.slice(0, s.indexOf("%"));
  if (!s.includes(":") || /[^0-9a-fA-F:.]/.test(s)) return null;
  const tail = s.slice(s.lastIndexOf(":") + 1);
  let v4Groups: number[] = [];
  if (tail.includes(".")) {
    const v4 = parseIpv4(tail);
    if (!v4) return null;
    v4Groups = [(v4[0] << 8) | v4[1], (v4[2] << 8) | v4[3]];
    s = s.slice(0, s.lastIndexOf(":") + 1) + "0:0";
  }
  const halves = s.split("::");
  if (halves.length > 2) return null;
  const parse = (part: string): number[] | null => {
    if (part === "") return [];
    const groups = part.split(":");
    const out: number[] = [];
    for (const g of groups) {
      if (!/^[0-9a-fA-F]{1,4}$/.test(g)) return null;
      out.push(parseInt(g, 16));
    }
    return out;
  };
  const head = parse(halves[0] ?? "");
  if (!head) return null;
  let groups: number[];
  if (halves.length === 2) {
    const rest = parse(halves[1] ?? "");
    if (!rest) return null;
    const missing = 8 - head.length - rest.length;
    if (missing < 1) return null;
    groups = [...head, ...new Array<number>(missing).fill(0), ...rest];
  } else {
    groups = head;
  }
  if (groups.length !== 8) return null;
  if (v4Groups.length === 2) {
    groups[6] = v4Groups[0] ?? 0;
    groups[7] = v4Groups[1] ?? 0;
  }
  return groups;
}

/** Why an IPv4 address is never a valid destination, or "private" when only lab setups allow it. */
function ipv4Class(ip: readonly [number, number, number, number]): "ok" | "private" | string {
  const [a, b, c] = ip;
  if (a === 0) return "unspecified or \"this network\" address";
  if (a >= 224 && a <= 239) return "multicast address";
  if (a >= 240) return "reserved or broadcast address";
  if (a === 192 && b === 0 && c === 2) return "documentation address";
  if (a === 198 && b === 51 && c === 100) return "documentation address";
  if (a === 203 && b === 0 && c === 113) return "documentation address";
  if (a === 198 && (b === 18 || b === 19)) return "benchmarking address";
  if (a === 127 || a === 10) return "private";
  if (a === 172 && b >= 16 && b <= 31) return "private";
  if (a === 192 && b === 168) return "private";
  if (a === 100 && b >= 64 && b <= 127) return "private";
  if (a === 169 && b === 254) return "private";
  return "ok";
}

function ipv6Class(g: readonly number[]): "ok" | "private" | string {
  const [g0 = 0, g1 = 0, g2 = 0, g3 = 0, g4 = 0, g5 = 0, g6 = 0, g7 = 0] = g;
  if (g.every((x) => x === 0)) return "unspecified address";
  if (g0 === 0 && g1 === 0 && g2 === 0 && g3 === 0 && g4 === 0 && g5 === 0xffff) {
    return ipv4Class([g6 >> 8, g6 & 255, g7 >> 8, g7 & 255]);
  }
  if (g0 === 0x64 && g1 === 0xff9b && g2 === 0 && g3 === 0 && g4 === 0 && g5 === 0) {
    return ipv4Class([g6 >> 8, g6 & 255, g7 >> 8, g7 & 255]);
  }
  if (g0 === 0 && g1 === 0 && g2 === 0 && g3 === 0 && g4 === 0 && g5 === 0 && g6 === 0 && g7 === 1) return "private";
  if ((g0 & 0xff00) === 0) return "reserved address (::/8)";
  if ((g0 & 0xff00) === 0xff00) return "multicast address";
  if (g0 === 0x2001 && g1 === 0x0db8) return "documentation address";
  if ((g0 & 0xffc0) === 0xfe80) return "private";
  if ((g0 & 0xfe00) === 0xfc00) return "private";
  if ((g0 & 0xffc0) === 0xfec0) return "private";
  return "ok";
}

const HOST_LABEL = /^[A-Za-z0-9]([A-Za-z0-9-]{0,61}[A-Za-z0-9])?$/;

/** Returns an error message, or null when the host is acceptable. */
export function validateHost(raw: string, opts: { allowPrivate?: boolean } = {}): string | null {
  const host = raw.trim();
  if (host === "") return "Host is required.";
  if (host.length > LIMITS.maxHostLen) return `Host must be at most ${LIMITS.maxHostLen} characters.`;
  if (/\s/.test(host)) return "Host must not contain spaces.";
  // eslint-disable-next-line no-control-regex
  if (/[^\x00-\x7f]/.test(host)) return "Host must use ASCII characters (use the punycode form for internationalised names).";

  const v4 = parseIpv4(host);
  const v6 = v4 ? null : parseIpv6(host.replace(/^\[|\]$/g, ""));
  if (v4 || v6) {
    const cls = v4 ? ipv4Class(v4) : ipv6Class(v6 ?? []);
    if (cls === "ok") return null;
    if (cls === "private") return opts.allowPrivate ? null : "Private, loopback and link-local addresses are not allowed.";
    return `That is a ${cls}, which cannot be probed.`;
  }
  if (/^[\d.]+$/.test(host)) return "Not a valid IPv4 address.";
  if (host.includes(":")) return "Not a valid IPv6 address.";

  const labels = host.split(".");
  if (labels.length < 2 && host.toLowerCase() !== "localhost") {
    return "Enter a fully qualified hostname (for example example.com) or an IP address.";
  }
  if (labels.some((l) => !HOST_LABEL.test(l))) {
    return "Hostnames use letters, digits and hyphens; labels are up to 63 characters and cannot start or end with a hyphen.";
  }
  const tld = labels[labels.length - 1] ?? "";
  if (/^\d+$/.test(tld) || /^0x[0-9a-f]*$/i.test(tld)) return "The last part of a hostname cannot be a number.";
  return null;
}

// ---- numbers ----

/** Parses a form number field. Empty is `null`; anything non-integer is `NaN`. */
export function parseIntField(raw: string): number | null {
  const s = raw.trim();
  if (s === "") return null;
  return /^-?\d+$/.test(s) ? Number(s) : Number.NaN;
}

function rangeError(label: string, v: number | null, min: number, max: number, unit = ""): string | null {
  if (v === null || Number.isNaN(v)) return `${label} must be a whole number.`;
  if (v < min || v > max) return `${label} must be between ${min} and ${max}${unit}.`;
  return null;
}

// ---- target form ----

export type TargetFormValues = Omit<TargetInput, "interval_s" | "rounds" | "max_ttl" | "port"> & {
  /** Numeric fields are kept as text while editing. */
  interval_s: string;
  rounds: string;
  max_ttl: string;
  port: string;
};

export type TargetField = keyof TargetFormValues;

export function targetToForm(t: TargetInput): TargetFormValues {
  return {
    ...t,
    interval_s: String(t.interval_s),
    rounds: String(t.rounds),
    max_ttl: String(t.max_ttl),
    port: t.port === null ? "" : String(t.port),
  };
}

export type TargetValidation =
  | { ok: true; value: TargetInput; errors: FieldErrors<TargetField> }
  | { ok: false; errors: FieldErrors<TargetField> };

export function validateTarget(form: TargetFormValues, opts: { allowPrivate?: boolean } = {}): TargetValidation {
  const errors: FieldErrors<TargetField> = {};
  const hostError = validateHost(form.host, opts);
  if (hostError) errors.host = hostError;
  if (form.name.trim().length > LIMITS.maxNameLen) errors.name = `Name must be at most ${LIMITS.maxNameLen} characters.`;

  const interval = parseIntField(form.interval_s);
  const rounds = parseIntField(form.rounds);
  const ttl = parseIntField(form.max_ttl);
  const intervalErr = rangeError("Interval", interval, LIMITS.minIntervalS, LIMITS.maxIntervalS, " seconds");
  if (intervalErr) errors.interval_s = intervalErr;
  const roundsErr = rangeError("Rounds", rounds, LIMITS.minRounds, LIMITS.maxRounds);
  if (roundsErr) errors.rounds = roundsErr;
  const ttlErr = rangeError("Max TTL", ttl, LIMITS.minTtl, LIMITS.maxTtl);
  if (ttlErr) errors.max_ttl = ttlErr;

  let port: number | null = null;
  if (form.protocol === "icmp") {
    port = null;
  } else {
    const parsed = parseIntField(form.port);
    if (parsed !== null) {
      const portErr = rangeError("Port", parsed, 1, 65535);
      if (portErr) errors.port = portErr;
      port = parsed;
    }
  }
  if (!form.all_agents && form.agent_ids.length === 0) errors.agent_ids = "Pick at least one agent, or run on all agents.";

  if (Object.keys(errors).length > 0 || interval === null || rounds === null || ttl === null) {
    return { ok: false, errors };
  }
  const host = form.host.trim();
  return {
    ok: true,
    errors,
    value: {
      name: form.name.trim() || host,
      host,
      protocol: form.protocol,
      port,
      interval_s: interval,
      rounds,
      max_ttl: ttl,
      multipath: form.multipath,
      address_family: form.address_family,
      all_agents: form.all_agents,
      agent_ids: form.all_agents ? [] : form.agent_ids,
      enabled: form.enabled,
    },
  };
}

// ---- ad-hoc MTR form ----

export type MtrFormValues = {
  host: string;
  protocol: Protocol;
  port: string;
  rounds: string;
  max_ttl: string;
};

export function validateMtrForm(
  form: MtrFormValues,
  agentCount: number,
  opts: { allowPrivate?: boolean } = {},
): FieldErrors<keyof MtrFormValues | "agents"> {
  const errors: FieldErrors<keyof MtrFormValues | "agents"> = {};
  const hostErr = validateHost(form.host, opts);
  if (hostErr) errors.host = hostErr;
  const roundsErr = rangeError("Rounds", parseIntField(form.rounds), LIMITS.minRounds, LIMITS.maxRounds);
  if (roundsErr) errors.rounds = roundsErr;
  const ttlErr = rangeError("Max TTL", parseIntField(form.max_ttl), LIMITS.minTtl, LIMITS.maxTtl);
  if (ttlErr) errors.max_ttl = ttlErr;
  if (form.protocol !== "icmp" && form.port.trim() !== "") {
    const portErr = rangeError("Port", parseIntField(form.port), 1, 65535);
    if (portErr) errors.port = portErr;
  }
  if (agentCount === 0) errors.agents = "Pick at least one agent.";
  return errors;
}

// ---- agent edit form ----

/** Parses `key=value` lines into labels. Returns an error for malformed lines. */
export function parseLabels(text: string): { labels: Record<string, string>; error: string | null } {
  const labels: Record<string, string> = {};
  for (const [i, raw] of text.split("\n").entries()) {
    const line = raw.trim();
    if (line === "") continue;
    const eq = line.indexOf("=");
    if (eq <= 0) return { labels, error: `Line ${i + 1}: use key=value.` };
    const key = line.slice(0, eq).trim();
    const value = line.slice(eq + 1).trim();
    if (key === "") return { labels, error: `Line ${i + 1}: the key is empty.` };
    if (key in labels) return { labels, error: `Line ${i + 1}: duplicate key "${key}".` };
    labels[key] = value;
  }
  return { labels, error: null };
}

export function labelsToText(labels: Record<string, string>): string {
  return Object.entries(labels)
    .sort(([a], [b]) => a.localeCompare(b))
    .map(([k, v]) => `${k}=${v}`)
    .join("\n");
}

export type AgentFormValues = {
  name: string;
  region: string;
  lat: string;
  lon: string;
  labels: string;
};

export type AgentValidation =
  | { ok: true; value: Required<Pick<AgentPatch, "name" | "region" | "lat" | "lon" | "labels">>; errors: FieldErrors<keyof AgentFormValues> }
  | { ok: false; errors: FieldErrors<keyof AgentFormValues> };

function parseCoord(raw: string, label: string, min: number, max: number): { value: number | null; error: string | null } {
  const s = raw.trim();
  if (s === "") return { value: null, error: null };
  const n = Number(s);
  if (!Number.isFinite(n) || n < min || n > max) return { value: null, error: `${label} must be between ${min} and ${max}.` };
  return { value: n, error: null };
}

export function validateAgentForm(form: AgentFormValues): AgentValidation {
  const errors: FieldErrors<keyof AgentFormValues> = {};
  const name = form.name.trim();
  if (name === "") errors.name = "Name is required.";
  else if (name.length > LIMITS.maxNameLen) errors.name = `Name must be at most ${LIMITS.maxNameLen} characters.`;
  const lat = parseCoord(form.lat, "Latitude", -90, 90);
  const lon = parseCoord(form.lon, "Longitude", -180, 180);
  if (lat.error) errors.lat = lat.error;
  if (lon.error) errors.lon = lon.error;
  if (!lat.error && !lon.error && (lat.value === null) !== (lon.value === null)) {
    errors[lat.value === null ? "lat" : "lon"] = "Set both latitude and longitude, or neither.";
  }
  const labels = parseLabels(form.labels);
  if (labels.error) errors.labels = labels.error;
  if (Object.keys(errors).length > 0) return { ok: false, errors };
  return {
    ok: true,
    errors,
    value: { name, region: form.region.trim(), lat: lat.value, lon: lon.value, labels: labels.labels },
  };
}

// ---- enrollment token form ----

export type TokenFormValues = { name: string; ttl_hours: string; max_uses: string };

export function validateTokenForm(
  form: TokenFormValues,
): { ok: true; value: { name: string; ttl_hours: number; max_uses: number } } | { ok: false; errors: FieldErrors<keyof TokenFormValues> } {
  const errors: FieldErrors<keyof TokenFormValues> = {};
  const name = form.name.trim();
  if (name === "") errors.name = "Give the token a name, for example the machine it is for.";
  else if (name.length > LIMITS.maxNameLen) errors.name = `Name must be at most ${LIMITS.maxNameLen} characters.`;
  const ttl = parseIntField(form.ttl_hours);
  const uses = parseIntField(form.max_uses);
  const ttlErr = rangeError("Lifetime", ttl, LIMITS.minTokenTtlHours, LIMITS.maxTokenTtlHours, " hours");
  if (ttlErr) errors.ttl_hours = ttlErr;
  const usesErr = rangeError("Max uses", uses, LIMITS.minTokenUses, LIMITS.maxTokenUses);
  if (usesErr) errors.max_uses = usesErr;
  if (Object.keys(errors).length > 0 || ttl === null || uses === null) return { ok: false, errors };
  return { ok: true, value: { name, ttl_hours: ttl, max_uses: uses } };
}
