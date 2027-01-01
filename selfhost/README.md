# Self-hosting

This runs the Workers we deploy to Cloudflare (lb, api, tasks and frontend) on
[workerd](https://github.com/cloudflare/workerd), with Postgres next to it.

```sh
cd selfhost
cp .env.example .env
docker compose up -d
```

Before starting, set your domains in `.env` and fill in a GitHub or GitLab OAuth
app (or both). The callback URLs are
`<REGISTRY_URL>/login/callback/<github|gitlab>` and
`<REGISTRY_URL>/connect/callback/<github|gitlab>`. The registry listens on port
8787.

Packages the registry doesn't host are served from jsr.io. Use it with
`JSR_URL=<REGISTRY_URL>` in Deno and `@jsr:registry=<NPM_URL>` in `.npmrc`.
Deno doesn't install versions published in the last 24 hours by default, so set
`"minimumDependencyAge"` in `deno.json` to use new ones sooner.
