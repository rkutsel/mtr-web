/** Text for the "join an agent" dialog: the enroll commands, a systemd unit and troubleshooting hints. */

/** Where the systemd service keeps the agent identity; mirrors deploy/systemd/mtr-agent.service. */
export const AGENT_DATA_DIR = "/var/lib/mtr-agent";
/** Data directory of the "try it on this machine" variant, relative to the current directory. */
export const LOCAL_DATA_DIR = "./agent-data";
export const AGENT_BIN = "/usr/local/bin/mtr-agent";

/** Shown instead of a join command that cannot work from another machine. */
export const LOCALHOST_WARNING =
  "This command only works on the machine running the server. For remote agents set MTR_GRPC_PUBLIC_URL and MTR_PUBLIC_URL (and add the DNS name to MTR_GRPC_TLS_NAMES).";

export const TROUBLESHOOTING: readonly string[] = [
  "The machine running the agent must reach the server on port 8443 (gRPC) and port 8080 (the CA download).",
  "The server certificate must list the name you enroll against: add the DNS name to MTR_GRPC_TLS_NAMES.",
  "An http:// CA URL is fine: the download is verified against the --ca-sha256 pin before it is trusted.",
  "A token that is expired or used up is rejected; create a new one.",
];

/** Single-quotes a value for a POSIX shell when it needs quoting. */
export function shellQuote(value: string): string {
  return /^[A-Za-z0-9_@%+=:,./-]+$/.test(value) ? value : `'${value.replace(/'/g, `'\\''`)}'`;
}

/** Rebuilds the enroll command from parts (used when the server did not provide one). */
export function buildJoinCommand(opts: { grpcUrl: string; publicUrl: string; caSha256: string; secret: string }): string {
  const ca = `${opts.publicUrl.replace(/\/+$/, "")}/api/v1/ca.pem`;
  return [
    "mtr-agent enroll",
    `--server ${shellQuote(opts.grpcUrl)}`,
    `--ca-url ${shellQuote(ca)}`,
    `--ca-sha256 ${shellQuote(opts.caSha256)}`,
    `--token ${shellQuote(opts.secret)}`,
  ].join(" ");
}

const ENROLL_PREFIX = /^(\S*mtr-agent)\s+enroll\b/;

/**
 * Adapts a plain `mtr-agent enroll ...` command to a data directory, optionally under sudo.
 * A command that is not an `mtr-agent enroll` invocation is returned unchanged.
 */
export function withDataDir(command: string, dataDir: string, opts: { sudo?: boolean } = {}): string {
  if (!ENROLL_PREFIX.test(command)) return command;
  const adapted = command.replace(ENROLL_PREFIX, `$1 enroll --data-dir ${shellQuote(dataDir)}`);
  return opts.sudo ? `sudo ${adapted}` : adapted;
}

/** Enroll command for the systemd service: root-owned state in `/var/lib/mtr-agent`. */
export function systemdEnrollCommand(command: string): string {
  return withDataDir(command, AGENT_DATA_DIR, { sudo: true });
}

/** Enroll command plus the run command for a quick trial in the current directory, no root needed. */
export function localTrialCommand(command: string): string {
  return `${withDataDir(command, LOCAL_DATA_DIR)}\nmtr-agent run --data-dir ${LOCAL_DATA_DIR}`;
}

/** True for hosts only the machine itself can reach: localhost, 127.0.0.0/8, ::1, 0.0.0.0. */
export function isLocalHost(host: string): boolean {
  const h = host.trim().toLowerCase().replace(/^\[|\]$/g, "");
  return h === "localhost" || h.endsWith(".localhost") || h === "::1" || h === "0.0.0.0" || /^127(\.\d{1,3}){3}$/.test(h);
}

/** True when any URL in the command (the --server or --ca-url) points at a loopback host. */
export function usesLocalHost(command: string): boolean {
  for (const raw of command.match(/https?:\/\/[^\s'"]+/g) ?? []) {
    try {
      if (isLocalHost(new URL(raw).hostname)) return true;
    } catch {
      // Not a URL; ignore.
    }
  }
  return false;
}

/** A systemd unit that keeps the enrolled agent running; mirrors deploy/systemd/mtr-agent.service. */
export function systemdUnit(): string {
  return `[Unit]
Description=mtrapp probe agent
After=network-online.target
Wants=network-online.target

[Service]
Type=simple
DynamicUser=yes
StateDirectory=mtr-agent
Environment=MTR_AGENT_DATA_DIR=${AGENT_DATA_DIR}
ExecStart=${AGENT_BIN} run --log-format json
Restart=always
RestartSec=5
AmbientCapabilities=CAP_NET_RAW
CapabilityBoundingSet=CAP_NET_RAW
NoNewPrivileges=yes
ProtectSystem=strict
ProtectHome=yes
PrivateTmp=yes
PrivateDevices=yes
ProtectKernelTunables=yes
ProtectKernelModules=yes
ProtectControlGroups=yes
RestrictAddressFamilies=AF_INET AF_INET6 AF_NETLINK AF_UNIX
RestrictNamespaces=yes
LockPersonality=yes
MemoryDenyWriteExecute=yes
SystemCallArchitectures=native

[Install]
WantedBy=multi-user.target
`;
}

/** Shell steps to install the unit and start it (after enrolling). */
export function systemdSteps(): string {
  return [
    "sudo tee /etc/systemd/system/mtr-agent.service > /dev/null <<'EOF'",
    systemdUnit().trimEnd(),
    "EOF",
    "sudo systemctl daemon-reload",
    "sudo systemctl enable --now mtr-agent",
    "journalctl -u mtr-agent -f",
  ].join("\n");
}
