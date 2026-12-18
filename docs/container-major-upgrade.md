# PostgreSQL and Redis major-version upgrade gates

The default `docker-compose.yml` is intentionally unchanged. **Do not just edit the image tags on an existing deployment.** The current file publishes database ports to the host without an explicit loopback bind, uses sample settings, and does not explicitly name data volumes. This is a staged operator runbook, not a production deployment template.

## Version and layout

* PostgreSQL 19.0 is the latest GA line at the time of this rehearsal. 18.7 is the latest PostgreSQL 18 release and an alternative compatibility target.
* PostgreSQL 16 Alpine's image expects its data volume at `/var/lib/postgresql/data`. PostgreSQL 18/19 Alpine use a volume at `/var/lib/postgresql` and initialize `PGDATA` at `/var/lib/postgresql/<major>/docker`. These paths are not interchangeable. Do not mount a 16 cluster where the new instance will write.
* Redis 8.12.2 is the current stable target. Mount a named volume explicitly at `/data`. The official Alpine Redis 7 image declares `/data` as a Docker volume, but the verified Redis 8.12.2 Alpine image does not declare any volume, so it will not automatically receive an anonymous one there. Take a snapshot appropriate to the existing persistence mode rather than changing the image attached to the original volume.
* Use the registry manifest index digest alongside each chosen tag and validate the platform-specific image on the deployment architecture. Confirm the application/database/Redis images and precise running versions before any change.

Docker Hub's reported multi-platform manifest index digests (pin these independently of the tag):

| Target | Image index digest |
| --- | --- |
| `postgres:19.0-alpine` | `sha256:6b82e2d3451fb17269ec8993e3aaad8e02f8d729c8c207a0a3cb83a3e938b6b8` |
| `postgres:18.7-alpine` | `sha256:8b91ad9fee480dd9c050dd82285299bd6922db2a7cf19afb00fdb936ec561ce5` |
| `redis:8.12.2-alpine` | `sha256:7c001f908c1ff6b7cb87fabf75dce17abea4de0f4a4a1e26d94a43a7c2a4ddb2` |

## Existing installations: rehearse before cutover

1. Inventory the deployed Compose project, actual image IDs, database names/roles/extensions and Redis persistence settings. Record the volume IDs and mount destinations from the running container metadata. Do not assume Docker reattaches old anonymous volumes after a container is removed. Do not run `compose down -v`, `volume prune`, or renew anonymous volumes during migration.
2. Quiesce *all* application/device writers and drain accepted-but-not-yet-persisted events. Record the last confirmed persisted ID. Back up PostgreSQL logically with a compatible target-major `pg_dump` client and separately preserve roles and other cluster globals; review extensions and restore requirements. Save/verify a Redis RDB snapshot or the complete AOF set, according to configuration, and retain the original untouched volumes. Protect these backups as sensitive data, not CI artifacts.
3. Build a parallel isolated destination with separate named volumes. For PostgreSQL use the parent mount above; restore into the empty target with restore errors treated as failures. Preserve expected ownership/grants, compare record counts and select known synthetic fixture rows. Load only a copy of the Redis backup on the new server and check its keys, types, dedup TTLs and restart persistence. Audit the selected Redis version's licensing and operational policy.
4. Configure a test application instance to point at the new databases. Before redirecting any real traffic, require `/readyz` to report ready with both configured backends, and verify directly that a synthetic submission writes to PostgreSQL and to the Redis ring, that a replay deduplicates, and that Redis preserves its ring and dedup TTLs after restart. Reopen the test application against the restarted Redis, wait for readiness and repeat the replay check; a Redis `PING` alone does not establish that the existing application connection has recovered. Readiness labels alone do not prove successful writes; a fallback may appear healthy.
5. Freeze changes during cutover. Keep the original application endpoint, credentials, images and volumes available. A rollback to old volumes restores the pre-cutover checkpoint only; it excludes writes after cutover. Define whether to reject, buffer, or reconcile those writes before accepting production traffic. Do not attach the new Redis snapshot or PostgreSQL volume to the old binaries to roll back.

For a **fresh** installation, use a distinct project and empty named volumes; do not inherit an existing project's anonymous mounts. Keep both database services on the application's private network and use deployment-owned credentials, not the repository sample password.

## Scope of CI evidence

[Hosted Linux x64 CI](https://github.com/supermarsx/smsgate/actions/runs/50375645899) passed both PostgreSQL targets with Redis 8.12.2. It checked the legacy mount refusal, restoration of the pre-cutover row and Redis data, new application writes and replay rejection, Redis restart with a fresh application connection, and recovery of the original volumes without the post-cutover row. The [earlier run](https://github.com/supermarsx/smsgate/actions/runs/50374586455) failed the first replay check after restarting Redis underneath the still-running application, despite direct checks finding the Redis data and dedup TTL still present. Do not treat hot Redis restart under active application clients as verified.

[The isolated migration script](https://github.com/supermarsx/smsgate/blob/2c0c9e1b403edc4f26131cfad43cb07f4f553131/scripts/verify-container-migration.sh) runs only against isolated synthetic fixtures. It uses a single database with the stock test role and Redis RDB snapshots, not production credentials or data. It does not validate multi-database/global-role restores, third-party extensions, AOF/cluster upgrades, alternate architectures, concurrent live cutover, or replay reconciliation. Treat those as distinct production gates.

References: [PostgreSQL major upgrades](https://www.postgresql.org/docs/19/upgrading.html), [PostgreSQL official image volume layout](https://github.com/docker-library/docs/blob/master/postgres/content.md), [Redis standalone upgrade](https://redis.io/docs/latest/operate/oss_and_stack/install/upgrade/standalone/), and [Compose volume behavior](https://docs.docker.com/reference/cli/docker/compose/down/).
