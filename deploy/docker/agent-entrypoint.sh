#!/bin/sh
# Container entrypoint for mtr-agent.
#
# `run` (the default command) first needs an identity:
#   * if MTR_AGENT_SERVER, MTR_AGENT_CA_URL, MTR_AGENT_CA_SHA256 and MTR_AGENT_TOKEN
#     are all set, the agent enrolls itself on first start;
#   * otherwise it waits (without crashing) until you enroll it from outside:
#       docker exec <container> mtr-agent enroll --server ... --ca-url ... \
#         --ca-sha256 ... --token ...
# Every other command (status, trace, enroll, ...) is passed straight through.
set -eu

data="${MTR_AGENT_DATA_DIR:-/var/lib/mtr-agent}"

enrolled() { [ -s "$data/identity/server.json" ] && [ -s "$data/identity/key.pem" ] && [ -s "$data/identity/cert.pem" ]; }

if [ "${1:-run}" = run ]; then
    [ "$#" -gt 0 ] || set -- run
    if ! enrolled; then
        if [ -n "${MTR_AGENT_SERVER:-}" ] && [ -n "${MTR_AGENT_CA_URL:-}" ] \
            && [ -n "${MTR_AGENT_CA_SHA256:-}" ] && [ -n "${MTR_AGENT_TOKEN:-}" ]; then
            echo "mtr-agent: not enrolled, enrolling with $MTR_AGENT_SERVER" >&2
            n=0
            until mtr-agent enroll; do
                n=$((n + 1))
                [ "$n" -lt 30 ] || { echo "mtr-agent: enrollment failed" >&2; exit 1; }
                sleep 2
            done
        else
            echo "mtr-agent: not enrolled; waiting for 'mtr-agent enroll' (docker exec ...)" >&2
            until enrolled; do sleep 2; done
            sleep 1
        fi
    fi
    # the one-time token is not needed any more
    unset MTR_AGENT_TOKEN
fi
exec mtr-agent "$@"
