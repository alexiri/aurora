#!/usr/bin/env bash
# A throwaway Jira Software Data Center for the Jira connector's real check (docs/27 §The real
# check). Never part of CI or of any other test.
#
#   scripts/dev/jira-dc.sh up <lane>     start Jira and its throwaway Postgres
#   JIRA_LICENSE_FILE=<file> scripts/dev/jira-dc.sh setup <lane>
#                                        run the setup wizard, then print where it is
#   scripts/dev/jira-dc.sh down <lane>   remove the containers, the network and the volumes
#
# The licence is Atlassian's published 3-hour "Jira Software Data Center" testing licence
# (developer.atlassian.com/platform/marketplace/timebomb-licenses-for-testing-server-apps/).
# It is read from a file at run time and is never committed. When it expires, `down` and start
# again. Run `up` through scripts/dev/heavy.sh.
#
# Jira 10.3's wizard offers only an external database, hence the Postgres container.
set -euo pipefail

IMAGE=docker.io/atlassian/jira-software@sha256:25e5085cd51ad67102ba36eadf43fa52e48e04609a82178657b3ff215ee84ac1 # 10.3.28
PG_IMAGE=docker.io/library/postgres:15
PORT=${JIRA_PORT:-18480}
BASE=http://127.0.0.1:$PORT
ADMIN_PASSWORD=${JIRA_ADMIN_PASSWORD:-throwaway-admin-1}

cmd=${1:?usage: jira-dc.sh up|setup|down <lane>}
lane=${2:?usage: jira-dc.sh up|setup|down <lane>}
name=$lane-jira
STATE=${XDG_RUNTIME_DIR:-/tmp}/aurora-jira-$lane

wait_state() { # regex of the states that end the wait
  local _
  for _ in $(seq 1 180); do
    if curl -s -m 5 "$BASE/status" | grep -qE "\"state\":\"($1)\""; then return 0; fi
    sleep 5
  done
  echo "jira-dc.sh: Jira did not reach $1" >&2
  return 1
}

up() {
  mkdir -p "$STATE"
  [ -f "$STATE/pgpass" ] || (umask 077 && openssl rand -hex 12 >"$STATE/pgpass")
  podman network create --label "aurora.lane=$lane" "$name-net" >/dev/null
  podman run -d --name "$name-pg" --label "aurora.lane=$lane" --network "$name-net" \
    -e POSTGRES_USER=jira -e POSTGRES_DB=jira -e POSTGRES_PASSWORD="$(cat "$STATE/pgpass")" \
    -e POSTGRES_INITDB_ARGS="--encoding=UTF8 --lc-collate=C --lc-ctype=C" \
    -v "$name-pg:/var/lib/postgresql/data" "$PG_IMAGE" >/dev/null
  podman run -d --name "$name" --label "aurora.lane=$lane" --network "$name-net" \
    -p "127.0.0.1:$PORT:8080" -v "$name-home:/var/atlassian/application-data/jira" \
    -e JVM_MINIMUM_MEMORY=1024m -e JVM_MAXIMUM_MEMORY=2048m --memory 4g "$IMAGE" >/dev/null
  wait_state 'FIRST_RUN|RUNNING'
  echo "jira-dc.sh: up at $BASE"
}

JAR=$STATE/cookies

token() { sed -n 's/.*atlassian.xsrf.token\t//p' "$JAR" | tail -1; }

step() { # page then form fields; fails when Jira answers an error page
  local page=$1 code
  shift
  local args=()
  local f
  for f in "$@"; do args+=(--data-urlencode "$f"); done
  code=$(curl -s -m 900 -b "$JAR" -c "$JAR" -o "$STATE/step.html" -w '%{http_code}' \
    -H 'X-Atlassian-Token: no-check' "${args[@]}" --data-urlencode "atl_token=$(token)" \
    "$BASE/secure/$page")
  echo "jira-dc.sh: $page -> $code"
  case $code in 2* | 3*) ;; *) return 1 ;; esac
}

admin() { # curl as the administrator
  curl -s -m 900 -u "admin:$ADMIN_PASSWORD" -H 'X-Atlassian-Token: no-check' "$@"
}

restart() {
  podman restart "$name" >/dev/null
  wait_state RUNNING
  # RUNNING comes a little before the REST API answers.
  local _
  for _ in $(seq 1 120); do
    if [ "$(admin -o /dev/null -w '%{http_code}' "$BASE/rest/api/2/myself")" = 200 ]; then return 0; fi
    sleep 5
  done
  echo "jira-dc.sh: the REST API did not answer" >&2
  return 1
}

setup() {
  : "${JIRA_LICENSE_FILE:?set JIRA_LICENSE_FILE to the file holding the testing licence}"
  curl -s -b "$JAR" -c "$JAR" -L -o /dev/null "$BASE/secure/SetupDatabase!default.jspa"
  # Creates the schema: several minutes.
  step SetupDatabase.jspa databaseOption=external databaseType=postgres72 \
    "jdbcHostname=$name-pg" jdbcPort=5432 jdbcDatabase=jira jdbcUsername=jira \
    "jdbcPassword=$(cat "$STATE/pgpass")" schemaName=public testingConnection=false
  step SetupApplicationProperties.jspa title=throwaway mode=private "baseURL=$BASE" nextStep=true
  step SetupAdminAccount.jspa fullname=Admin email=admin@example.org username=admin \
    "password=$ADMIN_PASSWORD" "confirm=$ADMIN_PASSWORD"
  step SetupMailNotifications.jspa noemail=true
  # 10.3.28 stays locked ("ERROR") after an Automation upgrade task fails during the database
  # step; a restart clears it. Group-restricted comments are off by default.
  podman exec "$name" sh -c \
    'echo jira.comment.level.visibility.groups=true >>/var/atlassian/application-data/jira/jira-config.properties'
  restart
  # The licence goes in a request body made from the file, never on a command line.
  (umask 077 && jq -n --rawfile k "$JIRA_LICENSE_FILE" '{licenseKey: ($k | gsub("\\s"; ""))}' \
    >"$STATE/license.json")
  local valid
  valid=$(admin -H 'Content-Type: application/vnd.atl.plugins+json' --data-binary "@$STATE/license.json" \
    "$BASE/rest/plugins/applications/1.0/installed/jira-software/license" | jq -r '.license.valid')
  rm -f "$STATE/license.json"
  [ "$valid" = true ] || { echo "jira-dc.sh: Jira did not take the licence" >&2 && return 1; }
  echo "jira-dc.sh: ready at $BASE (admin / the password in JIRA_ADMIN_PASSWORD)"
}

down() {
  podman rm -f -v "$name" "$name-pg" >/dev/null 2>&1 || true
  podman volume rm "$name-home" "$name-pg" >/dev/null 2>&1 || true
  podman network rm "$name-net" >/dev/null 2>&1 || true
  rm -rf "$STATE"
  echo "jira-dc.sh: removed"
}

case $cmd in
up) up ;;
setup) setup ;;
down) down ;;
*) echo "usage: jira-dc.sh up|setup|down <lane>" >&2 && exit 2 ;;
esac
