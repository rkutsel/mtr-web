import type { Agent } from "../api/types";
import { Badge, StatusDot } from "./ui/Badge";

/** Status dot with text: Online, Offline or Disabled. */
export function AgentStatus({ agent }: { agent: Pick<Agent, "online" | "status"> }) {
  if (agent.status === "disabled") return <StatusDot tone="idle" label="Disabled" />;
  return agent.online ? <StatusDot tone="ok" label="Online" /> : <StatusDot tone="bad" label="Offline" />;
}

/** Whether the agent has applied the latest configuration the server wants it to run. */
export function ConfigApplied({ agent }: { agent: Pick<Agent, "config_version" | "config_applied_version" | "rejected_targets"> }) {
  if (agent.rejected_targets.length > 0) {
    return (
      <Badge tone="bad" title={`Rejected by the agent: ${agent.rejected_targets.map((r) => r.reason).join("; ")}`}>
        {agent.rejected_targets.length} rejected
      </Badge>
    );
  }
  if (agent.config_applied_version >= agent.config_version) {
    return (
      <Badge tone="ok" title={`Config version ${agent.config_applied_version}`}>
        Applied
      </Badge>
    );
  }
  return (
    <Badge tone="warn" title={`Agent runs version ${agent.config_applied_version}, server wants ${agent.config_version}`}>
      Pending
    </Badge>
  );
}
