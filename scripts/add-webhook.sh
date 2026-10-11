#!/usr/bin/env bash
# Add a Discord webhook to DISCORD_WEBHOOKS in .env, without the token ever
# reaching the command line, the terminal or a log.
#
#   scripts/add-webhook.sh [expected-id]
#
# Paste the webhook URL (https://discord.com/api/webhooks/<id>/<token>) when
# asked; it is read with echo off. With an expected id, a URL for any other
# webhook is refused — useful when bringing back one that objects still name.
#
# The webhook is checked against Discord before .env is touched, .env is backed
# up first, and the result is checked with `dcfs config-check`. The server is
# only restarted when you say so.
#
# A webhook added here also takes new uploads: placement is spread over every
# configured webhook. Objects it already holds become deletable again, so the
# collector will remove the dead ones on its next sweep.
set -euo pipefail
cd "$(dirname "$0")/.."

ENV_FILE=.env
EXPECTED_ID=${1:-}
CLI=${DCFS_CLI:-/mnt/data/dev/target/release/dcfs-cli}
[ -f "$ENV_FILE" ] || { echo "no $ENV_FILE here" >&2; exit 1; }

read -rsp "Webhook URL: " URL; echo
if [[ ! $URL =~ ^https://(discord|discordapp)\.com/api/(v[0-9]+/)?webhooks/([0-9]+)/([A-Za-z0-9_-]+)/?$ ]]; then
    echo "not a webhook URL" >&2; exit 1
fi
ID=${BASH_REMATCH[3]}
TOKEN=${BASH_REMATCH[4]}
unset URL

if [ -n "$EXPECTED_ID" ] && [ "$ID" != "$EXPECTED_ID" ]; then
    echo "this is webhook $ID, not $EXPECTED_ID" >&2; exit 1
fi
if grep -qE "^DISCORD_WEBHOOK_ID=$ID\$|^DISCORD_WEBHOOKS=.*(^|[=,])$ID:" "$ENV_FILE"; then
    echo "webhook $ID is already configured" >&2; exit 1
fi

# The token goes to curl on stdin, not in its arguments, so `ps` never shows it.
INFO=$(printf 'url = "https://discord.com/api/v10/webhooks/%s/%s"\n' "$ID" "$TOKEN" |
    curl -sS --fail-with-body --max-time 20 -K -) || {
    echo "Discord did not accept this webhook" >&2; exit 1
}
echo "webhook $ID: $(jq -r '"\(.name) in channel \(.channel_id)"' <<<"$INFO")"

BACKUP="$ENV_FILE.bak-$(date +%m%d%H%M%S)"
cp -p "$ENV_FILE" "$BACKUP"
# The entry rides in the environment, not argv: the heredoc is python's stdin,
# and /proc/<pid>/environ is readable only by this user, unlike the cmdline.
WEBHOOK_ENTRY="$ID:$TOKEN" python3 - "$ENV_FILE" <<'PY'
import os, sys
path, entry = sys.argv[1], os.environ.pop("WEBHOOK_ENTRY")
lines = open(path).read().splitlines()
for i, line in enumerate(lines):
    if line.startswith("DISCORD_WEBHOOKS="):
        current = line.split("=", 1)[1].strip()
        lines[i] = "DISCORD_WEBHOOKS=" + (current + "," if current else "") + entry
        break
else:
    lines.append("DISCORD_WEBHOOKS=" + entry)
open(path, "w").write("\n".join(lines) + "\n")
PY
unset TOKEN

if ! (set -a; . "./$ENV_FILE"; set +a; "$CLI" config-check >/dev/null); then
    cp -p "$BACKUP" "$ENV_FILE"
    echo "config-check failed; $ENV_FILE restored from $BACKUP" >&2
    exit 1
fi
echo "added; previous $ENV_FILE kept as $BACKUP"

read -rp "Restart dcfs-server now? [y/N] " ANSWER
if [ "$ANSWER" = y ]; then
    sudo systemctl restart dcfs-server
    echo "restarted"
else
    echo "takes effect on the next restart: sudo systemctl restart dcfs-server"
fi
