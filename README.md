# jsr.io

<img src="./frontend/static/logo.png" width="200" align="right" alt="the jsr logo">

This is the source code for https://jsr.io, the new JavaScript registry.

<!--deno-fmt-ignore-start-->
> [!IMPORTANT]
> The rest of this README is only relevant to those interested in contributing
> to the jsr.io registry. If you are looking for information on how to use the
> registry, please see https://jsr.io/docs.
<!--deno-fmt-ignore-end-->

## Project Information

[![OpenSSF Scorecard](https://api.scorecard.dev/projects/github.com/jsr-io/jsr/badge)](https://scorecard.dev/viewer/?uri=github.com/jsr-io/jsr)

**Goals**

- Robust
- Low maintenance
- Cheap
- Open source

**Implementation details**

- Modules and package metadata are stored on Cloudflare R2
- npm compatibility tarballs are stored on Cloudflare R2
- Management API is implemented in Rust and runs as a Cloudflare Worker
- Frontend uses Fresh and runs as a Cloudflare Worker
- https://jsr.io, https://api.jsr.io, and https://npm.jsr.io are served by a
  Cloudflare Workers worker (the LB)
  - Module, package metadata, and npm tarballs are served directly from R2
  - /api requests are proxied to the management API
  - All other requests are proxied to the frontend Worker via a service binding
    (no public URL hop)
- Data is stored in PostgreSQL (using Google Cloud SQL)
  - The database is highly available
  - Not used for serving registry requests
- Search powered by Algolia
- Distributed tracing using Cloudflare Workers Observability

For a detailed breakdown of the system, see
[architecture.md](./architecture.md).

## Getting started (frontend only)

If you are just interested in making changes to the frontend, you can run the
frontend in a development mode that connects to the production API.

### Prerequisites

- Clone this repo
- Install Deno (https://deno.com)

### Setup

Run the frontend setup to add the required `/etc/hosts` entries:

```sh
deno task dev setup frontend
```

### Running jsr

1. `deno task prod:frontend`

You can view the registry at `http://jsr.test`. This frontend is connected to
the production API - use it with the same care that you would use the live
registry.

## Getting started (entire stack)

In this mode, you will run the frontend and the API locally. This is useful for
making changes to the API.

### Prerequisites

- Clone this repo
- Install Deno (https://deno.com)
- Install Rust (https://rustup.rs/) and
  `cargo install worker-build@0.9.0 --locked`
- Install Node.js (https://nodejs.org), which runs `wrangler`
- On Linux: install `docker` & `docker-compose`
- On macOS: install PostgreSQL (`brew install postgresql`)

- Set up `api/.env` file:
  - For **@denoland employees**: Download the `.env` file from 1Password (it's
    named `jsr local .env`), and set up `DATABASE_URL` to point to your local
    Postgres database.
  - For **everyone else**:
    1. Create a GitHub App (https://github.com/settings/apps/new)
       - Callback URL: "http://jsr.test/login/callback"
       - Check "Request user authorization (OAuth) during installation"
       - Disable "Webhook"
       - Set "Account permissions" > "Email addresses" to "Read-only"
    2. Copy `api/.env.example` to `api/.env`
    3. Set `GITHUB_CLIENT_ID` and `GITHUB_CLIENT_SECRET` to the values from the
       GitHub App you created in step 1.
    4. Set `DATABASE_URL` to point to your local Postgres database.

### Setup

Run the setup command to verify prerequisites, configure `/etc/hosts`, and
create the database:

```sh
deno task dev setup
```

This will:

- Check that all required tools are installed (Deno, Cargo, the
  `wasm32-unknown-emscripten` target, worker-build, Node.js, Docker/Postgres)
- Add `jsr.test`, `api.jsr.test`, and `npm.jsr.test` to `/etc/hosts` (and the
  Windows hosts file if running under WSL)
- Install frontend dependencies
- Copy `api/.env.example` to `api/.env` if it doesn't exist
- Create the `registry` database

### Running jsr

Start everything in a single terminal:

```sh
deno task dev
```

This migrates the database, then runs the LB, API and tasks Workers together
under `wrangler dev` on port 80, with local R2 buckets, queues and Hyperdrive
pointed at the `DATABASE_URL` in `api/.env`. The frontend runs as the Fresh dev
server on port 8000 and the LB forwards page requests to it. The Workers are
rebuilt as wasm when their Rust sources change; a rebuild takes a few seconds,
the first one a minute or two. Local R2 and queue state is kept in
`.wrangler/state`.

On Linux, if you manage PostgreSQL outside of Docker:

```sh
deno task dev --no-docker-postgres
```

While running, type commands into the prompt at the bottom:

- `restart <name|all>` - restart a process (or all)
- `help` - show available commands
- `quit` / Ctrl+C - shutdown all and exit

You can also run a single service standalone:

```sh
deno task dev start <name> [args...]
```

You can view the registry at `http://jsr.test`. The API can be found at
`http://api.jsr.test`.

### Publishing a package to the local dev environment

1. Create a new directory with a `deno.json`
2. `cd` into that directory
3. Run `JSR_URL=http://jsr.test deno publish`

### Populating local dev environment with additional data

It may be helpful to have a large variety of packages published to your local
dev environment to simulate a live environment. The quickest way to fill the
registry with data is to publish
[deno_std](https://github.com/denoland/deno_std) to the registry. This can be
done via the following steps:

1. Make sure to
   [make yourself a staff user/admin](#making-yourself-a-staff-useradmin).
2. Navigate to your profile page and copy the UUID from the URL.
3. Assign the `std` scope to your user through the
   [admin panel](http://jsr.test/admin/scopes/assign) by using the UUID from the
   previous step.
4. Clone https://github.com/denoland/deno_std in the same parent folder as the
   `jsr` project.
5. Run `JSR_URL=http://jsr.test deno publish` to publish all of the @std
   packages to your local dev environment.

### Making yourself a staff user/admin

1. Run `psql registry`
2. Run `SELECT name, github_id FROM users;`
3. You should see a table with your name and GitHub ID. Copy your GitHub ID.
4. Run `UPDATE users SET is_staff = true WHERE github_id = xxxxxxx;`, replacing
   `xxxxxxx` with your copied GitHub ID from the previous step.
5. You should see a success message confirming one row has been updated.

### Migrating the database

`deno task dev` applies any pending migrations from `shared/migrations` before
it starts the Workers. To migrate again while it runs, type `restart setup`.

### Loading bad words

To load bad words into the database:

1. Download https://cloud.google.com/sql/docs/postgres/sql-proxy
2. Run in a terminal `cloud-sql-proxy -g [database connection string] -p 5433`
3. Create a `bad_words.sql` file, with the contents as:

```sql
INSERT INTO bad_words (word) VALUES
    ('word_1'),
    -- more words
    ('word_2');
```

4. In a separate terminal window run
   `psql postgres://127.0.0.1:5433/registry --user [your username] -f bad_words.sql`,
   and provide the password for the provided username.

### Contributing to documentation generation

The documentation generation is done via
[`deno_doc`](https://github.com/denoland/deno_doc).

To be able to use a local `deno_doc` clone in jsr, you need to add this to the
root `Cargo.toml` in this repository:

```toml
[patch.crates-io]
deno_doc = { path = "../deno_doc" }
```

Please make sure that the version of `deno_doc` you have locally is the same
version as the one referenced in `api/Cargo.toml`, else the patching will not
work.

Please open PRs in the `deno_doc` repository when it is changes that should
affect the overall documentation generation system, even if it is only for css
changes, with a few minor exceptions when the css changes are related to the
integration and layouting specific for jsr alone.

For more information on how the HTML documentation generation works and how to
locally work on it, please see the
[HTML development section](https://github.com/denoland/deno_doc?tab=readme-ov-file#html-generation)
of `deno_doc`.

### Per-branch databases

The `db:switch` tool lets you work on multiple branches without clobbering your
main development database. Each branch gets its own PostgreSQL database.

```sh
deno task db:switch switch     # switch to branch db copied from main
deno task db:switch empty      # switch to an empty branch db
deno task db:switch main       # switch back to the main database
deno task db:switch current    # show which database is active
deno task db:switch list       # list all branch databases
deno task db:switch clean      # drop all branch databases
```

The `switch` and `empty` commands write an `api/.env.local` override file. Use
`--method=export` to print an `export` command instead. Restart `deno task dev`
after switching.
