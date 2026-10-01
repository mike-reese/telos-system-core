#!/bin/sh
# The startup script. It runs once. It reads the two variables, writes the configuration file
# read-only, and starts telos-system-core as the user `agent`, with a clear environment: the
# process reads no variable, and nothing it starts inherits one of this script's. The script
# gives it flags. Its records go to stdout. `catalog` prints the catalog, and `view <name>` one
# view the catalog declares. Any other command runs as given.
set -eu
if [ "${1:-serve}" = catalog ]; then
  exec telos-system-core catalog
fi
if [ "${1:-serve}" = view ]; then
  exec telos-system-core "$@"
fi
if [ "${1:-serve}" != serve ]; then
  exec "$@"
fi
: "${SYSTEM_CONFIG:?}" "${ENVIRONMENT_URL:?}"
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
  env -i HOME=/home/agent PATH=/usr/local/bin:/usr/bin:/bin LANG=C.UTF-8 \
    PLAYWRIGHT_BROWSERS_PATH=/ms-playwright NODE_PATH=/usr/local/lib/node_modules \
  telos-system-core serve \
    --config /etc/system/config.json \
    --workspace-dir /workspace \
    --data-dir /var/lib/system \
    --environment-url "$ENVIRONMENT_URL" \
    --host 127.0.0.1 \
    --port 8090 \
    --agent-sandbox container
