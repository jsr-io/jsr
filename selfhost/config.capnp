using Workerd = import "/workerd/workerd.capnp";

const config :Workerd.Config = (
  services = [
    ( name = "lb",
      worker = (
        modules = [ ( name = "worker.js", esModule = embed "../lb/dist/main.js" ) ],
        compatibilityDate = "2026-09-02",
        bindings = [
          ( name = "ROOT_DOMAIN", fromEnvironment = "ROOT_DOMAIN" ),
          ( name = "API_DOMAIN", fromEnvironment = "API_DOMAIN" ),
          ( name = "NPM_DOMAIN", fromEnvironment = "NPM_DOMAIN" ),
          ( name = "FALLBACK_ROOT_URL", fromEnvironment = "FALLBACK_ROOT_URL" ),
          ( name = "FALLBACK_NPM_URL", fromEnvironment = "FALLBACK_NPM_URL" ),
          ( name = "MODULES_BUCKET", r2Bucket = ( name = "r2", props = ( json = "{\"bucket\": \"modules\"}" ) ) ),
          ( name = "NPM_BUCKET", r2Bucket = ( name = "r2", props = ( json = "{\"bucket\": \"npm\"}" ) ) ),
          ( name = "API", service = "api" ),
          ( name = "FRONTEND", service = "frontend-assets" ),
        ],
        cacheApiOutbound = "cache",
      )
    ),

    ( name = "api",
      worker = (
        modules = [
          ( name = "index.js", esModule = embed "../api/build/index.js" ),
          ( name = "index_bg.wasm", wasm = embed "../api/build/index_bg.wasm" ),
        ],
        compatibilityDate = "2026-09-02",
        compatibilityFlags = ["nodejs_compat"],
        bindings = [
          .commonVars0, .commonVars1, .commonVars2, .commonVars3, .commonVars4,
          .commonVars5, .commonVars6, .commonVars7, .commonVars8, .commonVars9,
          .commonVars10, .commonVars11, .commonVars12, .commonVars13, .commonVars14,
          .commonVars15, .commonVars16, .commonVars17, .commonVars18, .commonVars19,
          .commonVars20,
          .hyperdrive, .r2Publishing, .r2Modules, .r2Docs, .r2Npm, .r2TicketAttachments,
          .publishQueue, .emailQueue,
          ( name = "TASKS", service = "tasks" ),
        ],
      )
    ),

    ( name = "tasks",
      worker = (
        modules = [
          ( name = "index.js", esModule = embed "../tasks/build/index.js" ),
          ( name = "index_bg.wasm", wasm = embed "../tasks/build/index_bg.wasm" ),
        ],
        compatibilityDate = "2026-09-02",
        compatibilityFlags = ["nodejs_compat"],
        bindings = [
          .commonVars0, .commonVars1, .commonVars2, .commonVars3, .commonVars4,
          .commonVars5, .commonVars6, .commonVars7, .commonVars8, .commonVars9,
          .commonVars10, .commonVars11, .commonVars12, .commonVars13, .commonVars14,
          .commonVars15, .commonVars16, .commonVars17, .commonVars18, .commonVars19,
          .commonVars20,
          .hyperdrive, .r2Publishing, .r2Modules, .r2Docs, .r2Npm, .r2TicketAttachments,
          .publishQueue, .emailQueue,
          ( name = "NPM_TARBALL_BUILD_QUEUE", queue = ( name = "queues", props = ( json = "{\"queue\": \"jsr-npm-tarball-build\"}" ) ) ),
          ( name = "SELF", service = "tasks" ),
        ],
      )
    ),

    ( name = "frontend",
      worker = (
        modules = [
          ( name = "worker.js", esModule = embed "../frontend/_fresh/worker.js" ),
          ( name = "yoga-ZMNYPE6Z.wasm", wasm = embed "../frontend/_fresh/server/yoga-ZMNYPE6Z.wasm" ),
          ( name = "resvg-LFIOYO65.wasm", wasm = embed "../frontend/_fresh/server/resvg-LFIOYO65.wasm" ),
          ( name = "_headers", text = embed "../frontend/_headers" ),
        ],
        compatibilityDate = "2026-05-19",
        compatibilityFlags = ["nodejs_compat"],
        bindings = [
          ( name = "ASSETS", service = ( name = "frontend-assets", entrypoint = "AssetWorker" ) ),
          ( name = "API", service = "api" ),
          ( name = "NO_COLOR", text = "true" ),
          ( name = "FRONTEND_ROOT", fromEnvironment = "REGISTRY_URL" ),
          ( name = "API_ROOT", fromEnvironment = "API_URL" ),
        ],
      )
    ),
    ( name = "frontend-assets",
      assets = (
        path = "../frontend/_fresh/client",
        config = "{\"html_handling\": \"none\", \"not_found_handling\": \"none\"}",
        userWorker = "frontend",
      )
    ),

    ( name = "r2",
      worker = (
        modules = [ ( name = "r2.js", bundled = "/workerd/r2.js" ) ],
        compatibilityDate = "2026-01-01",
        bindings = [ ( name = "BLOBS", service = "r2-blobs" ) ],
      )
    ),
    ( name = "r2-blobs", bucket = ( path = "r2", localDisk = "state" ) ),

    ( name = "queues",
      worker = (
        modules = [ ( name = "queues.js", bundled = "/workerd/queues.js" ) ],
        compatibilityDate = "2026-01-01",
        compatibilityFlags = ["service_binding_extra_handlers"],
        bindings = [
          ( name = "SHARD", durableObjectNamespace = "QueueShard" ),
          ( name = "CONSUMERS", json = "{\"jsr-publish\": {\"consumer\": \"tasks\", \"maxBatchSize\": 1, \"maxBatchTimeout\": 1, \"maxRetries\": 30}, \"jsr-npm-tarball-build\": {\"consumer\": \"tasks\", \"maxBatchSize\": 1, \"maxBatchTimeout\": 1, \"maxRetries\": 30}, \"jsr-email\": {\"consumer\": \"tasks\", \"maxBatchSize\": 1, \"maxBatchTimeout\": 1, \"maxRetries\": 10}}" ),
          ( name = "tasks", service = "tasks" ),
        ],
        durableObjectNamespaces = [
          ( className = "QueueShard", uniqueKey = "QueueShard", enableSql = true ),
        ],
        durableObjectStorage = ( localDisk = "queues-state" ),
      )
    ),
    ( name = "queues-state", disk = ( path = "data/queues", writable = true ) ),

    ( name = "cron",
      worker = (
        modules = [ ( name = "cron.js", bundled = "/workerd/cron.js" ) ],
        compatibilityDate = "2026-01-01",
        compatibilityFlags = ["service_binding_extra_handlers"],
        bindings = [
          ( name = "SCHEDULE", durableObjectNamespace = "Schedule" ),
          ( name = "CRONS", json = "{\"tasks\": [\"*/5 * * * *\", \"*/15 * * * *\", \"15 * * * *\", \"0 0 * * *\", \"0 3 * * *\", \"0 4 * * *\"]}" ),
          ( name = "tasks", service = "tasks" ),
        ],
        durableObjectNamespaces = [
          ( className = "Schedule", uniqueKey = "Schedule", enableSql = true ),
        ],
        durableObjectStorage = ( localDisk = "cron-state" ),
      )
    ),
    ( name = "cron-state", disk = ( path = "data/cron", writable = true ) ),

    ( name = "state", disk = ( path = "data", writable = true ) ),
    ( name = "cache", cache = ( path = "data/cache" ) ),
    ( name = "postgres", external = ( address = "127.0.0.1:5433", tcp = () ) ),
  ],

  sockets = [ ( name = "http", address = "*:8787", http = (), service = "lb" ) ],
);

const hyperdrive :Workerd.Worker.Binding = (
  name = "HYPERDRIVE",
  hyperdrive = ( designator = "postgres", database = "registry", user = "user", password = "password", scheme = "postgresql" ),
);

const r2Publishing :Workerd.Worker.Binding = ( name = "R2_publishing", r2Bucket = ( name = "r2", props = ( json = "{\"bucket\": \"publishing\"}" ) ) );
const r2Modules :Workerd.Worker.Binding = ( name = "R2_modules", r2Bucket = ( name = "r2", props = ( json = "{\"bucket\": \"modules\"}" ) ) );
const r2Docs :Workerd.Worker.Binding = ( name = "R2_docs", r2Bucket = ( name = "r2", props = ( json = "{\"bucket\": \"docs\"}" ) ) );
const r2Npm :Workerd.Worker.Binding = ( name = "R2_npm", r2Bucket = ( name = "r2", props = ( json = "{\"bucket\": \"npm\"}" ) ) );
const r2TicketAttachments :Workerd.Worker.Binding = ( name = "R2_ticket_attachments", r2Bucket = ( name = "r2", props = ( json = "{\"bucket\": \"ticket-attachments\"}" ) ) );

const publishQueue :Workerd.Worker.Binding = ( name = "PUBLISH_QUEUE", queue = ( name = "queues", props = ( json = "{\"queue\": \"jsr-publish\"}" ) ) );
const emailQueue :Workerd.Worker.Binding = ( name = "EMAIL_QUEUE", queue = ( name = "queues", props = ( json = "{\"queue\": \"jsr-email\"}" ) ) );

const commonVars0 :Workerd.Worker.Binding = ( name = "NO_COLOR", text = "true" );
const commonVars1 :Workerd.Worker.Binding = ( name = "S3_REGION", text = "auto" );
const commonVars2 :Workerd.Worker.Binding = ( name = "S3_ENDPOINT", text = "http://unused" );
const commonVars3 :Workerd.Worker.Binding = ( name = "S3_ACCESS_KEY", text = "unused" );
const commonVars4 :Workerd.Worker.Binding = ( name = "S3_SECRET_KEY", text = "unused" );
const commonVars5 :Workerd.Worker.Binding = ( name = "REGISTRY_URL", fromEnvironment = "REGISTRY_URL" );
const commonVars6 :Workerd.Worker.Binding = ( name = "NPM_URL", fromEnvironment = "NPM_URL" );
const commonVars7 :Workerd.Worker.Binding = ( name = "GITHUB_CLIENT_ID", fromEnvironment = "GITHUB_CLIENT_ID" );
const commonVars8 :Workerd.Worker.Binding = ( name = "GITHUB_CLIENT_SECRET", fromEnvironment = "GITHUB_CLIENT_SECRET" );
const commonVars9 :Workerd.Worker.Binding = ( name = "GITLAB_CLIENT_ID", fromEnvironment = "GITLAB_CLIENT_ID" );
const commonVars10 :Workerd.Worker.Binding = ( name = "GITLAB_CLIENT_SECRET", fromEnvironment = "GITLAB_CLIENT_SECRET" );
const commonVars11 :Workerd.Worker.Binding = ( name = "FALLBACK_REGISTRY_URL", fromEnvironment = "FALLBACK_REGISTRY_URL" );
const commonVars12 :Workerd.Worker.Binding = ( name = "ALGOLIA_APP_ID", fromEnvironment = "ALGOLIA_APP_ID" );
const commonVars13 :Workerd.Worker.Binding = ( name = "ALGOLIA_WRITE_API_KEY", fromEnvironment = "ALGOLIA_WRITE_API_KEY" );
const commonVars14 :Workerd.Worker.Binding = ( name = "ALGOLIA_PACKAGES_INDEX", fromEnvironment = "ALGOLIA_PACKAGES_INDEX" );
const commonVars15 :Workerd.Worker.Binding = ( name = "ALGOLIA_SYMBOLS_INDEX", fromEnvironment = "ALGOLIA_SYMBOLS_INDEX" );
const commonVars16 :Workerd.Worker.Binding = ( name = "TURNSTILE_SECRET_KEY", fromEnvironment = "TURNSTILE_SECRET_KEY" );
const commonVars17 :Workerd.Worker.Binding = ( name = "EMAIL_FROM", fromEnvironment = "EMAIL_FROM" );
const commonVars18 :Workerd.Worker.Binding = ( name = "EMAIL_FROM_NAME", fromEnvironment = "EMAIL_FROM_NAME" );
const commonVars19 :Workerd.Worker.Binding = ( name = "SERVICE_ACCOUNT_TOKEN", fromEnvironment = "SERVICE_ACCOUNT_TOKEN" );
const commonVars20 :Workerd.Worker.Binding = ( name = "DEPLOYMENT_ENVIRONMENT", text = "self-hosted" );
