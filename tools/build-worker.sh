#!/usr/bin/env bash
# Builds the crate in the current directory (api/ or tasks/) as a
# wasm32-unknown-emscripten Worker into build/. Run by wrangler's
# `[build] command`.
set -euo pipefail

if [[ "${JSR_WORKER_PREBUILT:-}" == "1" && -f build/index.js && -f build/index_bg.wasm ]]; then
  exit 0
fi

if [[ -z "${EMSDK_PYTHON:-}" ]] && ! python3 -c 'import sys; sys.exit(sys.version_info < (3, 10))' 2>/dev/null; then
  for python in "${XDG_CACHE_HOME:-$HOME/.cache}"/worker-build/emsdk-*/python/*/bin/python3 "$HOME"/Library/Caches/worker-build/emsdk-*/python/*/bin/python3; do
    if [[ -x "$python" ]]; then export EMSDK_PYTHON="$python"; fi
  done
fi

# emcc skips wasm-opt without an -O on the link. The stack size is set in
# build.rs.
#
# Local dev uses these release settings too. Faster unoptimized builds leave
# two copies of a wasm-bindgen closure shim with the same export name, which
# wasm-bindgen 0.2.130 doesn't dedupe; 0.2.131 does, but its js-sys needs a
# newer tokio fork than the one patched in Cargo.toml.
export RUSTFLAGS="${RUSTFLAGS:-} -Clink-arg=-Oz"
export CARGO_PROFILE_RELEASE_OPT_LEVEL=s
export CARGO_PROFILE_RELEASE_LTO=true
export CARGO_PROFILE_RELEASE_CODEGEN_UNITS=1

worker-build --emscripten --release "$@"

# workerd only defines `import.meta.url` under the experimental
# `new_module_registry` flag, which can't be deployed.
perl -pi -e 's#import\.meta\.url#"file:///bundle/index.js"#g' build/index.js
