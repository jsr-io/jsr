# Self-hosting

This runs the Workers we deploy to Cloudflare (lb, api, tasks and frontend) on
[workerd](https://github.com/cloudflare/workerd). workerd's built-in R2, Queues
and Cron Triggers keep their state in `data/`, and Postgres runs from
`docker-compose.yml`.

Build the Workers from the repository root:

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
DATABASE_URL=postgres://user:password@127.0.0.1:5432/registry \
  cargo run --release -p registry_api -- setup
```

Copy `.env.example` to `.env`, set your domains, and start the registry on port
8787:

```sh
mkdir -p data/cache
set -a && . ./.env && set +a
workerd serve --experimental config.capnp
```

Sign-in needs a GitHub or GitLab OAuth app, or both. Their callback URLs are
`<REGISTRY_URL>/login/callback/<github|gitlab>` and
`<REGISTRY_URL>/connect/callback/<github|gitlab>`.

Packages the registry doesn't host are served from jsr.io. Use it with
`JSR_URL=<REGISTRY_URL>` in Deno and `@jsr:registry=<NPM_URL>` in `.npmrc`.
Deno doesn't install versions published in the last 24 hours by default, so set
`"minimumDependencyAge"` in `deno.json` to use new ones sooner.

To use another Postgres, pass `--external-addr postgres=<host:port>` and change
the credentials of `HYPERDRIVE` in `config.capnp`.
