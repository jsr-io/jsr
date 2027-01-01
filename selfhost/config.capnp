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
        bindings = .backendBindings,
        cacheApiOutbound = "cache",
      )
    ),

    ( name = "tasks",
      worker = (
        modules = [
          ( name = "index.js", esModule = embed "../tasks/build/index.js" ),
          ( name = "index_bg.wasm", wasm = embed "../tasks/build/index_bg.wasm" ),
        ],
        compatibilityDate = "2026-09-02",
        bindings = .backendBindings,
        cacheApiOutbound = "cache",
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
          ( name = "ALGOLIA_APP_ID", fromEnvironment = "ALGOLIA_APP_ID" ),
          ( name = "ALGOLIA_PACKAGES_SEARCH_API_KEY", fromEnvironment = "ALGOLIA_PACKAGES_SEARCH_API_KEY" ),
          ( name = "ALGOLIA_PACKAGES_INDEX", fromEnvironment = "ALGOLIA_PACKAGES_INDEX" ),
          ( name = "ALGOLIA_DOCS_SEARCH_API_KEY", fromEnvironment = "ALGOLIA_DOCS_SEARCH_API_KEY" ),
          ( name = "ALGOLIA_DOCS_INDEX", fromEnvironment = "ALGOLIA_DOCS_INDEX" ),
          ( name = "TURNSTILE_SITE_KEY", fromEnvironment = "TURNSTILE_SITE_KEY" ),
        ],
        cacheApiOutbound = "cache",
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
    ( name = "r2-blobs", bucket = ( path = "r2", localDisk = "data" ) ),

    ( name = "queues",
      worker = (
        modules = [ ( name = "queues.js", bundled = "/workerd/queues.js" ) ],
        compatibilityDate = "2026-01-01",
        compatibilityFlags = ["service_binding_extra_handlers"],
        bindings = [
          ( name = "SHARD", durableObjectNamespace = "QueueShard" ),
          ( name = "CONSUMERS", json = embed "queues.json" ),
          ( name = "tasks", service = "tasks" ),
        ],
        durableObjectNamespaces = [
          ( className = "QueueShard", uniqueKey = "QueueShard", enableSql = true ),
        ],
        durableObjectStorage = ( localDisk = "data" ),
      )
    ),

    ( name = "cron",
      worker = (
        modules = [ ( name = "cron.js", bundled = "/workerd/cron.js" ) ],
        compatibilityDate = "2026-01-01",
        compatibilityFlags = ["service_binding_extra_handlers"],
        bindings = [
          ( name = "SCHEDULE", durableObjectNamespace = "Schedule" ),
          ( name = "CRONS", json = embed "crons.json" ),
          ( name = "tasks", service = "tasks" ),
        ],
        durableObjectNamespaces = [
          ( className = "Schedule", uniqueKey = "Schedule", enableSql = true ),
        ],
        durableObjectStorage = ( localDisk = "data" ),
      )
    ),

    ( name = "data", disk = ( path = "data", writable = true ) ),
    ( name = "cache", cache = ( path = "data/cache" ) ),
    ( name = "postgres", external = ( address = "127.0.0.1:5432", tcp = () ) ),
  ],

  sockets = [ ( name = "http", address = "*:8787", http = (), service = "lb" ) ],
);

const backendBindings :List(Workerd.Worker.Binding) = [
  ( name = "NO_COLOR", text = "true" ),
  ( name = "S3_REGION", text = "auto" ),
  ( name = "S3_ENDPOINT", text = "http://unused" ),
  ( name = "S3_ACCESS_KEY", text = "unused" ),
  ( name = "S3_SECRET_KEY", text = "unused" ),
  ( name = "REGISTRY_URL", fromEnvironment = "REGISTRY_URL" ),
  ( name = "NPM_URL", fromEnvironment = "NPM_URL" ),
  ( name = "FALLBACK_REGISTRY_URL", fromEnvironment = "FALLBACK_REGISTRY_URL" ),
  ( name = "GITHUB_CLIENT_ID", fromEnvironment = "GITHUB_CLIENT_ID" ),
  ( name = "GITHUB_CLIENT_SECRET", fromEnvironment = "GITHUB_CLIENT_SECRET" ),
  ( name = "GITLAB_CLIENT_ID", fromEnvironment = "GITLAB_CLIENT_ID" ),
  ( name = "GITLAB_CLIENT_SECRET", fromEnvironment = "GITLAB_CLIENT_SECRET" ),
  ( name = "ALGOLIA_APP_ID", fromEnvironment = "ALGOLIA_APP_ID" ),
  ( name = "ALGOLIA_WRITE_API_KEY", fromEnvironment = "ALGOLIA_WRITE_API_KEY" ),
  ( name = "ALGOLIA_PACKAGES_INDEX", fromEnvironment = "ALGOLIA_PACKAGES_INDEX" ),
  ( name = "ALGOLIA_SYMBOLS_INDEX", fromEnvironment = "ALGOLIA_SYMBOLS_INDEX" ),
  ( name = "TURNSTILE_SECRET_KEY", fromEnvironment = "TURNSTILE_SECRET_KEY" ),
  ( name = "HYPERDRIVE",
    hyperdrive = ( designator = "postgres", database = "registry", user = "user", password = "password", scheme = "postgresql" ) ),
  ( name = "R2_publishing", r2Bucket = ( name = "r2", props = ( json = "{\"bucket\": \"publishing\"}" ) ) ),
  ( name = "R2_modules", r2Bucket = ( name = "r2", props = ( json = "{\"bucket\": \"modules\"}" ) ) ),
  ( name = "R2_docs", r2Bucket = ( name = "r2", props = ( json = "{\"bucket\": \"docs\"}" ) ) ),
  ( name = "R2_npm", r2Bucket = ( name = "r2", props = ( json = "{\"bucket\": \"npm\"}" ) ) ),
  ( name = "R2_ticket_attachments", r2Bucket = ( name = "r2", props = ( json = "{\"bucket\": \"ticket-attachments\"}" ) ) ),
  ( name = "PUBLISH_QUEUE", queue = ( name = "queues", props = ( json = "{\"queue\": \"jsr-publish\"}" ) ) ),
  ( name = "NPM_TARBALL_BUILD_QUEUE", queue = ( name = "queues", props = ( json = "{\"queue\": \"jsr-npm-tarball-build\"}" ) ) ),
  ( name = "EMAIL_QUEUE", queue = ( name = "queues", props = ( json = "{\"queue\": \"jsr-email\"}" ) ) ),
  ( name = "TASKS", service = "tasks" ),
  ( name = "SELF", service = "tasks" ),
];
