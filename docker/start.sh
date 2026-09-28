#!/bin/sh
# The startup script. It runs once. It reads the five variables, writes the configuration file
# read-only, and starts telos-system-core as the user `agent`. The process reads no variable:
# the script gives it flags. `catalog` prints the catalog. Any other command runs as given.
set -eu
if [ "${1:-serve}" = catalog ]; then
  exec telos-system-core catalog
fi
if [ "${1:-serve}" != serve ]; then
  exec "$@"
fi
: "${ARM_KEY:?}" "${SYSTEM_COMMIT:?}" "${SYSTEM_CONFIG:?}" "${TELEMETRY_DIR:?}" "${ENVIRONMENT_URL:?}"
mkdir -p /etc/system
printf '%s' "$SYSTEM_CONFIG" > /etc/system/config.json
chown root:root /etc/system/config.json
chmod 0444 /etc/system/config.json
# The login files, when present, belong to `agent`, which runs the agent tools.
for login in /home/agent/.codex /home/agent/.claude; do
  if [ -d "$login" ]; then
    chown -R agent:agent "$login"
  fi
done
exec setpriv --reuid=agent --regid=agent --clear-groups \
  env HOME=/home/agent PLAYWRIGHT_BROWSERS_PATH=/ms-playwright NODE_PATH=/usr/local/lib/node_modules \
  telos-system-core serve \
    --config /etc/system/config.json \
    --telemetry-dir "$TELEMETRY_DIR" \
    --workspace-dir /workspace \
    --environment-url "$ENVIRONMENT_URL" \
    --key "$ARM_KEY" \
    --commit "$SYSTEM_COMMIT" \
    --host 127.0.0.1 \
    --port 8090 \
    --agent-sandbox container
