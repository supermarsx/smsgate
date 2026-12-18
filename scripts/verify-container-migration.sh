#!/usr/bin/env bash
# Synthetic integration regression for dedicated ephemeral CI runners only.
set -Eeuo pipefail
pg_tag="${1:?pass PostgreSQL 18.7-alpine or 19.0-alpine}"
# Restrict all inputs before constructing image names.
case "$pg_tag" in 18.7-alpine|19.0-alpine) ;; *) exit 2 ;; esac
pg_major="${pg_tag%%.*}"
oldpg=postgres:16-alpine
newpg="postgres:$pg_tag"
oldredis=redis:7-alpine
newredis=redis:8.12.2-alpine
p="srv-migration-$(cat /proc/sys/kernel/random/uuid)"
art="$(mktemp -d)"
cleanup() {
  local s
  for s in app pg16 pgnew redis7 redisnew refusal; do docker rm -f "$p-$s" >/dev/null 2>&1 || :; done
  for s in pg16 pgnew redis7 redisnew refusal; do docker volume rm "$p-$s" >/dev/null 2>&1 || :; done
  docker network rm "$p" >/dev/null 2>&1 || :
  rm -rf "$art"
}
trap cleanup EXIT
dump_failure() {
  local s
  for s in app pg16 pgnew redis7 redisnew; do
    echo "fixture logs: $s"
    docker logs --tail 35 "$p-$s" 2>&1 || :
  done
}
trap 'echo "Rehearsal failed at script line $LINENO"; dump_failure' ERR
export LC_ALL=C
wait_for() {
  for i in $(seq 1 50); do
    if "$@"; then return 0; fi
    sleep 1
  done
  return 1
}
for image in "$oldpg" "$newpg" "$oldredis" "$newredis"; do
  docker buildx imagetools inspect "$image" | awk -v ref="$image" '/^Digest:/ && !printed {print "REGISTRY_INDEX", ref, $2; printed=1} END {if(!printed) exit 1}'
  docker pull "$image"
  docker image inspect --format 'PULLED {{index .RepoDigests 0}} {{.Os}}/{{.Architecture}} {{json .Config.Volumes}} {{.Config.WorkingDir}} {{.Config.User}}' "$image"
done
test "$(docker image inspect --format '{{json .Config.Volumes}}' "$oldpg")" = '{"/var/lib/postgresql/data":{}}'
test "$(docker image inspect --format '{{json .Config.Volumes}}' "$newpg")" = '{"/var/lib/postgresql":{}}'
docker run --rm "$newpg" sh -ec 'printf "PGDATA=%s\n" "$PGDATA"; test "$PGDATA" = "/var/lib/postgresql/$1/docker"' sh "$pg_major"
docker network create "$p" >/dev/null
for s in pg16 pgnew redis7 redisnew refusal; do docker volume create "$p-$s" >/dev/null; done
db_config=(-e POSTGRES_USER=fixture -e POSTGRES_PASSWORD=fixture-only-password -e POSTGRES_DB=fixture)
pg() { docker exec "$p-$1" psql -Atq -v ON_ERROR_STOP=1 -U fixture -d fixture -c "$2"; }
available_pg() { docker exec "$p-$1" pg_isready -h 127.0.0.1 -U fixture -d fixture >/dev/null 2>&1; }
rr() { docker exec "$p-$1" redis-cli --raw "${@:2}"; }
copy_volume() {
  docker run --rm --network none -v "$p-$1:/src:ro" -v "$p-$2:/target" --entrypoint sh "$oldredis" \
     -ec 'cd /src; tar -cf - . | tar -xf - -C /target'
}
application() {
  docker run -d --name "$p-app" --network "$p" -p 127.0.0.1::8080 \
    -e SYNC_DB_ADAPTER=postgres -e "SYNC_DB_URL=postgres://fixture:fixture-only-password@$p-$1:5432/fixture" \
    -e SYNC_HOTSTORE=redis -e "SYNC_REDIS_URL=redis://$p-$2:6379" \
    -e SYNC_BOOTSTRAP_DEVICE_ID=disposable-fixture -e SYNC_BOOTSTRAP_DEVICE_TOKEN=fixture-token-only \
    -e SYNC_INGEST_DEDUP_TTL_MS=900000 smsgate-migration-fixture:ci >/dev/null
  port="$(docker port "$p-app" 8080/tcp | cut -d: -f2)"
  wait_for curl --max-time 2 -fsS "http://127.0.0.1:$port/readyz" > "$art/ready.json"
  jq -e '.status == "ready" and .checks.storage == "ok" and .checks.hot_store == "ok" and .backends.database == "postgres" and .backends.hot_store == "redis"' "$art/ready.json"
}
ingest() {
  jq -nc --arg id "$1" --arg s "$2" '{events:[{id:$id,device_id:"disposable-fixture",sender:"fixture",content:$s}]}' |
    curl --max-time 5 -fsS -H 'content-type: application/json' \
      -H 'authorization: Bearer fixture-token-only' -H 'x-device-id: disposable-fixture' \
      --data-binary @- "http://127.0.0.1:$port/api/v1/ingest" |
    jq -e --argjson accepted "$3" --argjson deduped "$4" 'if .accepted == $accepted and .deduped == $deduped then true else error("Unexpected fixture ingest counters: \({accepted,deduped})") end'
}
has_data() {
  [[ "$(pg "$1" "SELECT payload::json->>'content' FROM events WHERE id='$2'")" == "$3" ]]
}
has_redis() {
  rr "$1" LRANGE syncserver:events 0 -1 |
    jq -es --arg id "$2" --arg content "$3" 'any(.[]; .id == $id and .content == $content)'
}
has_ttl() {
  local hash ttl
  hash="$(printf %s "$2" | sha256sum | cut -d' ' -f1)"
  ttl="$(rr "$1" PTTL "syncserver:dedup:disposable-fixture:$hash")"
  [[ "$ttl" -gt 0 && "$ttl" -le 900000 ]]
}

docker run -d --name "$p-pg16" --network "$p" "${db_config[@]}" \
  -v "$p-pg16:/var/lib/postgresql/data" "$oldpg" >/dev/null
docker run -d --name "$p-redis7" --network "$p" -v "$p-redis7:/data" "$oldredis" >/dev/null
wait_for available_pg pg16
wait_for bash -c "docker exec '$p-redis7' redis-cli PING | grep -qx PONG"
application pg16 redis7
ingest old-fixture fixture-old 1 0
wait_for has_data pg16 old-fixture fixture-old
has_redis redis7 old-fixture fixture-old
has_ttl redis7 fixture-old
docker rm -f "$p-app" >/dev/null
docker exec "$p-pg16" pg_dump -Fc -U fixture -d fixture > "$art/db.dump"
test -s "$art/db.dump"
test "$(rr redis7 SAVE)" = OK
docker stop "$p-pg16" "$p-redis7" >/dev/null
copy_volume pg16 refusal
copy_volume redis7 redisnew
# The official new image must refuse 16 files at the legacy mount; destructive
# tests only ever see a copy, never the canonical rollback volume.
docker run -d --name "$p-refusal" --network none "${db_config[@]}" \
  -v "$p-refusal:/var/lib/postgresql/data" "$newpg" >/dev/null
code="$(timeout 20 docker wait "$p-refusal")"
test "$code" -ne 0
docker logs "$p-refusal" 2>&1 | grep -Ei 'unused mount/volume|incompatible|old PostgreSQL|older.*database|there appears to be PostgreSQL data'
docker run -d --name "$p-pgnew" --network "$p" "${db_config[@]}" \
  -v "$p-pgnew:/var/lib/postgresql" "$newpg" >/dev/null
docker run -d --name "$p-redisnew" --network "$p" -v "$p-redisnew:/data" "$newredis" >/dev/null
wait_for available_pg pgnew
wait_for bash -c "docker exec '$p-redisnew' redis-cli PING | grep -qx PONG"
docker exec -i "$p-pgnew" pg_restore --exit-on-error --no-owner --no-acl -U fixture -d fixture < "$art/db.dump"
has_data pgnew old-fixture fixture-old
has_redis redisnew old-fixture fixture-old
has_ttl redisnew fixture-old
application pgnew redisnew
ingest old-fixture fixture-old 0 1
ingest new-fixture fixture-new 1 0
wait_for has_data pgnew new-fixture fixture-new
has_redis redisnew new-fixture fixture-new
has_ttl redisnew fixture-new
test "$(rr redisnew SAVE)" = OK
echo "Reopening Redis 8 and SMSGate to prove on-disk fixture retention"
docker rm -f "$p-app" >/dev/null
docker restart "$p-redisnew" >/dev/null
wait_for bash -c "docker exec '$p-redisnew' redis-cli PING | grep -qx PONG"
has_redis redisnew new-fixture fixture-new
has_ttl redisnew fixture-new
application pgnew redisnew
ingest new-fixture fixture-new 0 1
# Rollback reopens the original (never upgraded) volumes and excludes later writes.
docker rm -f "$p-app" >/dev/null
docker start "$p-pg16" "$p-redis7" >/dev/null
wait_for available_pg pg16
wait_for bash -c "docker exec '$p-redis7' redis-cli PING | grep -qx PONG"
application pg16 redis7
has_data pg16 old-fixture fixture-old
test "$(pg pg16 "SELECT count(*) FROM events WHERE id='new-fixture'")" = 0
has_redis redis7 old-fixture fixture-old
! has_redis redis7 new-fixture fixture-new
has_ttl redis7 fixture-old
ingest old-fixture fixture-old 0 1
echo "PASS $pg_tag: /readyz, source snapshot, target writes, Redis restart/dedup, legacy mount refusal, original rollback volumes"
