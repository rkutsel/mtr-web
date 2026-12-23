# syntax=docker/dockerfile:1.7
# Throwaway image that boots systemd as PID 1, used by scripts/linux-check.sh to
# run deploy/systemd/mtr-agent.service for real. Not a production image.
FROM debian:bookworm-slim
ENV DEBIAN_FRONTEND=noninteractive
RUN apt-get update \
    && apt-get install -y --no-install-recommends systemd systemd-sysv dbus ca-certificates curl iproute2 procps libcap2-bin \
    && rm -rf /var/lib/apt/lists/* \
    && systemctl mask getty.target console-getty.service systemd-logind.service \
       systemd-resolved.service systemd-timesyncd.service apt-daily.timer apt-daily-upgrade.timer
STOPSIGNAL SIGRTMIN+3
CMD ["/lib/systemd/systemd"]
