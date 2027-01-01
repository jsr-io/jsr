# Self-hosting (prototype)

Runs the same four Workers we deploy to Cloudflare (lb, api, tasks, frontend)
under workerd, with workerd's built-in R2, Queues and Cron Triggers keeping
their state in `data/`, and Postgres from `docker-compose.yml`.

Build the Workers from the repo root:

```sh
(cd api && ../tools/build-worker.sh)
(cd tasks && ../tools/build-worker.sh)
(cd lb && deno task build)
(cd frontend && deno task build)
```

Start Postgres and migrate it:

```sh
cd selfhost
docker compose up -d
DATABASE_URL=postgres://user:password@127.0.0.1:5433/registry cargo run --release -p registry_api -- setup
```

Then copy `.env.example` to `.env`, fill in the GitHub OAuth app, and run:

```sh
mkdir -p data/queues data/cron data/cache
set -a && . ./.env && set +a
workerd serve --experimental config.capnp
```

The registry listens on port 8787. Packages this instance doesn't host are
served from jsr.io through the fallback registry settings. Point Deno at it with
`JSR_URL`, and npm with `@jsr:registry=<NPM_URL>` in `.npmrc`. Postgres is
`127.0.0.1:5433` in the config; override it with
`--external-addr postgres=<host:port>`.
