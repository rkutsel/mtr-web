#!/bin/sh
# /usr/local/bin/mtr-agent: choose the binary that can actually use raw sockets.
# See Dockerfile.agent for the reasoning.
dir=/usr/local/libexec/mtr-agent
bnd=$(awk '/^CapBnd:/ {print $2}' /proc/self/status 2>/dev/null)
nnp=$(awk '/^NoNewPrivs:/ {print $2}' /proc/self/status 2>/dev/null)
# CAP_NET_RAW is capability number 13 -> bit 0x2000
if [ -n "$bnd" ] && [ $(( 0x$bnd & 0x2000 )) -ne 0 ] && [ "${nnp:-0}" = 0 ]; then
    exec "$dir/mtr-agent-raw" "$@"
fi
exec "$dir/mtr-agent" "$@"
