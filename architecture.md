# Architecture

This document describes the high-level architecture of jsr.io, the JavaScript
registry. It is intended for both contributors looking to understand the
codebase and users curious about how the system works.

## Overview

jsr.io is composed of four main components:

1. **API** — a Rust backend that handles all business logic, deployed as a
   Cloudflare Worker, with background tasks on a second one
2. **Frontend** — a Fresh (Deno + Preact) server-rendered web application,
   bundled and deployed as a Cloudflare Worker
3. **Load Balancer** — a Cloudflare Worker that routes requests
4. **Database** — PostgreSQL for metadata storage

Module source code, generated documentation, and npm compatibility tarballs are
stored in Cloudflare R2 (S3-compatible object storage). The database is _not_
used for serving registry requests — it only stores metadata and user data.

```mermaid
graph LR
    Worker["Cloudflare Worker<br/>(Load Balancer)"]

    Worker --> Frontend["Frontend Worker<br/>(Fresh / Preact)"]
    Worker --> API["API Worker<br/>(Rust, wasm)"]
    Worker --> R2["Cloudflare R2<br/>(modules, docs, npm)"]

    Frontend --> API
    Frontend -. "search" .-> Algolia["Algolia Search"]

    API --> R2
    API -- "Hyperdrive" --> Postgres["PostgreSQL"]
    API --> Algolia
    API -- "enqueue" --> Queues["Cloudflare Queues"]
    Queues --> Tasks["Tasks Worker<br/>(Rust, wasm)"]
    Cron["Cron Triggers"] --> Tasks

    Tasks --> R2
    Tasks -- "Hyperdrive" --> Postgres
    Tasks --> Algolia
    Tasks --> Email["Cloudflare Email Sending"]
```

## Request Routing

The Cloudflare Worker in `lb/` is the entry point for all traffic. It inspects
the hostname and path to route each request:

| Request                                                      | Routed to         |
| ------------------------------------------------------------ | ----------------- |
| `api.jsr.io/*`                                               | API Worker        |
| `jsr.io/api/*`                                               | API Worker        |
| `npm.jsr.io/*`                                               | R2 npm bucket     |
| `jsr.io/@scope/pkg/meta.json`, `jsr.io/@scope/pkg/version/*` | R2 modules bucket |
| Everything else on `jsr.io`                                  | Frontend Worker   |

The worker also handles CORS, security headers (including a strict Content
Security Policy for module files), bot detection for SEO, and download analytics
via the Cloudflare Analytics Engine.

## API (`api/`, `tasks/`, `shared/`)

The API is a Rust HTTP server built with Hyper and axum. It is the single source
of truth for all write operations and business logic. It is split into three
crates:

- **`api/`** — the HTTP API. Built for `wasm32-unknown-emscripten` by
  `tools/build-worker.sh` and deployed as the API Worker, which serves all API
  traffic. The load balancer and the frontend reach it through `API` service
  bindings. Each request runs on its own tokio runtime.
- **`tasks/`** — the background tasks, built and deployed the same way as the
  Tasks Worker. Its `queue` handler runs the tasks delivered by Cloudflare
  Queues (publishing, npm tarball builds, emails) and its `scheduled` handler
  the periodic ones, on Cron Triggers. Both hand the task to the worker's own
  `fetch` handler through a `SELF` service binding, because placement only
  applies to `fetch` handlers. The `fetch` handler serves the `/tasks` routes,
  to those and to the API Worker over the `TASKS` service binding, for the work
  the API needs done right away (`api/src/task_dispatch.rs`).
- **`shared/`** — what both use: the database, storage, external service
  clients, models and the Workers runtime bindings. The workers reach PostgreSQL
  through a Hyperdrive binding, R2 through bucket bindings, and other services
  through the runtime's `fetch` (`worker_js.rs`).

Natively, `cargo run` in `api/` and in `tasks/` starts each as an HTTP server,
which the tests use. Without queues, the API asks the tasks server (`TASKS_URL`)
to run a task where the worker would queue it. Local development runs the
Workers instead, see [Local Development](#local-development).

### Directory Structure

```
api/
├── src/
│   ├── main.rs              # Entry point, server setup
│   ├── config.rs            # Environment variable configuration
│   ├── api/                 # HTTP endpoint handlers
│   │   ├── package.rs       # Package queries, versions, dependencies
│   │   ├── scope.rs         # Scope management, members, invites
│   │   ├── admin.rs         # Staff-only administration
│   │   ├── authorization.rs # OAuth token management
│   │   ├── self_user.rs     # Current user account
│   │   ├── types.rs         # Request/response types
│   │   └── errors.rs        # Error definitions
│   ├── auth/                # OAuth handlers (GitHub, GitLab)
│   ├── docs.rs              # Documentation rendering (deno_doc)
│   ├── emails/              # Email templates
│   ├── iam.rs               # Permissions and access control
│   ├── provenance.rs        # Package provenance verification
│   └── task_dispatch.rs     # Client for the tasks service
├── wrangler.toml            # Local `wrangler dev` configuration for the Worker
└── Cargo.toml
tasks/
├── src/
│   ├── main.rs              # Entry point: HTTP server, queue and cron handlers
│   ├── tasks.rs             # Background task handlers
│   ├── publish.rs           # Publishing pipeline
│   ├── tarball.rs           # Tarball processing
│   ├── analysis.rs          # Code analysis
│   └── npm/                 # NPM compatibility tarball generation
├── wrangler.toml
└── Cargo.toml
shared/
├── src/
│   ├── db/                  # Database queries (tokio-postgres)
│   ├── models.rs            # Database models
│   ├── ids.rs               # Type-safe identifiers
│   ├── docs.rs              # Documentation generation (deno_doc)
│   ├── external/            # External service clients (Cloudflare, Algolia)
│   ├── emails.rs            # Email delivery
│   ├── s3.rs                # R2/S3 storage operations
│   ├── task_queue.rs        # Rate-limited background job queue
│   ├── tracing.rs           # Logging and OpenTelemetry setup
│   ├── worker_js.rs         # Worker only: fetch, R2 and Hyperdrive bindings
│   └── worker_spans.rs      # Worker only: tracing spans as Workers trace spans
├── migrations/              # SQL migration files
└── Cargo.toml
```

### Key Responsibilities

- **Authentication**: OAuth 2.0 with GitHub and GitLab. Sessions are managed via
  JWTs and stored in the database.
- **Publishing**: Receives tarballs from `deno publish`, validates metadata and
  files, uploads to R2, generates documentation, and indexes in Algolia.
- **Package management**: CRUD operations for scopes, packages, versions, and
  members.
- **NPM compatibility**: Generates npm-compatible tarballs so JSR packages can
  be consumed by npm, yarn, pnpm, vlt, and bun.
- **Search indexing**: Pushes package metadata, symbols, and documentation to
  Algolia for full-text search.
- **Background tasks**: Long-running work (publishing, npm tarball generation)
  is queued via Cloudflare Queues and processed asynchronously.

### Key Dependencies

- **tokio-postgres / deadpool-postgres** — PostgreSQL client and connection pool
- **hyper + axum** — HTTP server and routing
- **deno_doc / deno_ast / deno_graph** — documentation generation and dependency
  analysis
- **rusty-s3** — Cloudflare R2 / S3 integration (native; the Worker uses R2
  bindings)
- **workers-rs / wasm-bindgen** — the Worker's bindings to the Workers runtime
- **opentelemetry** — distributed tracing (native only)
- **jemalloc** — memory allocator (native only, with profiling support)

## Frontend (`frontend/`)

The frontend is a [Fresh](https://fresh.deno.dev/) application using Preact and
Tailwind CSS. It uses Fresh's
[islands architecture](https://fresh.deno.dev/docs/concepts/islands) — pages are
server-rendered by default, and only interactive components ("islands") ship
JavaScript to the browser.

In production the frontend ships as its own Cloudflare Worker:

- `frontend/build.ts` runs the Fresh vite build, mirrors the merged static tree
  (`frontend/static/`, `_fresh/{client,static}/`, and `frontend/docs/*.md` under
  `_jsr_docs/`) into `_fresh/assets/`, then bundles `frontend/server.entry.ts`
  into `_fresh/worker.js` via `deno bundle`.
- `frontend/shim/deno.ts` polyfills the subset of `Deno.*` (env, file reads,
  inspect, stat/open) needed by the Fresh server at runtime, with file reads
  forwarded to the Workers ASSETS binding.
- Static files are served by the Workers Assets binding (asset-first routing).
  Dynamic routes fall through to the worker.
- Syntax highlighting happens here, server-side, with Prism
  (`utils/source_highlight.ts`): the file view highlights the raw source the API
  returns, and docs code blocks, which the API emits unhighlighted with a
  `data-lang` attribute, are highlighted as the docs payload is loaded.

Environment variables (`API_ROOT`, `FRONTEND_ROOT`, the `ALGOLIA_*` keys, etc.)
are configured as `plain_text` bindings on the worker by Terraform; no
`wrangler` interaction is needed.

### Directory Structure

```
frontend/
├── routes/                 # File-based routing
│   ├── _app.tsx            # Root layout
│   ├── _middleware.ts      # Auth and request context
│   ├── index.tsx           # Homepage
│   ├── packages.tsx        # Package search/list
│   ├── @[scope]/           # Scope pages (dynamic route)
│   ├── package/            # Package detail, docs, versions, source
│   ├── account/            # User account settings, tokens, invites
│   ├── admin/              # Staff admin dashboard
│   ├── docs/               # Registry documentation
│   └── publishing/         # Publish status tracking
├── islands/                # Interactive Preact components
│   ├── GlobalSearch.tsx    # Search bar with Algolia
│   ├── UserMenu.tsx        # User dropdown
│   ├── CopyButton.tsx      # Click-to-copy
│   └── ...
├── components/             # Server-rendered components
│   ├── doc/                # Documentation rendering
│   ├── Header.tsx
│   ├── PackageHit.tsx
│   └── ...
├── docs/                   # Markdown documentation content
├── utils/                  # Shared utilities
├── static/                 # Static assets (images, CSS)
└── deno.json
```

### Key Features

- **Server-side rendering** for fast initial loads and SEO
- **Islands architecture** — only interactive components are hydrated in the
  browser
- **Search** — global package/docs search via Algolia; in-package symbol search
  runs client-side with Orama and highlighting
- **Documentation rendering** — HTML docs generated by the API are displayed
  with breadcrumb navigation and symbol search
- **Dark mode** support via Tailwind

## Load Balancer (`lb/`)

A Cloudflare Worker that acts as the edge router. See
[Request Routing](#request-routing) above for the routing table.

Key files:

- `main.ts` — request routing logic
- `proxy.ts` — proxy to backends (service bindings for the API and frontend
  Workers) and R2
- `headers.ts` — security headers, CORS, CSP
- `bots.ts` — bot/crawler detection
- `analytics.ts` — download tracking
- `dev.ts` — local development entry, which sends frontend requests to the Fresh
  dev server (used by `deno task dev`)

## Database

PostgreSQL stores all metadata. Module source files are _not_ stored in the
database — they live in R2.

### Core Tables

| Table                          | Purpose                                             |
| ------------------------------ | --------------------------------------------------- |
| `users`                        | User accounts (linked to GitHub/GitLab via OAuth)   |
| `scopes`                       | Package namespaces (e.g., `@std`)                   |
| `scope_members`                | Scope ownership and membership                      |
| `packages`                     | Package metadata within a scope                     |
| `package_versions`             | Published versions with semver sorting              |
| `package_files`                | File manifest (paths, sizes, checksums) per version |
| `package_version_dependencies` | Dependency graph (jsr, npm, node, http)             |
| `publishing_tasks`             | Tracks publish jobs through their lifecycle         |
| `npm_tarballs`                 | NPM compatibility tarball records                   |
| `authorizations`               | OAuth tokens and personal access tokens             |
| `download_counts`              | JSR and npm download metrics                        |
| `audit_log`                    | Administrative action history                       |
| `email_deliveries`             | Outbox for outgoing email, delivered by a queue     |
| `tickets`                      | Support tickets, opened on the web or by email      |
| `ticket_messages`              | Messages on a ticket, in either direction           |
| `ticket_attachments`           | Files that arrived attached to an inbound email     |

Migrations are in `shared/migrations/` and applied by `registry_api setup`
(`shared/src/db/migrate.rs`), which the deploy runs from CI before the new
version serves. CI builds `target/release/registry_api` in the `api-setup` job;
a local `terraform apply` runs the same path, so build it first with
`cargo build --release -p registry_api`. Its output can hold database values, so
it goes to the private `<project>-setup-logs` R2 bucket, kept for 30 days. If
the upload fails, a local apply keeps it in `terraform/api-setup.log`; in CI it
is lost. The deploy log only shows a one-line result, the object's key and the
upload's status. `cargo run` applies the migrations at startup. Version columns
natural collation so `1.10.0` sorts after `1.9.0`.

## Support tickets

A ticket is opened either through the web UI by a signed-in user, or by anyone
emailing the support address. Cloudflare Email Routing hands inbound mail to the
API worker's `email` handler (`api/src/main.rs`), which files it through
`api/src/inbound_email.rs`.

An email-opened ticket has no `creator` — it belongs to `reporter_email` until
somebody claims it with the token from the auto-reply, which binds it to their
account. Every ticket email is sent under a `Message-ID` that is recorded on the
message it announces, so a reply's `In-Reply-To` / `References` headers identify
the ticket it belongs to; the `TICKET-YYYYMMDD-XXXXX` number in the subject is
the fallback for clients that drop those headers.
`ticket_messages.email_message_id` is unique, which is what makes a redelivered
message a no-op rather than a duplicate.

Whether a sender's address is proven is recorded per message and shown in the
UI. Email Routing checks SPF, DKIM and DMARC when it receives a message and
records the results in an `Authentication-Results` header. A sender counts as
verified when DMARC passed for the single address in `From`. That header is read
only from the server named by `INBOUND_TRUSTED_AUTHSERV_ID`, and only the first
such header, because each hop prepends its own and anyone can put a forged
`Authentication-Results` in the mail they send. Unset the variable and every
sender is recorded as unverified. Only verified senders get the automatic
acknowledgement, and never for bounces or other automated mail.

A reply usually quotes the conversation so far; the quoted history is cut off
before the message is stored.

## Outgoing email

Email is never sent inline in a request. Sending is rendered at the point of the
action and written to `email_deliveries`, then handed to a queue whose messages
run `/tasks/send_email`; that handler sends through the worker's `EMAIL` binding
to Cloudflare Email Sending. A transient failure therefore retries out of band
instead of failing the request that caused the mail — an admin ticket reply is
saved once and delivered independently, rather than returning 500 with the reply
already committed.

The delivery row is committed before the queue is told about it, so a failed
hand-off leaves a row nothing would pick up. `/tasks/sweep_pending_emails`, run
every five minutes by a cron trigger, re-drives those. Re-driving is safe: a row
that has already been sent is skipped. A delivery that keeps failing is
abandoned after eight attempts and kept with its last error rather than deleted;
one Email Sending refuses outright, such as a suppressed recipient, is abandoned
at once. Hitting a rate or daily limit does not count as an attempt.

Email Sending chooses each email's `Message-ID`. A ticket email is queued under
one of our own, recorded on the message it announces; when the send succeeds the
real one replaces it there and in any delivery still waiting that refers to it.
A delivery that refers to one not yet sent waits for it, and each attempt claims
its row first so two attempts never send the same email.

There is no sender natively, so local development and tests send nothing.

## Storage (Cloudflare R2)

Five R2 buckets hold all stored files:

| Bucket               | Contents                                    |
| -------------------- | ------------------------------------------- |
| `publishing`         | Temporary tarball uploads during publish    |
| `modules`            | Published package source files and metadata |
| `docs`               | Generated HTML documentation                |
| `npm`                | NPM compatibility tarballs                  |
| `ticket-attachments` | Files attached to inbound support email     |

The `modules` bucket is served directly through the Cloudflare Worker with
strict access controls — browsers cannot navigate directly to untrusted source
files (they must use appropriate HTTP headers).

## Publishing Flow

This is the core workflow of the registry:

1. A user runs `deno publish` (or uses CI).
2. The CLI packages the source into a tarball and POSTs it to the API.
3. The API validates authorization, metadata (`deno.json`), and file contents.
4. A `publishing_task` record is created with status `pending`.
5. The task is queued to a Cloudflare Queue.
6. A background worker picks it up and:
   - Extracts files from the tarball
   - Uploads source files to the `modules` R2 bucket
   - Generates documentation via `deno_doc` and uploads to the `docs` bucket
   - Analyzes dependencies
   - Updates the database
   - Optionally generates an NPM compatibility tarball
   - Indexes the package in Algolia for search
7. The CLI polls the publishing task endpoint until it succeeds or fails.

## Search

Search is powered by [Algolia](https://www.algolia.com/) with three indexes:

- **Packages** — package name, scope, description
- **Symbols** — exported functions, types, interfaces, classes
- **Documentation** — full-text documentation content

The API pushes updates to Algolia on each publish. The frontend queries Algolia
with a search-only API key directly from the browser for instant results.

The indices, their settings (searchable attributes, faceting, ranking), and the
scoped API keys (one write key for the API, search-only keys for the frontend)
are provisioned declaratively via the Algolia Terraform provider
(`terraform/algolia.tf`). The reindex tools only push documents and inherit
those settings through the atomic index swap.

## Infrastructure

Infrastructure is managed with Terraform in `terraform/` (the Workers,
Hyperdrive, Queues, Cloud SQL, R2 buckets, Cloudflare DNS, Algolia, Turnstile,
and GitHub Actions OIDC).

### Production Deployment

- **API**: Cloudflare Worker (wasm), reaching Cloud SQL through Hyperdrive
- **API background tasks**: the Tasks Worker, from Cloudflare Queues and Cron
  Triggers.
- **Frontend**: Cloudflare Worker (Fresh build, Workers Assets binding)
- **Database**: Google Cloud SQL (PostgreSQL, high availability)
- **Job queues**: Cloudflare Queues (publishing, npm tarball builds, emails)
- **Analytics**: Cloudflare Workers Analytics Engine (download metrics)
- **Tracing**: Workers Observability
- **Email**: Cloudflare Email Service
- **CDN/Edge**: Cloudflare (Worker + R2 + Cache)

## Local Development

The `deno task dev` command (implemented in `tools/dev.ts`) starts the full
stack locally:

1. **PostgreSQL** — via Docker or native install
2. **Database setup** — `registry_api setup` via `cargo run`, as the deploy does
3. **Workers** — the LB, API and tasks Workers in one `wrangler dev` session,
   configured by their `wrangler.toml` files, with local R2 buckets, queues and
   a Hyperdrive binding to the local database. The API and tasks Workers are
   built with a faster, unoptimized profile (`JSR_WORKER_DEV_BUILD=1`).
4. **Frontend** — the Fresh dev server, which the LB forwards page requests to

Local hostnames (`jsr.test`, `api.jsr.test`, `npm.jsr.test`) are configured in
`/etc/hosts` by `deno task dev setup`.

## Tools (`tools/`)

| Script                        | Purpose                                                        |
| ----------------------------- | -------------------------------------------------------------- |
| `dev.ts`                      | Multi-process development orchestrator                         |
| `prod_proxy.ts`               | Proxy for frontend-only development against the production API |
| `algolia_packages_reindex.ts` | Reindex packages in Algolia                                    |
| `algolia_symbols_reindex.ts`  | Reindex symbols in Algolia                                     |
| `algolia_docs_reindex.ts`     | Reindex documentation in Algolia                               |
| `generate_global_symbols.ts`  | Generate Deno global type definitions                          |
| `generate_web_symbols.ts`     | Generate web API type definitions                              |
| `clone_dependency.ts`         | Clone dependencies for offline development                     |
| `migrate_package_meta.ts`     | Database migration utilities                                   |
| `db-switch.ts`                | Per-branch database management (copy, create empty, clean up)  |

## E2E Tests (`e2e/`)

End-to-end tests run against staging or production using `deno test`. They cover
authentication flows, package publishing, scope management, and API contracts.

```sh
deno task e2e:staging   # run against staging
deno task e2e:prod      # run against production
```
